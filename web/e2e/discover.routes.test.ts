// S-discover: /discover against the OpenAPI mock. Every answer is typed from schema.d.ts.
import type { Page } from '@playwright/test';
import { expectNoA11yViolations } from './a11y';
import type { OpenApiMock } from './mock/openapi-mock';
import { expect, test } from './support/test';
import {
	discoverResponse,
	group,
	hash,
	hit,
	newest,
	response,
	showAdultSettings,
	unavailable
} from '../src/lib/features/discover/testing';

const typeOf = (request: { url(): string }) => new URL(request.url()).searchParams.get('type');
const cursorOf = (request: { url(): string }) => new URL(request.url()).searchParams.get('cursor');
const page1 = Array.from({ length: 50 }, (_, i) => hit(i + 1));

/** A mock whose Newest answers per tab; `cursor` pages return the next ten rows. */
function serve(mock: OpenApiMock, opts: { showAdult?: boolean } = {}) {
	mock.on('getSettings', showAdultSettings(opts.showAdult ?? false));
	mock.on('getDiscover', (request) => {
		const type = typeOf(request);
		if (cursorOf(request)) {
			return response({
				newest: newest({
					hits: Array.from({ length: 10 }, (_, i) => hit(51 + i)),
					total: 60,
					type,
					offset: 50
				})
			});
		}
		return response({
			newest: newest({ hits: page1, total: 60, next_cursor: 'c1', type })
		});
	});
}

test.describe('tabs and URL state', () => {
	test('All, then a tab: URL, aria-current and a request carrying the type', async ({
		page,
		go,
		mock
	}) => {
		serve(mock);
		await go('/discover');
		await expect(page.getByRole('heading', { level: 1, name: 'Discover' })).toBeVisible();
		await expect(page.getByTestId('discover-tab-all')).toHaveAttribute('aria-current', 'page');
		await expect(page.getByTestId('discover-newest-total')).toHaveText('60');
		expect(mock.calls('getDiscover').map(typeOf)).toEqual([null]);

		await page.getByTestId('discover-tab-movie').click();
		await expect(page).toHaveURL(/[?&]type=movie/);
		await expect(page.getByTestId('discover-tab-movie')).toHaveAttribute('aria-current', 'page');
		await expect(page.getByTestId('discover-tab-all')).not.toHaveAttribute('aria-current', 'page');
		await expect.poll(() => mock.calls('getDiscover').map(typeOf)).toEqual([null, 'movie']);
		await expect(page.getByTestId('discover-see-all')).toHaveAttribute(
			'href',
			'/search?q=type%3Amovie&sort=-discovered&density=comfortable'
		);
		// Back restores the previous tab: a tab change is a history entry.
		await page.goBack();
		await expect(page.getByTestId('discover-tab-all')).toHaveAttribute('aria-current', 'page');
	});

	test('density stays in the URL when the tab changes', async ({ page, mock }) => {
		serve(mock);
		await page.goto('/discover?density=compact');
		await page.getByTestId('discover-tab-tv').click();
		await expect(page).toHaveURL(/density=compact/);
		await expect(page).toHaveURL(/type=tv/);
	});

	test('an unknown type says so and links to All', async ({ page, go, mock }) => {
		mock.on('getSettings', showAdultSettings(false));
		mock.error('getDiscover', 400, 'unknown_type', 'Unknown type', { field: 'type' });
		await go('/discover?type=bogus');
		await expect(page.getByRole('heading', { name: "That type doesn't exist" })).toBeVisible();
		await page.getByRole('link', { name: 'Show all types' }).click();
		await expect(page).toHaveURL(/\/discover(\?density=comfortable)?$/);
	});
});

/** Scrolls the page to its end: the page scrolls the list (VA-062). */
const toEnd = (page: Page) =>
	page.evaluate(() => scrollTo(0, document.documentElement.scrollHeight));

test.describe('paging', () => {
	test('in one column a button asks for more, so what is under Newest stays in reach', async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width: 390, height: 800 });
		mock.on('getSettings', showAdultSettings(false));
		mock.on('getDiscover', (request) =>
			cursorOf(request)
				? response({ newest: newest({ hits: [hit(51)], total: 51 }) })
				: response({
						newest: newest({ hits: page1, total: 51, next_cursor: 'c1' }),
						rising: group({ hits: [hit(70)] })
					})
		);
		await go('/discover');
		const list = page.getByRole('listbox', { name: 'Newest torrents' });
		await expect(list.getByRole('option').first()).toBeVisible();
		await toEnd(page);
		// The last section is on screen and nothing was asked for.
		await expect(page.getByTestId(`discover-rising-${hash(70)}`)).toBeInViewport();
		expect(mock.calls('getDiscover')).toHaveLength(1);
		await page.getByRole('button', { name: 'Load more torrents' }).click();
		await expect(page.getByTestId(`discover-row-${hash(51)}`)).toBeAttached();
		await expect(page.getByRole('button', { name: 'Load more torrents' })).toHaveCount(0);
		expect(mock.calls('getDiscover')).toHaveLength(2);
	});

	for (const [width, height, rows] of [
		[390, 800, 20],
		[390, 664, 20],
		[1366, 650, 6]
	] as const) {
		test(`at ${width} × ${height} the last row takes focus on screen, with sections under or beside it`, async ({
			page,
			go,
			mock
		}) => {
			await page.setViewportSize({ width, height });
			mock.on('getSettings', showAdultSettings(false));
			const side = (from: number) =>
				group({ hits: Array.from({ length: 10 }, (_, i) => hit(from + i)) });
			mock.on('getDiscover', () =>
				response({
					newest: newest({ hits: page1.slice(0, rows), total: rows }),
					rising: side(70),
					recently_resolved: side(90)
				})
			);
			await go('/discover');
			const last = page.locator(`main [data-index="${rows - 1}"]`);
			await page.locator('main [data-index="0"]').focus();
			await page.keyboard.press('End');
			await expect(last).toBeFocused();
			await expect(last).toBeInViewport({ ratio: 1 });
			await page.keyboard.press('ArrowUp');
			await page.keyboard.press('ArrowDown');
			await expect(last).toBeFocused();
			await expect(last).toBeInViewport({ ratio: 1 });
		});
	}

	test('Load more on a middle page hands focus to its first row too', async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width: 390, height: 800 });
		mock.on('getSettings', showAdultSettings(false));
		const more = Array.from({ length: 50 }, (_, i) => hit(i + 51));
		mock.on('getDiscover', (request) =>
			cursorOf(request)
				? response({ newest: newest({ hits: more, total: 150, next_cursor: 'c2' }) })
				: response({ newest: newest({ hits: page1, total: 150, next_cursor: 'c1' }) })
		);
		await go('/discover');
		await page.getByRole('button', { name: 'Load more torrents' }).focus();
		await page.keyboard.press('Enter');
		await expect(page.locator('main [data-index="50"]')).toBeFocused();
		await expect(page.locator('main [data-index="50"]')).toBeInViewport({ ratio: 1 });
	});

	for (const last of [false, true]) {
		test(`a late ${last ? 'last' : 'middle'} page leaves a reader who scrolled away`, async ({
			page,
			go,
			mock
		}) => {
			await page.setViewportSize({ width: 390, height: 800 });
			mock.on('getSettings', showAdultSettings(false));
			mock.on('getDiscover', () =>
				response({ newest: newest({ hits: page1, total: 150, next_cursor: 'c1' }) })
			);
			const rest = Array.from({ length: 50 }, (_, i) => hit(i + 51));
			let answer = () => {};
			const held = new Promise<void>((done) => (answer = done));
			await page.route('**/api/v1/discover?*cursor=*', async (route) => {
				await held;
				await route.fulfill({
					json: response({
						newest: newest({ hits: rest, total: 150, next_cursor: last ? null : 'c2' })
					})
				});
			});
			await go('/discover');
			await page.getByRole('button', { name: 'Load more torrents' }).focus();
			await page.keyboard.press('Enter');
			const before = await page.evaluate(() => scrollY);
			await page.mouse.move(200, 500);
			await page.mouse.wheel(0, -1500);
			await expect.poll(() => page.evaluate(() => scrollY)).toBeLessThanOrEqual(before - 1500);
			const y = await page.evaluate(() => scrollY);
			const tall = await page.evaluate(() => document.documentElement.scrollHeight);
			answer();
			await expect
				.poll(() => page.evaluate(() => document.documentElement.scrollHeight))
				.toBeGreaterThan(tall + 1000);
			// Focus stays under the rows, out of sight, where Tab or a press carries on from.
			await expect
				.poll(() => page.evaluate(() => !!document.activeElement?.closest('.dsc-foot')))
				.toBe(true);
			expect(await page.evaluate(() => scrollY)).toBe(y);
		});
	}

	test('Load more hands focus on: to the first new row, or to Retry when the page fails', async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width: 390, height: 800 });
		mock.on('getSettings', showAdultSettings(false));
		let failing = true;
		mock.on('getDiscover', (request) => {
			if (!cursorOf(request))
				return response({ newest: newest({ hits: page1, total: 51, next_cursor: 'c1' }) });
			return failing
				? { status: 502, body: { error: { code: 'bad_gateway', message: 'bad gateway' } } }
				: response({ newest: newest({ hits: [hit(51)], total: 51 }) });
		});
		await go('/discover');
		const more = page.getByRole('button', { name: 'Load more torrents' });
		await more.focus();
		await page.keyboard.press('Enter');
		const again = page.getByRole('button', { name: 'Try again' });
		await expect(again).toBeFocused();
		await expect(again).toBeInViewport({ ratio: 1 });
		await expect(page.getByText("Couldn't load more torrents")).toBeInViewport({ ratio: 1 });
		// Retry takes its place under the rows, so focus never leaves it: here it loads the last page.
		failing = false;
		await page.keyboard.press('Enter');
		await expect(page.locator('main [data-index="50"]')).toBeFocused();
		await expect(page.locator('main [data-index="50"]')).toBeInViewport({ ratio: 1 });
	});

	const EXPIRED = {
		status: 410,
		body: { error: { code: 'cursor_expired', message: 'expired', field: 'cursor' } }
	} as const;
	for (const width of [390, 1366])
		test(`a list that starts over says so where the reader is, ${width} px`, async ({
			page,
			go,
			mock
		}) => {
			await page.setViewportSize({ width, height: 800 });
			mock.on('getSettings', showAdultSettings(false));
			let expired = false;
			// The new rows still hold the last one, at the end: the list must not follow the focus there.
			const fresh = [hit(90), hit(91), ...page1.slice(2)];
			mock.on('getDiscover', (request) => {
				if (cursorOf(request)) {
					if (expired)
						return response({ newest: newest({ hits: [hit(60)], total: 51, offset: 50 }) });
					expired = true;
					return EXPIRED;
				}
				return response({
					newest: newest({ hits: expired ? fresh : page1, total: 51, next_cursor: 'c1' })
				});
			});
			await go('/discover');
			const said = page.getByTestId('discover-restarted');
			const announced = page.getByTestId('discover-announce');
			await expect(page.getByTestId(`discover-row-${hash(1)}`).first()).toBeVisible();
			await expect(said).toHaveCount(0);
			await expect(announced).toHaveText('');
			// The rows and buttons the focus goes to on the way: a screen reader reads each.
			const watch = () =>
				page.evaluate(() => {
					const seen: string[] = ((window as unknown as { seen: string[] }).seen = []);
					addEventListener('focusin', (e) => {
						const el = e.target as HTMLElement;
						const at = el.dataset.index ?? el.closest('button')?.textContent?.trim();
						if (at) seen.push(at);
					});
				});
			if (width === 390) {
				await page.getByRole('button', { name: 'Load more torrents' }).focus();
				await watch();
				await page.keyboard.press('Enter');
			} else {
				// At this width the next page comes by itself, here for a reader on the last rows.
				await page.locator('main [data-index="0"]').focus();
				await watch();
				await page.keyboard.press('End');
			}
			await expect(said).toBeInViewport({ ratio: 1 });
			await expect(announced).toHaveText(
				'The list changed while you were reading it, so it started again from the top.'
			);
			const first = page.locator('main [data-index="0"]');
			await expect(first).toBeFocused();
			await expect(first).toBeInViewport({ ratio: 1 });
			await expect(first).toContainText(fresh[0]!.name);
			expect(await page.evaluate(() => (window as unknown as { seen: string[] }).seen)).toEqual(
				width === 390 ? ['0'] : ['49', '0'] // End goes to the last row first
			);
			// Page 2 isn't asked for until the reader does.
			expect(mock.calls('getDiscover').filter(cursorOf)).toHaveLength(1);

			// The next page takes the line away, out of sight, and moves nothing on screen.
			await page.keyboard.press('End');
			if (width === 390) {
				await page.getByRole('button', { name: 'Load more torrents' }).focus();
				await page.keyboard.press('Enter');
			}
			await expect(page.getByTestId(`discover-row-${hash(60)}`).first()).toBeAttached();
			await expect(said).toHaveCount(0);
			await expect(announced).toHaveText('');
			await expect(page.locator('main [data-index]:focus')).toBeInViewport({ ratio: 1 });
		});

	test('a list that starts over brings a reader who only scrolls, and leaves the focus alone', async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width: 1366, height: 800 });
		mock.on('getSettings', showAdultSettings(false));
		let first = 0;
		mock.on('getDiscover', (request) => {
			if (cursorOf(request))
				return first > 1
					? response({ newest: newest({ hits: [hit(60)], total: 51, offset: 50 }) })
					: EXPIRED;
			first++;
			return response({ newest: newest({ hits: page1, total: 51, next_cursor: 'c1' }) });
		});
		await go('/discover');
		await expect(page.getByTestId(`discover-row-${hash(1)}`).first()).toBeVisible();
		await toEnd(page);
		await expect(page.getByTestId('discover-restarted')).toBeInViewport({ ratio: 1 });
		expect(await page.evaluate(() => document.activeElement === document.body)).toBe(true);
		// Once: a list that asked for page 2 again by itself would go round and round.
		expect(first).toBe(2);
		expect(mock.calls('getDiscover')).toHaveLength(3);
		// At the end again, the next page comes as ever.
		await toEnd(page);
		await expect(page.getByTestId(`discover-row-${hash(60)}`).first()).toBeVisible();
		expect(first).toBe(2);
	});

	// A list whose top isn't on a whole pixel, as at display scales of 125% or 150%: `scrollY` is.
	for (const top of ['24.3px', '24.5px', '24.6px', '24.8px'])
		test(`the line shows for a reader who only scrolls, the list starting at a part of a pixel, ${top}`, async ({
			page,
			go,
			mock
		}) => {
			await page.setViewportSize({ width: 1366, height: 800 });
			mock.on('getSettings', showAdultSettings(false));
			mock.on('getDiscover', (request) =>
				cursorOf(request)
					? EXPIRED
					: response({ newest: newest({ hits: page1, total: 60, next_cursor: 'c1' }) })
			);
			await go('/discover');
			await page.addStyleTag({ content: `[data-page-frame] { padding-top: ${top} !important }` });
			await expect(page.getByTestId(`discover-row-${hash(1)}`).first()).toBeVisible();
			await toEnd(page);
			// All of it but a part of a pixel of its padding.
			await expect(page.getByTestId('discover-restarted')).toBeInViewport({ ratio: 0.98 });
		});

	for (const width of [390, 1366])
		test(`a list that can't start over says so in view, once, and Retry starts it, ${width} px`, async ({
			page,
			go,
			mock
		}) => {
			await page.setViewportSize({ width, height: 800 });
			mock.on('getSettings', showAdultSettings(false));
			let expired = false;
			let failing = true;
			mock.on('getDiscover', (request) => {
				if (cursorOf(request)) {
					expired = true;
					return EXPIRED;
				}
				return expired && failing
					? { status: 502, body: { error: { code: 'bad_gateway', message: 'bad gateway' } } }
					: response({ newest: newest({ hits: page1, total: 60, next_cursor: 'c1' }) });
			});
			await go('/discover');
			await expect(page.getByTestId(`discover-row-${hash(1)}`).first()).toBeVisible();
			if (width === 390) {
				await page.getByRole('button', { name: 'Load more torrents' }).focus();
				await page.keyboard.press('Enter');
			} else {
				await page.locator('main [data-index="0"]').focus();
				await page.keyboard.press('End');
			}
			const retry = page.getByRole('button', { name: 'Try again' });
			await expect(retry).toBeInViewport({ ratio: 1 });
			await expect(retry).toBeFocused();
			// The first page, page 2, the first page again; then nothing until the reader asks.
			await expect
				.poll(() => mock.calls('getDiscover').length, { intervals: [200, 200, 200, 200, 200] })
				.toBe(3);
			await toEnd(page);
			await expect(page.locator('main [data-index="49"]')).toBeInViewport();
			expect(mock.calls('getDiscover')).toHaveLength(3);
			failing = false;
			await retry.focus();
			await page.keyboard.press('Enter');
			await expect(page.getByTestId('discover-restarted')).toBeInViewport({ ratio: 1 });
			await expect(page.locator('main [data-index="0"]')).toBeFocused();
			await expect(retry).toHaveCount(0);
		});

	for (const bad of [2, 3])
		test(`page ${bad} always refused: the list starts over once, then asks`, async ({
			page,
			go,
			mock
		}) => {
			// Few enough rows that the list's end is always near, so it asks for the next page by itself.
			await page.setViewportSize({ width: 1366, height: 800 });
			mock.on('getSettings', showAdultSettings(false));
			mock.on('getDiscover', (request) => {
				const asks = Number(cursorOf(request) ?? 1); // the cursor is the page it asks for
				const hits = page1.slice(2 * asks - 2, 2 * asks);
				return asks === bad
					? EXPIRED
					: response({ newest: newest({ hits, total: 60, next_cursor: `${asks + 1}` }) });
			});
			await go('/discover');
			const retry = page.getByRole('button', { name: 'Try again' });
			const asked = () => mock.calls('getDiscover').length;
			await expect(retry).toBeVisible();
			// Every page up to the refused one, twice; then nothing until the reader asks.
			await expect.poll(asked, { intervals: [200, 200, 200, 200, 200] }).toBe(2 * bad);
			await retry.click();
			await expect.poll(asked).toBe(3 * bad + 1);
			await expect(retry).toBeVisible();
			await expect.poll(asked, { intervals: [200, 200, 200, 200, 200] }).toBe(3 * bad + 1);
		});

	test('a list that starts over with nothing in it gives the focus to its heading', async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width: 390, height: 800 });
		mock.on('getSettings', showAdultSettings(false));
		let expired = false;
		mock.on('getDiscover', (request) => {
			if (cursorOf(request)) {
				expired = true;
				return EXPIRED;
			}
			return response({
				newest: expired
					? newest({ hits: [], total: 0 })
					: newest({ hits: page1, total: 60, next_cursor: 'c1' })
			});
		});
		await go('/discover');
		await page.getByRole('button', { name: 'Load more torrents' }).focus();
		await page.keyboard.press('Enter');
		await expect(page.getByTestId('discover-restarted')).toBeInViewport({ ratio: 1 });
		await expect(page.getByRole('heading', { level: 2, name: 'Newest' })).toBeFocused();
	});

	test('the line stays while it is in sight, though the next page comes, and is said by one region', async ({
		page,
		go,
		mock
	}) => {
		// Tall enough for the list's end and its start at once.
		await page.setViewportSize({ width: 1366, height: 4200 });
		mock.on('getSettings', showAdultSettings(false));
		let expired = false;
		mock.on('getDiscover', (request) => {
			if (!cursorOf(request))
				return response({ newest: newest({ hits: page1, total: 51, next_cursor: 'c1' }) });
			if (expired) return response({ newest: newest({ hits: [hit(60)], total: 51, offset: 50 }) });
			expired = true;
			return EXPIRED;
		});
		await go('/discover');
		await expect(page.getByTestId(`discover-row-${hash(60)}`).first()).toBeAttached();
		const said = page.getByTestId('discover-restarted');
		await expect(said).toBeVisible();
		await expect(said.locator('[role="status"], [role="alert"], [aria-live]')).toHaveCount(0);
		await expect(page.getByTestId('discover-announce')).toContainText('started again');
	});

	test('a new tab, chosen while the list starts over or after it, never shows the line', async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width: 390, height: 800 });
		mock.on('getSettings', showAdultSettings(false));
		let answer = () => {};
		let held: Promise<void> | undefined;
		let expired = false;
		mock.on('getDiscover', async (request) => {
			if (cursorOf(request)) {
				expired = true;
				return EXPIRED;
			}
			if (expired) await held;
			return {
				status: 200,
				body: response({ newest: newest({ hits: page1, total: 60, next_cursor: 'c1' }) })
			};
		});
		const hold = () => (held = new Promise((done) => (answer = done)));
		await go('/discover');
		const more = page.getByRole('button', { name: 'Load more torrents' });
		const said = page.getByTestId('discover-restarted');
		const announced = page.getByTestId('discover-announce');
		// While it starts over.
		hold();
		await more.click();
		await expect.poll(() => mock.calls('getDiscover').length).toBe(3);
		await page.getByTestId('discover-tab-movie').click();
		await expect.poll(() => mock.calls('getDiscover').length).toBe(4);
		answer();
		await expect(announced).toContainText('60');
		await expect(said).toHaveCount(0);
		// After it, with a slow answer: not over the new tab's placeholders either.
		held = undefined;
		await more.click();
		await expect(said).toBeVisible();
		hold();
		await page.getByTestId('discover-tab-tv').click();
		await expect(page.getByTestId('discover-skeleton')).toBeVisible();
		await expect(said).toHaveCount(0);
		answer();
		await expect(announced).toContainText('60');
		await expect(said).toHaveCount(0);
	});

	test('the line that a list started over goes with a new tab', async ({ page, go, mock }) => {
		await page.setViewportSize({ width: 390, height: 800 });
		mock.on('getSettings', showAdultSettings(false));
		mock.on('getDiscover', (request) =>
			cursorOf(request)
				? EXPIRED
				: response({ newest: newest({ hits: page1, total: 60, next_cursor: 'c1' }) })
		);
		await go('/discover');
		await page.getByRole('button', { name: 'Load more torrents' }).click();
		const said = page.getByTestId('discover-restarted');
		await expect(said).toBeInViewport({ ratio: 1 });
		await expectNoA11yViolations(page);
		await page.getByTestId('discover-tab-movie').click();
		await expect(page.getByTestId('discover-announce')).toContainText('60');
		await expect(said).toHaveCount(0);
	});

	test('scrolling to the end asks for the next page with the same type, and appends', async ({
		page,
		go,
		mock
	}) => {
		serve(mock);
		await go('/discover?type=movie');
		const list = page.getByRole('listbox', { name: 'Newest torrents' });
		await expect(list.getByRole('option').first()).toBeVisible();
		await toEnd(page);
		await expect.poll(() => mock.calls('getDiscover').length).toBe(2);
		const [, second] = mock.calls('getDiscover');
		expect(cursorOf(second!)).toBe('c1');
		expect(typeOf(second!)).toBe('movie');
		// Its rows first: until they're in, the page's end is still the first page's.
		await expect(page.getByTestId(`discover-row-${hash(51)}`)).toBeAttached();
		await toEnd(page);
		await expect(page.getByTestId(`discover-row-${hash(60)}`)).toBeVisible();
		// The last page had no cursor: no third request.
		// ...and the load-more sentinel is gone, so nothing will ask for one.
		await expect(list.locator('[role="presentation"][aria-hidden="true"]')).toHaveCount(0);
		expect(mock.calls('getDiscover')).toHaveLength(2);
	});

	test('a failed page keeps the rows, offers Retry and does not loop', async ({
		page,
		go,
		mock
	}) => {
		mock.on('getSettings', showAdultSettings(false));
		let failing = true;
		mock.on('getDiscover', (request) => {
			if (cursorOf(request)) {
				return failing
					? { status: 502, body: { error: { code: 'bad_gateway', message: 'bad gateway' } } }
					: response({ newest: newest({ hits: [hit(51)], total: 51 }) });
			}
			return response({ newest: newest({ hits: page1, total: 51, next_cursor: 'c1' }) });
		});
		await go('/discover');
		const list = page.getByRole('listbox', { name: 'Newest torrents' });
		await expect(list.getByRole('option').first()).toBeVisible();
		await toEnd(page);
		// Under the rows, where the reader is (1280 px wide: the page's end asked for the page).
		await expect(page.getByText("Couldn't load more torrents")).toBeInViewport({ ratio: 1 });
		await expect(list.getByRole('option').first()).toBeVisible(); // stale rows stay
		// hasMore is cleared: the sentinel that would re-ask is gone, so there is no retry loop.
		await expect(list.locator('[role="presentation"][aria-hidden="true"]')).toHaveCount(0);
		expect(mock.calls('getDiscover')).toHaveLength(2);
		failing = false;
		await page.getByRole('button', { name: 'Try again' }).click();
		await expect(page.getByText("Couldn't load more torrents")).toBeHidden();
	});
});

test.describe('states', () => {
	test('nothing discovered yet (All) and no <type> yet (a tab)', async ({ page, go, mock }) => {
		mock.on('getSettings', showAdultSettings(false));
		mock.on('getDiscover', response({ newest: newest({ hits: [], total: 0 }) }));
		await go('/discover');
		await expect(page.getByRole('heading', { name: 'Nothing discovered yet' })).toBeVisible();
		await expect(
			page.getByRole('main').getByRole('link', { name: 'Open Insights' })
		).toHaveAttribute('href', '/insights');
		await go('/discover?type=comic');
		await expect(page.getByRole('heading', { name: 'No comic torrents yet' })).toBeVisible();
		await expect(page.getByTestId('discover-newest-total')).toHaveText('0');
	});

	test('search turned off', async ({ page, go, mock }) => {
		mock.on('getSettings', showAdultSettings(false));
		mock.error('getDiscover', 503, 'search_disabled', 'Search is disabled');
		await go('/discover');
		await expect(page.getByRole('heading', { name: 'Search is turned off' })).toBeVisible();
		await expect(page.getByRole('link', { name: 'Open search settings' })).toHaveAttribute(
			'href',
			'/settings/search'
		);
	});

	test('a Retry that fails again keeps the focus on Retry', async ({ page, go, mock }) => {
		mock.on('getSettings', showAdultSettings(false));
		mock.error('getDiscover', 502, 'bad_gateway', 'bad gateway');
		await go('/discover');
		const retry = page.getByRole('button', { name: 'Try again' });
		await expect(retry).toBeVisible();
		await expect(retry).not.toBeFocused(); // the page's first failure takes no focus
		await retry.focus();
		await page.keyboard.press('Enter');
		await expect.poll(() => mock.calls('getDiscover').length).toBe(2);
		await expect(retry).toBeFocused();
	});

	test('a network error says what happened and Retry loads it', async ({ page, go, mock }) => {
		mock.on('getSettings', showAdultSettings(false));
		mock.error('getDiscover', 500, 'internal', 'boom');
		await go('/discover');
		await expect(page.getByText(/Couldn't load Discover/)).toBeVisible();
		mock.on('getDiscover', discoverResponse());
		await page.getByRole('button', { name: 'Try again' }).click();
		await expect(page.getByTestId('discover-newest-total')).toHaveText('3');
		await expect(page.getByText(/Couldn't load Discover/)).toBeHidden();
	});

	test('Rising and Recently resolved: unbuilt ones are hidden, available as rows', async ({
		page,
		go,
		mock
	}) => {
		mock.on('getSettings', showAdultSettings(false));
		mock.on('getDiscover', discoverResponse());
		await go('/discover');
		await expect(page.getByTestId('discover-newest-total')).toBeVisible();
		await expect(page.getByTestId('discover-rising')).toHaveCount(0);
		await expect(page.getByTestId('discover-resolved')).toHaveCount(0);
		mock.on(
			'getDiscover',
			discoverResponse({
				rising: group({ hits: [hit(21)] }),
				recently_resolved: unavailable('search_disabled')
			})
		);
		await go('/discover');
		await expect(page.getByTestId(`discover-rising-${hash(21)}`)).toHaveAttribute(
			'href',
			`/t/${hash(21)}?density=comfortable`
		);
		await expect(page.getByTestId('discover-resolved')).toContainText('Turn on search');
	});

	test('partial: ≈ total, never-scraped dash, empty composition', async ({ page, go, mock }) => {
		mock.on('getSettings', showAdultSettings(false));
		mock.on(
			'getDiscover',
			response({
				newest: newest({
					hits: [
						hit(1, {
							seeders: null,
							leechers: null,
							trackers_reporting: null,
							trackers_checked: null
						}),
						hit(2, { composition: [], title: null })
					],
					total: 2_400_000,
					total_approx: true
				})
			})
		);
		await go('/discover');
		await expect(page.getByTestId('discover-newest-total')).toHaveText('≈\u00A02.4M');
		await expect(page.getByTestId(`discover-row-${hash(1)}-never-scraped`)).toHaveAccessibleName(
			'Never scraped'
		);
		await expect(page.getByTestId(`discover-row-${hash(2)}`)).toContainText('Not classified yet');
		await expect(page.getByTestId(`discover-row-${hash(2)}-title`)).toHaveText('Raw.Name.2.2160p');
	});
});

test.describe('Adult', () => {
	test('the tab is absent while Show adult content is off', async ({ page, go, mock }) => {
		serve(mock, { showAdult: false });
		await go('/discover');
		await expect(page.getByTestId('discover-newest-total')).toBeVisible();
		await expect(page.getByTestId('discover-tab-adult')).toHaveCount(0);
	});

	test('the tab shows when it is on', async ({ page, go, mock }) => {
		serve(mock, { showAdult: true });
		await go('/discover');
		await expect(page.getByTestId('discover-tab-adult')).toBeVisible();
	});

	test('type=adult while hidden shows the server notice, never an empty zero', async ({
		page,
		go,
		mock
	}) => {
		mock.on('getSettings', showAdultSettings(false));
		mock.on(
			'getDiscover',
			response({
				newest: newest({ hits: [], total: 0, notices: ['adult_hidden'], type: 'adult' })
			})
		);
		await go('/discover?type=adult');
		await expect(page.getByText(/Adult content is hidden/)).toBeVisible();
		await expect(page.getByRole('link', { name: 'Open settings' })).toHaveAttribute(
			'href',
			'/settings/content'
		);
		await expect(page.getByTestId('discover-newest-total')).toHaveCount(0);
		await expect(page.getByRole('heading', { name: /No adult torrents/ })).toHaveCount(0);
	});
});

test.describe('widths', () => {
	for (const [width, height] of [
		[390, 800],
		[768, 900],
		[1366, 800]
	] as const) {
		test(`${width} px: no horizontal page scroll, rows at their fixed height, axe clean`, async ({
			page,
			go,
			mock
		}) => {
			await page.setViewportSize({ width, height });
			serve(mock);
			await go('/discover');
			const first = page.getByTestId(`discover-row-${hash(1)}`);
			await expect(first).toBeVisible();
			expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(
				width
			);
			// Comfortable rows are 64 px (--row-height-comfortable), Compact 36 px, both fixed.
			const box = await first.boundingBox();
			expect(box!.height).toBeCloseTo(64, 0);
			// Nothing inside the fixed-height row is clipped (title, raw name and facts all fit).
			expect(
				await first.locator('.rr-row').evaluate((el) => el.scrollHeight - el.clientHeight)
			).toBeLessThanOrEqual(0);
			// Tabs scroll inside their own box, not the page.
			await expect(page.getByRole('navigation', { name: 'Type' })).toBeVisible();
			await expectNoA11yViolations(page);
		});
	}

	test('Compact rows are one 36 px line', async ({ page, mock }) => {
		serve(mock);
		await page.goto('/discover?density=compact');
		const box = await page.getByTestId(`discover-row-${hash(1)}`).boundingBox();
		expect(box!.height).toBeCloseTo(36, 0);
	});
});

for (const [themeId, colorMode] of [
	['riverstone-light', 'light'],
	['riverstone-dark', 'dark']
] as const) {
	test.describe(`axe, ${themeId}`, () => {
		test.use({ themeId, colorMode });

		test('populated', async ({ page, go, mock }) => {
			mock.on('getSettings', showAdultSettings(true));
			mock.on(
				'getDiscover',
				discoverResponse({
					rising: group({ hits: [hit(21)] }),
					recently_resolved: unavailable('no_title')
				})
			);
			await go('/discover');
			await expect(page.getByTestId(`discover-row-${hash(1)}`)).toBeVisible();
			await expectNoA11yViolations(page);
		});

		test('empty', async ({ page, go, mock }) => {
			mock.on('getSettings', showAdultSettings(false));
			mock.on('getDiscover', response({ newest: newest({ hits: [], total: 0 }) }));
			await go('/discover');
			await expect(page.getByRole('heading', { name: 'Nothing discovered yet' })).toBeVisible();
			await expectNoA11yViolations(page);
		});

		test('error', async ({ page, go, mock }) => {
			mock.on('getSettings', showAdultSettings(false));
			mock.error('getDiscover', 500, 'internal', 'boom');
			await go('/discover');
			await expect(page.getByText(/Couldn't load Discover/)).toBeVisible();
			await expectNoA11yViolations(page);
		});
	});
}

test.describe('the first-load reveal', () => {
	test('the first rows animate, 80 ms apart, once', async ({ page, go, mock }) => {
		serve(mock);
		// Record the delays the moment the reveal rows exist: the marker is removed after the window.
		await page.addInitScript(() => {
			const seen = () => {
				const els = [...document.querySelectorAll('.dsc-reveal')];
				if (els.length && !(window as { __reveal?: string[] }).__reveal) {
					(window as { __reveal?: string[] }).__reveal = els.map(
						(el) => getComputedStyle(el, '::after').animationDelay
					);
				}
			};
			new MutationObserver(seen).observe(document, { childList: true, subtree: true });
		});
		await go('/discover');
		await expect(page.getByTestId(`discover-row-${hash(1)}`)).toBeVisible();
		await expect
			.poll(() => page.evaluate(() => (window as { __reveal?: string[] }).__reveal ?? null), {
				timeout: 10_000
			})
			.not.toBeNull();
		const delays = (await page.evaluate(() => (window as { __reveal?: string[] }).__reveal))!;
		expect(delays.length).toBeLessThanOrEqual(8);
		expect(delays[0]).toBe('0s');
		expect(delays[1]).toBe('0.08s');
		// Nothing is withheld: the rows are focusable from the start.
		await expect(page.getByTestId(`discover-row-${hash(1)}`)).toBeVisible();
		await page.getByTestId('discover-tab-movie').click();
		await expect(page.locator('.dsc-reveal')).toHaveCount(0);
	});

	test.describe('reduced motion', () => {
		test.use({ contextOptions: { reducedMotion: 'reduce' }, motion: 'reduce' });
		test('nothing animates', async ({ page, go, mock }) => {
			serve(mock);
			await go('/discover');
			await expect(page.getByTestId(`discover-row-${hash(1)}`)).toBeVisible();
			await expect(page.locator('.dsc-reveal')).toHaveCount(0);
			const names = await page
				.getByTestId(`discover-row-${hash(1)}`)
				.evaluate((el) => getComputedStyle(el).animationName);
			expect(names).toBe('none');
		});
	});
});

test.describe('under a coarse pointer', () => {
	test.use({ hasTouch: true, isMobile: true, viewport: { width: 390, height: 800 } });
	test('the tabs and “See all” are 44 px targets', async ({ page, go, mock }) => {
		serve(mock);
		await go('/discover');
		for (const id of ['discover-tab-all', 'discover-see-all']) {
			const box = (await page.getByTestId(id).boundingBox())!;
			expect(box.height).toBeGreaterThanOrEqual(44);
			expect(box.width).toBeGreaterThanOrEqual(44);
		}
	});
});
