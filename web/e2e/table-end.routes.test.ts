// Table's foot (X-va-table-end): Load more, the end line and a failed page's message are in Table's
// own scroll box, right under the last row, as they're under the last row of the page in List.
import type { Page } from '@playwright/test';
import { expectNoA11yViolations } from './a11y';
import { body, expect, hits, row, server } from './search-results.fixtures';
import { liveEvents } from './support/events-server';
import { test } from './support/test';

const LIVE = '/api/v1/search/live';
const slow = { timeout: 10_000 };
const box = (page: Page) => page.locator('.rt-scroll');
const rowAt = (page: Page, i: number) => page.locator(`main [data-index="${i}"]`);
const more = (page: Page) => page.locator('[data-results-more]');
const end = (page: Page) => page.getByTestId('results-end');
const ready = (page: Page) => expect(page.locator('[data-keys-ready]')).toBeVisible();
const toEnd = (page: Page) => box(page).evaluate((el) => el.scrollTo(0, el.scrollHeight));
/** Table's rows, all in the document: the last is painted once it's scrolled to. */
const opened = async (page: Page) => {
	await ready(page);
	await expect(rowAt(page, 0)).toBeVisible();
};
/** Whole inside the box, below its column names. A row may be wider than the box; nothing else is. */
const inBox = (page: Page, selector: string) =>
	expect
		.poll(
			() =>
				page.evaluate((selector) => {
					const at = document.querySelector(selector)?.getBoundingClientRect();
					const b = document.querySelector('.rt-scroll')!.getBoundingClientRect();
					const names = document.querySelector('.rt-scroll thead')!.getBoundingClientRect();
					return (
						!!at &&
						at.top >= names.bottom - 1 &&
						at.bottom <= b.bottom + 1 &&
						(selector.includes('data-index') || (at.left >= b.left - 1 && at.right <= b.right + 1))
					);
				}, selector),
			slow
		)
		.toBe(true);

for (const width of [390, 1366]) {
	test.describe(`Table at ${width} px`, () => {
		test.use({ viewport: { width, height: 800 } });

		for (const colorMode of ['light', 'dark'] as const) {
			test.describe(colorMode, () => {
				test.use({ themeId: `riverstone-${colorMode}`, colorMode });
				test('the end line is under the last row, and out of sight with the first', async ({
					page,
					go,
					mock
				}) => {
					server(mock, () => body(hits(50)));
					await go('/search?q=lantern&view=table');
					await opened(page);
					await expect(end(page)).toBeAttached();
					await expect(end(page)).not.toBeInViewport();
					// The page's own end has no end line either: the rows go on inside the box.
					await page.evaluate(() => scrollTo(0, document.documentElement.scrollHeight));
					await expect(end(page)).not.toBeInViewport();
					await toEnd(page);
					await inBox(page, '[data-results-end]');
					const last = (await rowAt(page, 49).boundingBox())!;
					const line = (await end(page).boundingBox())!;
					expect(line.y).toBeGreaterThanOrEqual(last.y + last.height);
					expect(line.y - (last.y + last.height)).toBeLessThan(40);
					await expectNoA11yViolations(page);
				});
			});
		}

		test('the end line stays in view when the columns scroll sideways', async ({
			page,
			go,
			mock
		}) => {
			server(mock, () => body(hits(50)));
			await go('/search?q=lantern&view=table');
			await opened(page);
			// Narrower than its columns at any width.
			await box(page).evaluate((el) => (el.style.width = '300px'));
			await toEnd(page);
			await inBox(page, '[data-results-end]');
			const before = (await end(page).boundingBox())!.x;
			const moved = await box(page).evaluate((el) => {
				el.scrollTo(el.scrollWidth, el.scrollHeight);
				return el.scrollLeft;
			});
			expect(moved).toBeGreaterThan(100);
			await inBox(page, '[data-results-end]');
			expect(Math.round((await end(page).boundingBox())!.x)).toBe(Math.round(before));
		});

		for (const last of [false, true]) {
			test(`a page asked for from the foot lands on its first row, ${last ? 'last' : 'more after'}`, async ({
				page,
				go,
				mock
			}) => {
				const { release } = await pages(page, mock, last);
				await go('/search?q=lantern&view=table');
				await opened(page);
				await more(page).focus();
				await inBox(page, '[data-results-more]');
				release();
				await expect(rowAt(page, 50)).toBeFocused(slow);
				await inBox(page, '[data-index="50"]');
			});
		}

		test('a late page pulls back nobody who scrolled up in the box', async ({ page, go, mock }) => {
			const { asked, release } = await pages(page, mock, true);
			await go('/search?q=lantern&view=table');
			await opened(page);
			await more(page).focus();
			await expect.poll(asked, slow).toBe(1);
			await box(page).evaluate((el) => el.scrollTo(0, 0));
			await inBox(page, '[data-index="0"]');
			release();
			await expect(rowAt(page, 99)).toBeAttached(slow);
			await expect(end(page)).toBeFocused(slow);
			expect(await box(page).evaluate((el) => el.scrollTop)).toBe(0);
		});

		test('a page that failed says so under the last row, and Retry brings it', async ({
			page,
			go,
			mock
		}) => {
			let fail = true;
			server(mock, (sent) =>
				!sent.cursor
					? body(hits(50), { next_cursor: 'p2', total: 100 })
					: fail
						? { status: 503, body: { error: { code: 'unavailable', message: 'busy' } } }
						: body(hits(50, 50), { total: 100 })
			);
			await go('/search?q=lantern&view=table');
			await opened(page);
			await more(page).focus();
			const retry = page.getByRole('button', { name: 'Retry' });
			await expect(retry).toBeAttached(slow);
			await toEnd(page);
			await inBox(page, 'button[data-results-retry]');
			fail = false;
			await retry.focus();
			await page.keyboard.press('Enter');
			await expect(rowAt(page, 50)).toBeFocused(slow);
			await inBox(page, '[data-index="50"]');
		});
	});
}

test('from the foot, k goes to the row last active, not one before it', async ({
	page,
	go,
	mock
}) => {
	server(mock, () => body(hits(50)));
	await go('/search?q=lantern&view=table');
	await opened(page);
	await rowAt(page, 5).focus();
	await end(page).focus();
	await page.keyboard.press('k');
	await expect(rowAt(page, 5)).toBeFocused();
	await page.keyboard.press('k');
	await expect(rowAt(page, 4)).toBeFocused();
});

/** Two or three pages of 50; the second is held until `release`. */
async function pages(page: Page, mock: Parameters<typeof server>[0], last: boolean) {
	let release = () => {};
	let asked = 0;
	const held = new Promise<void>((done) => (release = done));
	server(mock, (sent) =>
		body(hits(50, sent.cursor ? 100 : 0), { next_cursor: sent.cursor ? null : 'p2', total: 150 })
	);
	await page.route('**/api/v1/search', async (route) => {
		if ((route.request().postDataJSON() as { cursor?: string }).cursor !== 'p2')
			return route.fallback();
		asked++;
		await held;
		await route.fulfill({
			json: body(hits(50, 50), { next_cursor: last ? null : 'p3', total: 150 })
		});
	});
	return { release: () => release(), asked: () => asked };
}

test.describe('the "N new results" count belongs to the rows', () => {
	test('it starts over when an expired page brings them again', async ({ page, go, mock }) => {
		const events = await liveEvents(page);
		let expired = false;
		server(mock, (sent) => {
			if (!sent.cursor || expired) return body(hits(50), { next_cursor: 'p2', total: 100 });
			expired = true;
			return {
				status: 410,
				body: { error: { code: 'cursor_expired', message: 'expired', field: 'cursor' } }
			};
		});
		let n = 0;
		mock.on('registerSearchLive', (() => ({
			status: 200,
			body: { id: `a${++n}`, since: 100 }
		})) as never);
		await go('/search?q=lantern');
		await ready(page);
		await expect.poll(() => events.answered(LIVE), slow).toBe(1);
		await events.send('search_live', { id: 'a1', matched: 4, through: 105 });
		const banner = page.getByTestId('results-live');
		await expect(banner).toHaveText('4 new results');
		await more(page).focus();
		await expect(page.getByTestId('results-expired')).toBeVisible(slow);
		await expect(banner).toHaveCount(0);
		// The rows' own registration counts from here, and the one before it is released.
		await expect.poll(() => events.answered(LIVE), slow).toBe(2);
		await expect.poll(() => mock.calls('releaseSearchLive').length, slow).toBe(1);
		await events.send('search_live', { id: 'a2', matched: 1, through: 121 });
		await expect(banner).toHaveText('1 new result');
	});

	test('it stays when only the look of the rows changes', async ({ page, go, mock }) => {
		await page.setViewportSize({ width: 1366, height: 800 });
		const events = await liveEvents(page);
		server(mock, () => body(hits(50)));
		mock.on('registerSearchLive', { status: 200, body: { id: 'a1', since: 100 } });
		await go('/search?q=lantern');
		await expect(row(page, 1)).toBeVisible();
		await expect.poll(() => events.answered(LIVE), slow).toBe(1);
		await events.send('search_live', { id: 'a1', matched: 4, through: 105 });
		const banner = page.getByTestId('results-live');
		await expect(banner).toHaveText('4 new results');
		const asked = mock.calls('searchPost').length;
		for (const look of ['compact', 'table', 'list']) {
			await page.getByTestId('view-select').selectOption(look);
			await expect(page.locator('.rt-scroll')).toHaveCount(look === 'table' ? 1 : 0);
			await expect(rowAt(page, 0)).toBeVisible();
			await expect(banner).toHaveText('4 new results');
		}
		expect(mock.calls('searchPost').length).toBe(asked);
		expect(mock.calls('registerSearchLive').length).toBe(1);
		expect(mock.calls('releaseSearchLive').length).toBe(0);
	});
});
