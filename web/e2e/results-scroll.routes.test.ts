// The page scrolls the results, not a box inside it (VA-001, VA-062): the end line follows the last
// row, and the reader's place survives the drawer, Back, inserted rows and banners above the list.
import type { Page } from '@playwright/test';
import { hit } from './detail.fixtures';
import type { OpenApiMock } from './mock/openapi-mock';
import { body, expect, hashOf, hits, server } from './search-results.fixtures';
import { expectNoA11yViolations } from './a11y';
import { liveEvents } from './support/events-server';
import { test } from './support/test';
import { enlarge } from './support/text-size';

// The slowest file here, 7 to 9 minutes on one worker, so its tests share the workers (each has a
// page and answers of its own).
test.describe.configure({ mode: 'parallel' });

const drawer = (page: Page) => page.getByTestId('drawer');
const list = (page: Page) => page.locator('main [role="grid"], main [role="listbox"]').first();
const rowAt = (page: Page, i: number) => page.locator(`main [data-index="${i}"]`);
const ready = (page: Page) => expect(page.locator('[data-keys-ready]')).toBeVisible();

/** Where the page's sticky bars end, by what is painted at the list's left edge. */
const pinned = (page: Page) =>
	page.evaluate(() => {
		const stuck = ['[data-search-bar]', '.tb']
			.map((s) => document.querySelector<HTMLElement>(s))
			.filter((e) => e && getComputedStyle(e).position === 'sticky')
			.map((e) => e!.getBoundingClientRect().bottom);
		return Math.max(0, ...stuck);
	});
/** The focused row is whole on screen: under no sticky bar and above the window's end. */
async function focusedInView(page: Page, index: number) {
	await expect(rowAt(page, index)).toBeFocused();
	await expect
		.poll(async () => {
			const top = await pinned(page);
			return page.evaluate((top) => {
				const r = document.activeElement!.getBoundingClientRect();
				return r.top >= top - 1 && r.bottom <= innerHeight + 1;
			}, top);
		})
		.toBe(true);
}
const topOf = async (page: Page, i: number) =>
	Math.round((await rowAt(page, i).boundingBox())?.y ?? NaN);
/** Scrolls the page until row `i` is painted about mid-window, and returns its top. */
async function bring(page: Page, i: number) {
	await expect
		.poll(() =>
			page.evaluate((i) => {
				const at = document.querySelector('main [data-index="0"]')!.getBoundingClientRect();
				scrollTo(0, scrollY + at.top + i * at.height - innerHeight / 2);
				const r = document.querySelector(`main [data-index="${i}"]`)?.getBoundingClientRect();
				return !!r && r.top > 0 && r.bottom < innerHeight;
			}, i)
		)
		.toBe(true);
	return topOf(page, i);
}

/** Where the page has stopped scrolling: the same place in two looks, two frames apart. */
async function settledScroll(page: Page) {
	let was = NaN;
	await expect
		.poll(async () => {
			const before = was;
			was = await page.evaluate(
				() =>
					new Promise<number>((done) =>
						requestAnimationFrame(() => requestAnimationFrame(() => done(scrollY)))
					)
			);
			return was === before;
		})
		.toBe(true);
	return was;
}

const busy = { status: 503, body: { error: { code: 'unavailable', message: 'busy' } } };
const SIZES = [
	{ width: 320, height: 800 },
	{ width: 390, height: 800 },
	{ width: 1024, height: 900 },
	{ width: 1366, height: 900 }
];

for (const viewport of SIZES) {
	test.describe(`Search at ${viewport.width} px`, () => {
		test.use({ viewport });

		for (const colorMode of ['light', 'dark'] as const) {
			test.describe(colorMode, () => {
				test.use({ themeId: `riverstone-${colorMode}`, colorMode });
				test('one scroll region, and the end line is under the last row', async ({
					page,
					go,
					mock
				}) => {
					server(mock, () => body(hits(50)));
					await go('/search?q=lantern');
					await ready(page);
					const at = await list(page).evaluate((g) => ({
						inner: g.scrollHeight - g.clientHeight,
						overflow: getComputedStyle(g).overflowY
					}));
					expect(at).toEqual({ inner: 0, overflow: 'visible' });
					// Not on screen with the first rows: it would read as if they were all.
					await expect(page.getByTestId('results-end')).not.toBeInViewport();
					// Not by the End key: the browser animates that, and would go on after a jump.
					await page.evaluate(() => scrollTo(0, document.documentElement.scrollHeight));
					await expect(rowAt(page, 49)).toBeInViewport();
					const last = (await rowAt(page, 49).boundingBox())!;
					const end = (await page.getByTestId('results-end').boundingBox())!;
					expect(end.y).toBeGreaterThanOrEqual(last.y + last.height);
					expect(end.y - (last.y + last.height)).toBeLessThan(40);
					await expectNoA11yViolations(page);
				});
			});
		}

		for (const way of ['Back', 'Escape'] as const) {
			test(`${way} from the drawer returns to the same row at the same place`, async ({
				page,
				go,
				mock
			}) => {
				server(mock, () => body(hits(50)));
				await go('/search?q=lantern');
				await ready(page);
				const before = await bring(page, 30);
				await rowAt(page, 30)
					.locator('.rr-title')
					.click({ position: { x: 5, y: 5 } });
				await expect(drawer(page)).toBeVisible();
				if (way === 'Back') await page.goBack();
				else await page.keyboard.press('Escape');
				await expect(drawer(page)).toHaveCount(0);
				await focusedInView(page, 30);
				expect(await topOf(page, 30)).toBe(before);
			});
		}

		test('after j in the drawer, closing it shows the row it ended on', async ({
			page,
			go,
			mock
		}) => {
			server(mock, () => body(hits(50)));
			await go('/search?q=lantern');
			await ready(page);
			await rowAt(page, 2)
				.locator('.rr-title')
				.click({ position: { x: 5, y: 5 } });
			await expect(drawer(page)).toBeVisible();
			for (let i = 0; i < 25; i++) await page.keyboard.press('j');
			await expect(page).toHaveURL(new RegExp(hashOf(28)));
			await page.keyboard.press('Escape');
			await expect(drawer(page)).toHaveCount(0);
			await focusedInView(page, 27);
		});

		test('the arrows, Page keys, Home and End never leave the row under a bar', async ({
			page,
			go,
			mock
		}) => {
			server(mock, () => body(hits(50)));
			await go('/search?q=lantern');
			await ready(page);
			await rowAt(page, 0).focus();
			for (let i = 1; i <= 20; i++) await page.keyboard.press('ArrowDown');
			await focusedInView(page, 20);
			for (let i = 1; i <= 15; i++) await page.keyboard.press('ArrowUp');
			await focusedInView(page, 5);
			await page.keyboard.press('PageDown');
			await expect(rowAt(page, 5)).not.toBeFocused();
			const down = await page.evaluate(() =>
				Number((document.activeElement as HTMLElement).dataset.index)
			);
			expect(down).toBeGreaterThan(8);
			expect(down).toBeLessThan(18);
			await focusedInView(page, down);
			await page.keyboard.press('PageUp');
			await focusedInView(page, 5);
			await page.keyboard.press('End');
			await focusedInView(page, 49);
			await page.keyboard.press('Home');
			await focusedInView(page, 0);
		});

		test('Skip to results lands on the active row, from anywhere in the page', async ({
			page,
			go,
			mock
		}) => {
			server(mock, () => body(hits(50)));
			await go('/search?q=lantern');
			await ready(page);
			await bring(page, 40);
			await page.getByTestId('skip-to-results').focus();
			await page.keyboard.press('Enter');
			await focusedInView(page, 0);
		});
	});
}

for (const viewport of [SIZES[2]!, SIZES[3]!]) {
	test(`at ${viewport.width} px the open drawer stays in the window and scrolls itself`, async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize(viewport);
		server(mock, () => body(hits(50)));
		await go('/search?q=lantern');
		await ready(page);
		await bring(page, 30);
		await rowAt(page, 30)
			.locator('.rr-title')
			.click({ position: { x: 5, y: 5 } });
		await expect(drawer(page)).toBeVisible();
		// Applying a theme clears the root's own custom properties: nothing pinned may rest on them.
		await page.evaluate(() => {
			const root = document.documentElement.style;
			for (const k of [...root]) if (k.startsWith('--')) root.removeProperty(k);
		});
		const top = await pinned(page);
		const placed = async () => {
			const b = (await drawer(page).boundingBox())!;
			return [Math.round(b.y), Math.round(b.y + b.height)];
		};
		// The toolbar is pinned under the query bar, whole, and the drawer starts under both.
		await expect
			.poll(() =>
				page.evaluate(() => {
					const at = (s: string) => document.querySelector(s)!.getBoundingClientRect();
					return at('.tb').top - at('[data-search-bar]').bottom;
				})
			)
			.toBe(0);
		await expect(page.getByTestId('results-count')).toBeInViewport({ ratio: 1 });
		await expect(drawer(page).locator('header')).toBeInViewport({ ratio: 1 });
		await expect.poll(placed).toEqual([Math.round(top), viewport.height]);
		// The page scrolls on beside it, both ways, and it stays where it is.
		await page.evaluate(() => scrollBy(0, -400));
		await expect.poll(placed).toEqual([Math.round(top), viewport.height]);
		// Back at the top of the page it starts under the toolbar, never over it.
		await page.evaluate(() => scrollTo(0, 0));
		const tools = (await page.getByTestId('results-toolbar').boundingBox())!;
		await expect
			.poll(async () => (await placed())[0]!)
			.toBeGreaterThanOrEqual(viewport.width < 1366 ? Math.round(tools.y + tools.height) : 0);
	});
}

// Safari has no scroll anchoring: the list keeps the place by itself.
for (const anchoring of ['auto', 'none']) {
	for (const width of [390, 1366]) {
		test.describe(`rows above the reader, overflow-anchor ${anchoring}, ${width} px`, () => {
			test.use({ viewport: { width, height: 800 } });
			const T0 = 1_767_225_600;
			const row = (id: number, read = true) => ({
				id,
				created_at: T0 + id * 60,
				read,
				torrent: hit({ id, hash: hashOf(id), title: `Lantern Keeper ${id}` })
			});
			const rows = (from: number, n: number, read = true) =>
				Array.from({ length: n }, (_, i) => row(from - i, read));
			const saved = (unread: number) => ({
				alert: true,
				alerts: 40,
				ast: { op: 'word' as const, field: 'any' as const, word: 'lantern' },
				created_at: T0,
				id: 1,
				last_alert_at: T0,
				name: 'Lantern',
				paused: false,
				q: 'lantern',
				rss: false,
				sort: null,
				unread,
				updated_at: T0
			});
			function alerts(mock: OpenApiMock, items: ReturnType<typeof rows>, unread: number) {
				mock.on('getSavedSearch', saved(unread));
				mock.on('listAlerts', { items, next_cursor: null });
				mock.on('markAlertsRead', { ok: true });
			}

			for (const deep of [15, 39]) {
				test(`a banner, then 5 new rows: row ${deep} stays where it is`, async ({
					page,
					go,
					mock
				}) => {
					const events = await liveEvents(page);
					alerts(mock, rows(40, 40), 0);
					await go('/alerts/1');
					await page.addStyleTag({ content: `html { overflow-anchor: ${anchoring}; }` });
					await expect(rowAt(page, 0)).toBeVisible();
					const target = page.getByTestId(`alert-row-${40 - deep}`);
					await bring(page, deep);
					const before = Math.round((await target.boundingBox())!.y);
					await expect
						.poll(() => page.evaluate(() => window.__sse?.requests.length ?? 0))
						.toBeGreaterThan(0);
					mock.on('getSavedSearch', saved(5));
					await events.send('alerts', {
						saved_search: 1,
						matched: 5,
						alert: 45,
						max_id: 45,
						notify: true
					});
					await expect(page.getByTestId('alert-banner')).toBeAttached();
					await expect.poll(async () => Math.round((await target.boundingBox())!.y)).toBe(before);
					alerts(mock, [...rows(45, 5, false), ...rows(40, 40)], 5);
					await page.getByTestId('alert-show').evaluate((b: HTMLElement) => b.click());
					await expect(list(page).locator('[data-index]').last()).toHaveAttribute(
						'data-index',
						/\d/
					);
					await expect.poll(() => mock.calls('markAlertsRead').length).toBeGreaterThan(0);
					await expect(page.getByTestId('alert-banner')).toHaveCount(0);
					await expect
						.poll(async () => Math.round((await target.boundingBox())?.y ?? NaN))
						.toBe(before);
				});
			}
		});
	}
}

test.describe('the filter rail', () => {
	const rail = (page: Page) => page.locator('#search-rail');
	async function open(page: Page, height: number, go: (path: string) => Promise<unknown>) {
		await page.setViewportSize({ width: 1366, height });
		await go('/search?q=lantern');
		await ready(page);
		// The mock's facets are few: a rail as tall as the real one (about 1,250 px), a control last.
		await rail(page).evaluate((r) => {
			const tall = document.createElement('div');
			tall.style.paddingTop = '1200px';
			tall.innerHTML = '<button type="button">Last filter</button>';
			r.append(tall);
		});
	}

	test('stays beside the rows in its own scroll area, and hands the wheel on at its end', async ({
		page,
		go,
		mock
	}) => {
		server(mock, () => body(hits(50)));
		await open(page, 700, go);
		await bring(page, 25);
		const bar = await page.evaluate(
			() => document.querySelector('[data-search-bar]')!.getBoundingClientRect().bottom
		);
		const b = (await rail(page).boundingBox())!;
		expect(Math.round(b.y)).toBe(Math.round(bar));
		expect(b.y + b.height).toBeLessThanOrEqual(700);
		// Focus on a filter below the fold brings it in.
		const last = rail(page).getByRole('button', { name: 'Last filter' });
		await last.focus();
		await expect(last).toBeInViewport({ ratio: 1 });
		// The wheel moves the rail, then the page once the rail is at its end.
		await rail(page).evaluate((r) => (r.scrollTop = r.scrollHeight));
		const before = await page.evaluate(() => scrollY);
		await page.mouse.move(b.x + 40, b.y + 200);
		await expect
			.poll(async () => {
				await page.mouse.wheel(0, 120);
				return page.evaluate(() => scrollY);
			})
			.toBeGreaterThan(before);
	});

	test('a short window pins nothing, so the rows keep the room', async ({ page, go, mock }) => {
		server(mock, () => body(hits(50)));
		await open(page, 600, go);
		expect(
			await page.evaluate(() =>
				['[data-search-bar]', '.tb', '#search-rail'].map(
					(s) => getComputedStyle(document.querySelector(s)!).position === 'sticky'
				)
			)
		).toEqual([false, false, false]);
	});
});

const rect = (page: Page) =>
	page.evaluate(() => {
		const r = document.activeElement!.getBoundingClientRect();
		return { top: Math.round(r.top), bottom: Math.round(r.bottom), window: innerHeight };
	});
/** Presses `key` until row `index` has focus. */
async function pressTo(page: Page, key: string, index: number) {
	for (let i = 0; i < 60; i++) {
		if (await rowAt(page, index).evaluateAll((els) => els[0] === document.activeElement)) return;
		const from = await page.evaluate(() => document.activeElement?.getAttribute('data-index'));
		await page.keyboard.press(key);
		await expect
			.poll(() => page.evaluate(() => document.activeElement?.getAttribute('data-index')))
			.not.toBe(from);
	}
	throw new Error(`row ${index} never took focus`);
}

for (const [width, height] of [
	[390, 800],
	[1366, 900],
	[683, 384],
	[812, 320]
] as const) {
	test(`at ${width} × ${height} the arrows and Home stop a row at the bars, not short of them`, async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width, height });
		server(mock, () => body(hits(50)));
		await go('/search?q=lantern');
		await ready(page);
		await rowAt(page, 0).focus();
		await page.keyboard.press('End');
		await expect(rowAt(page, 49)).toBeFocused();
		await expect.poll(async () => (await rect(page)).bottom).toBe(height);
		await pressTo(page, 'ArrowUp', 30);
		const top = Math.round(await pinned(page));
		await expect.poll(async () => (await rect(page)).top).toBe(top);
		await page.keyboard.press('Home');
		await expect(rowAt(page, 0)).toBeFocused();
		await expect.poll(async () => (await rect(page)).top).toBe(top);
	});
}

test('a row brought in at the bottom is clear of the bulk bar', async ({ page, go, mock }) => {
	await page.setViewportSize({ width: 1366, height: 900 });
	server(mock, () => body(hits(50)));
	await go('/search?q=lantern');
	await ready(page);
	await rowAt(page, 0).focus();
	await page.keyboard.press('x');
	const bar = page.locator('.bb');
	await expect(bar).toBeVisible();
	await pressTo(page, 'ArrowDown', 25);
	await expect
		.poll(async () => Math.round((await bar.boundingBox())!.y) - (await rect(page)).bottom)
		.toBe(0);
});

for (const width of [1024, 1366, 1920]) {
	for (const [way, moves] of [
		['Escape', 0],
		['Escape', 2],
		['Back', 0],
		['Back', 2]
	] as const) {
		test(`Cards at ${width} px: ${way} after ${moves} × j returns to the drawer's tile`, async ({
			page,
			mock
		}) => {
			await page.setViewportSize({ width, height: 900 });
			server(mock, () => body(hits(50)));
			await page.goto('/search?q=lantern&density=cards');
			await ready(page);
			const tile = (n: number) => page.locator(`main .cd-tile[data-hash="${hashOf(n)}"]`);
			await expect(tile(1)).toBeVisible();
			const scrolled = 1300;
			await page.evaluate((y) => scrollTo(0, y), scrolled);
			await expect.poll(() => page.evaluate(() => scrollY)).toBe(scrolled);
			// The first tile whole on screen, and not the row's own: any column may be the one opened.
			const open = await page.locator('main .cd-tile').evaluateAll((els) => {
				const seen = els.filter((e) => {
					const r = e.getBoundingClientRect();
					return r.top > 150 && r.bottom < innerHeight;
				});
				return seen[Math.min(1, seen.length - 1)]!.getAttribute('data-hash')!;
			});
			const n = Array.from({ length: 50 }, (_, i) => i + 1).find((i) => hashOf(i) === open)!;
			const before = Math.round((await tile(n).boundingBox())!.y);
			await tile(n).locator('.cd-title').click();
			await expect(drawer(page)).toBeVisible();
			// While it's open, its tile stays in view however the columns change.
			await expect(tile(n)).toBeInViewport();
			for (let i = 0; i < moves; i++) {
				await page.keyboard.press('j');
				await expect(page).toHaveURL(new RegExp(hashOf(n + i + 1)));
			}
			if (way === 'Back') await page.goBack();
			else await page.keyboard.press('Escape');
			await expect(drawer(page)).toHaveCount(0);
			await expect(tile(n + moves)).toBeFocused();
			await expect(tile(n + moves)).toBeInViewport({ ratio: 1 });
			if (!moves)
				await expect.poll(async () => Math.round((await tile(n).boundingBox())!.y)).toBe(before);
		});
	}
}

test.describe('Cards: the columns change', () => {
	const cards = async (page: Page, mock: OpenApiMock, width: number, height: number) => {
		await page.setViewportSize({ width, height });
		server(mock, () => body(hits(50)));
		await page.goto('/search?q=lantern&density=cards');
		await ready(page);
		await expect(page.locator('main .cd-tile').first()).toBeVisible();
	};
	const columns = (page: Page) =>
		page
			.locator('main .cd-row')
			.first()
			.evaluate((r) => getComputedStyle(r).gridTemplateColumns.split(' ').length);
	/** The first tile whose top is on screen. */
	const first = (page: Page) =>
		page
			.locator('main .cd-tile')
			.evaluateAll((els) =>
				els.find((e) => e.getBoundingClientRect().top >= 0)!.getAttribute('data-hash')!
			);
	/** Scrolls to `y` and waits for tiles to be drawn there. */
	const down = async (page: Page, y: number) => {
		await page.evaluate((y) => scrollTo(0, y), y);
		await expect
			.poll(() =>
				page.locator('main .cd-tile').evaluateAll((els) =>
					els.some((e) => {
						const top = e.getBoundingClientRect().top;
						return top >= 0 && top < innerHeight;
					})
				)
			)
			.toBe(true);
	};

	test('a reader far from the active tile keeps the tiles on screen', async ({ page, mock }) => {
		await cards(page, mock, 1366, 900);
		const before = await columns(page);
		await down(page, 1800);
		const tile = page.locator(`main .cd-tile[data-hash="${await first(page)}"]`);
		await page.setViewportSize({ width: 1100, height: 900 });
		await expect.poll(() => columns(page)).toBeLessThan(before);
		await expect(tile).toBeInViewport({ ratio: 1 });
	});

	const TURNS = [
		[844, 390, 390, 800],
		[390, 800, 844, 390]
	] as const;
	for (const [w, h, w2, h2] of [[1366, 900, 1100, 900] as const, ...TURNS]) {
		test(`focus left on a far tile doesn't pull the page back, ${w} → ${w2} px`, async ({
			page,
			mock
		}) => {
			await cards(page, mock, w, h);
			const before = await columns(page);
			const one = page.locator(`main .cd-tile[data-hash="${hashOf(1)}"]`);
			await one.focus();
			await down(page, 3000);
			const tile = page.locator(`main .cd-tile[data-hash="${await first(page)}"]`);
			await page.setViewportSize({ width: w2, height: h2 });
			await expect.poll(() => columns(page)).not.toBe(before);
			await expect(tile).toBeInViewport();
			await expect(one).toBeFocused();
			await expect(one).not.toBeInViewport();
		});
	}
	for (const [w, h, w2, h2] of TURNS) {
		test(`turned round with the drawer open, ${w} → ${w2} px: closing shows its tile`, async ({
			page,
			mock
		}) => {
			await cards(page, mock, w, h);
			const before = await columns(page);
			await down(page, 3000);
			const tile = page.locator(`main .cd-tile[data-hash="${await first(page)}"]`);
			await tile.locator('.cd-title').click();
			await expect(drawer(page)).toBeVisible();
			await page.setViewportSize({ width: w2, height: h2 });
			await expect.poll(() => columns(page)).not.toBe(before);
			await page.keyboard.press('Escape');
			await expect(drawer(page)).toHaveCount(0);
			await expect(tile).toBeFocused();
			await expect(tile.locator('.cd-title')).toBeInViewport({ ratio: 1 });
		});
	}

	for (const [width, height] of [
		[844, 390],
		[683, 384]
	] as const) {
		test(`a first load at ${width} × ${height} starts at the page's top`, async ({
			page,
			mock
		}) => {
			await cards(page, mock, width, height);
			await expect.poll(() => columns(page)).toBeGreaterThan(1);
			expect(await page.evaluate(() => scrollY)).toBe(0);
		});
	}

	test('coming from the List at the page’s top stays there', async ({ page, go, mock }) => {
		await page.setViewportSize({ width: 1366, height: 900 });
		server(mock, () => body(hits(50)));
		await go('/search?q=lantern');
		await ready(page);
		await bring(page, 26);
		await rowAt(page, 26)
			.locator('.rr-title')
			.click({ position: { x: 5, y: 5 } });
		await expect(drawer(page)).toBeVisible();
		await page.goBack();
		await expect(drawer(page)).toHaveCount(0);
		await focusedInView(page, 26);
		await page.evaluate(() => scrollTo(0, 0));
		await page.locator('.tb select').last().selectOption('cards');
		await expect(page.locator('main .cd-tile').first()).toBeVisible();
		await expect.poll(() => columns(page)).toBeGreaterThan(1);
		expect(await page.evaluate(() => scrollY)).toBe(0);
	});
});

test.describe('what the rows are is said where the reader is', () => {
	for (const viewport of [SIZES[1]!, { width: 1366, height: 800 }]) {
		for (const density of ['comfortable', 'cards']) {
			test(`a failed search shows from mid-list, ${density}, ${viewport.width} px`, async ({
				page,
				mock
			}) => {
				await page.setViewportSize(viewport);
				let failing = false;
				server(mock, () => (failing ? busy : body(hits(50))));
				await page.goto(`/search?q=lantern&density=${density}`);
				await ready(page);
				await expect(rowAt(page, 0)).toBeVisible();
				await page.evaluate(() => scrollTo(0, 1200));
				await expect.poll(() => page.evaluate(() => scrollY)).toBe(1200);
				failing = true;
				const box = page.getByRole('combobox', { name: 'Search torrents' });
				await box.focus();
				await page.keyboard.press('End');
				await page.keyboard.type(' keeper');
				await page.keyboard.press('Enter');
				const error = page.getByTestId('results-error');
				await expect(error).toBeInViewport({ ratio: 1 });
				await expect(page.getByRole('button', { name: 'Retry' })).toBeInViewport({ ratio: 1 });
				// Under the pinned bars it would be in the window and still unseen.
				expect((await error.boundingBox())!.y).toBeGreaterThanOrEqual(await pinned(page));
				// It stays: the banner's own arrival doesn't move the page back.
				await expect(box).toBeFocused();
				await expect(rowAt(page, 0)).toBeInViewport();
			});
		}

		test(`a failed search shows from under the bars too, ${viewport.width} px`, async ({
			page,
			go,
			mock
		}) => {
			await page.setViewportSize(viewport);
			let failing = false;
			server(mock, () => (failing ? busy : body(hits(50))));
			await go('/search?q=lantern');
			await ready(page);
			await expect(rowAt(page, 0)).toBeVisible();
			const box = page.getByRole('combobox', { name: 'Search torrents' });
			await box.focus();
			await page.keyboard.press('End');
			await expect(page.locator('#search-query-message[data-live]')).toBeAttached();
			// The results' top is in the window, and behind the pinned bars.
			await page.evaluate(() => {
				const results = document.querySelector('section.rp')!;
				scrollBy(0, results.getBoundingClientRect().top - 20);
			});
			await settledScroll(page);
			// Before the typing: the bar may search without waiting for Enter.
			failing = true;
			await page.keyboard.type(' keeper');
			await page.keyboard.press('Enter');
			const error = page.getByTestId('results-error');
			await expect(error).toBeInViewport({ ratio: 1 });
			await expect
				.poll(async () => (await error.boundingBox())!.y - (await pinned(page)))
				.toBeGreaterThanOrEqual(0);
		});

		test(`an expired page says it started over, ${viewport.width} px`, async ({
			page,
			go,
			mock
		}) => {
			await page.setViewportSize(viewport);
			let expired = false;
			server(mock, (sent) => {
				if (!sent.cursor || expired) return body(hits(50), { next_cursor: 'p2', total: 100 });
				expired = true;
				return {
					status: 410,
					body: { error: { code: 'cursor_expired', message: 'expired', field: 'cursor' } }
				};
			});
			await go('/search?q=lantern');
			await ready(page);
			// All 50 rows' room, or the page's end isn't the list's yet.
			await expect
				.poll(() => page.evaluate(() => document.documentElement.scrollHeight))
				.toBeGreaterThan(50 * 60);
			await page.evaluate(() => scrollTo(0, document.documentElement.scrollHeight));
			const said = page.getByTestId('results-expired');
			await expect(said).toBeInViewport({ ratio: 1 });
			expect((await said.boundingBox())!.y).toBeGreaterThanOrEqual(await pinned(page));
		});
	}

	for (const width of [390, 1366]) {
		test(`an expired page keeps the keyboard with its message, ${width} px`, async ({
			page,
			go,
			mock
		}) => {
			await page.setViewportSize({ width, height: 800 });
			let expired = false;
			let second = 0;
			server(mock, (sent) => {
				if (!sent.cursor) return body(hits(50), { next_cursor: 'p2', total: 100 });
				if (expired) {
					second++;
					return body(hits(50, 50), { total: 100 });
				}
				expired = true;
				return {
					status: 410,
					body: { error: { code: 'cursor_expired', message: 'expired', field: 'cursor' } }
				};
			});
			await go('/search?q=lantern');
			await ready(page);
			await page.locator('[data-results-more]').focus();
			const said = page.getByTestId('results-expired');
			await expect(said).toBeInViewport({ ratio: 1 });
			await focusedInView(page, 0);
			// The list has started over: Load more is back, and nothing has asked for page 2.
			await expect(page.locator('[data-results-more]')).toBeAttached();
			await focusedInView(page, 0);
			await expect(said).toBeInViewport({ ratio: 1 });
			expect(second).toBe(0);
		});

		for (const last of [false, true]) {
			test(`a late ${last ? 'last' : 'middle'} page leaves a reader who scrolled away, ${width} px`, async ({
				page,
				go,
				mock
			}) => {
				await page.setViewportSize({ width, height: 800 });
				let answer = () => {};
				const held = new Promise<void>((done) => (answer = done));
				server(mock, () => body(hits(50), { next_cursor: 'p2', total: 150 }));
				await page.route('**/api/v1/search', async (route) => {
					if (!(route.request().postDataJSON() as { cursor?: string }).cursor)
						return route.fallback();
					await held;
					await route.fulfill({
						json: body(hits(50, 50), { next_cursor: last ? null : 'p3', total: 150 })
					});
				});
				await go('/search?q=lantern');
				await ready(page);
				await page.locator('[data-results-more]').focus();
				await page.mouse.move(width / 2, 500);
				await page.mouse.wheel(0, -1500);
				await expect(page.locator('[data-results-more]')).not.toBeInViewport();
				const y = await settledScroll(page);
				const tall = await page.evaluate(() => document.documentElement.scrollHeight);
				answer();
				await expect
					.poll(() => page.evaluate(() => document.documentElement.scrollHeight))
					.toBeGreaterThan(tall + 1000);
				await expect(
					page.locator(last ? '[data-results-end]' : '[data-results-more]')
				).toBeFocused();
				expect(await page.evaluate(() => scrollY)).toBe(y);
			});
		}
	}

	test('a page after a failed one, and a middle page, hand focus to their first row', async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize(SIZES[3]!);
		let failing = false;
		server(mock, (sent) => {
			const from = sent.cursor ? Number(sent.cursor) : 0;
			if (failing) return busy;
			return body(hits(50, from), {
				next_cursor: from < 100 ? String(from + 50) : null,
				total: 150
			});
		});
		await go('/search?q=lantern');
		await ready(page);
		// A middle page: Load more is still there after it.
		await page.locator('[data-results-more]').focus();
		await focusedInView(page, 50);
		failing = true;
		await page.locator('[data-results-more]').focus();
		const retry = page.locator('[data-results-retry]');
		await expect(retry).toBeFocused();
		failing = false;
		await page.keyboard.press('Enter');
		// The last page: its first row, not the end line past all of them.
		await focusedInView(page, 100);
		await expect(page.getByTestId('results-end')).toBeAttached();
	});

	test('a focused row that a new answer moves far down is brought in', async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize(SIZES[3]!);
		let turned = false;
		server(mock, () => body(turned ? hits(50).reverse() : hits(50)));
		await go('/search?q=lantern');
		await ready(page);
		await rowAt(page, 2).focus();
		turned = true;
		// The Sort control's own change, without a press, which would take the focus from the row.
		await page.locator('.tb select[id$="-sort"]').evaluate((el: HTMLSelectElement) => {
			el.value = [...el.options].find((o) => o.label === 'Largest')!.value;
			el.dispatchEvent(new Event('change', { bubbles: true }));
		});
		await expect(page).toHaveURL(/sort=-size/);
		await focusedInView(page, 47);
	});
});

/** A page of 50 rows with its live count registered, and the event that brings the banner. */
async function liveRows(
	page: Page,
	mock: OpenApiMock,
	query = '',
	answer: Parameters<typeof server>[1] = () => body(hits(50))
) {
	const events = await liveEvents(page);
	server(mock, answer);
	mock.on('registerSearchLive', { status: 200, body: { id: 'a1', since: 100 } });
	await page.goto(`/search?q=lantern${query}`);
	await ready(page);
	await expect(rowAt(page, 0)).toBeVisible();
	await expect
		.poll(() => events.answered('/api/v1/search/live'), { timeout: 10_000 })
		.toBeGreaterThan(0);
	const banner = page.locator('.lv-banner');
	return {
		banner,
		arrive: async () => {
			await events.send('search_live', { id: 'a1', matched: 4, through: 105 });
			await expect(banner).toBeVisible();
		}
	};
}
/** The focused row is whole between the banner and the window's end. */
const clearOf = (page: Page) =>
	expect
		.poll(() =>
			page.evaluate(() => {
				const row = document.activeElement!.closest('[data-index]')?.getBoundingClientRect();
				const edge = document.querySelector('.lv-banner')!.getBoundingClientRect().bottom;
				return !!row && row.top >= edge - 1 && row.bottom <= innerHeight + 1;
			})
		)
		.toBe(true);

for (const [width, height] of [
	[390, 800],
	[768, 800],
	[1366, 800],
	[812, 320]
] as const) {
	test(`"N new results" stays in view at ${width} × ${height} and moves nobody`, async ({
		page,
		mock
	}) => {
		await page.setViewportSize({ width, height });
		const { banner, arrive } = await liveRows(page, mock);
		await bring(page, 12);
		// A focused row the reader has scrolled away from pulls nobody back either.
		await rowAt(page, 0).evaluate((el: HTMLElement) => el.focus({ preventScroll: true }));
		const before = await topOf(page, 12);
		await arrive();
		await expect(banner).toBeInViewport({ ratio: 1 });
		await expect
			.poll(async () => Math.round((await banner.boundingBox())!.y))
			.toBe(Math.round(await pinned(page)));
		await expect.poll(() => topOf(page, 12)).toBe(before);
	});

	for (const density of ['comfortable', 'compact']) {
		test(`"N new results" uncovers the focused row at ${width} × ${height}, ${density}`, async ({
			page,
			mock
		}) => {
			await page.setViewportSize({ width, height });
			const { arrive } = await liveRows(page, mock, `&density=${density}`);
			await rowAt(page, 0).focus();
			// Past two windows down, the count waits: nothing arrives.
			const at = height < 400 ? 5 : 15;
			await page.keyboard.press('End');
			await expect(rowAt(page, 49)).toBeFocused();
			await pressTo(page, 'ArrowUp', at);
			// The row is right under the bars, where the banner comes.
			const top = Math.round(await pinned(page));
			await expect.poll(async () => (await rect(page)).top).toBe(top);
			await arrive();
			await clearOf(page);
			await expect(rowAt(page, at)).toBeFocused();
			await page.keyboard.press('ArrowUp');
			await expect(rowAt(page, at - 1)).toBeFocused();
			await clearOf(page);
		});
	}
}

test('"N new results" uncovers the focused row in Table', async ({ page, mock }) => {
	await page.setViewportSize({ width: 1366, height: 800 });
	const { arrive } = await liveRows(page, mock, '&view=table');
	await rowAt(page, 3).focus();
	// The room the restart tray makes at the page's end: a row can reach the bars.
	await page.evaluate(() => {
		document.body.style.paddingBottom = '400px';
		scrollTo(0, 300); // the bars are at their place only once the page scrolls
	});
	const top = Math.round(await pinned(page));
	await page.evaluate((top) => {
		scrollBy(0, document.activeElement!.getBoundingClientRect().top - top);
	}, top);
	await expect.poll(async () => (await rect(page)).top).toBe(top);
	await arrive();
	await clearOf(page);
	await expect(rowAt(page, 3)).toBeFocused();
	await page.keyboard.press('ArrowUp');
	await expect(rowAt(page, 2)).toBeFocused();
	await clearOf(page);
});

for (const [width, height] of [
	[1024, 768],
	[1366, 768],
	[1920, 1080]
] as const) {
	test(`in Table, Show can be clicked over the column names at ${width} × ${height}`, async ({
		page,
		mock
	}) => {
		await page.setViewportSize({ width, height });
		const { banner, arrive } = await liveRows(page, mock, '&view=table');
		await rowAt(page, 0).focus();
		await pressTo(page, 'ArrowDown', 25);
		await pressTo(page, 'ArrowUp', 17);
		await arrive();
		const calls = mock.calls('searchPost').length;
		// What a press there reaches. Checked first: click() would scroll the page until it's free.
		const show = page.getByTestId('results-live-show');
		await settledScroll(page);
		expect(
			await show.evaluate((el) => {
				const r = el.getBoundingClientRect();
				const at = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
				return el.contains(at) ? 'Show' : at?.outerHTML.slice(0, 80);
			})
		).toBe('Show');
		await show.click();
		await expect(banner).toHaveCount(0);
		expect(mock.calls('searchPost').length).toBeGreaterThan(calls);
		await expect(rowAt(page, 0)).toBeFocused();
	});
}

for (const [width, view] of [
	[390, 'list'],
	[1366, 'list'],
	[1366, 'table']
] as const) {
	test(`news that comes while the drawer is open is still there after it, over no row, ${view}, ${width} px`, async ({
		page,
		mock
	}) => {
		// As in Chrome 141: a row on screen stays where it is, whatever its scroll margin.
		await page.addInitScript(() => (Element.prototype.scrollIntoView = () => {}));
		await page.setViewportSize({ width, height: 800 });
		const { banner, arrive } = await liveRows(page, mock, `&view=${view}`);
		await rowAt(page, 0).focus();
		await page.keyboard.press('End');
		await expect(rowAt(page, 49)).toBeFocused();
		await pressTo(page, 'ArrowUp', 15);
		await page.keyboard.press('Enter');
		await expect(drawer(page)).toBeVisible();
		await arrive();
		await page.keyboard.press('Escape');
		await expect(drawer(page)).toHaveCount(0);
		await expect(rowAt(page, 15)).toBeFocused();
		await expect(banner).toBeVisible();
		await clearOf(page);
	});
}

// A notice above the list that comes or goes with a new answer moves the list in the same moment.
for (const width of [390, 1366]) {
	for (const goes of [true, false]) {
		test(`a new sort starts at its first row when a notice ${goes ? 'goes' : 'comes'} with it, ${width} px`, async ({
			page,
			mock
		}) => {
			await page.setViewportSize({ width, height: 800 });
			server(mock, (sent) =>
				body(hits(50), {
					notices: goes === ((sent as { sort?: string }).sort === '-size') ? [] : ['adult_hidden']
				})
			);
			await page.goto('/search?q=lantern');
			await ready(page);
			await bring(page, 20);
			await page.locator('.tb select[id$="-sort"]').evaluate((el: HTMLSelectElement) => {
				el.value = [...el.options].find((o) => o.label === 'Largest')!.value;
				el.dispatchEvent(new Event('change', { bubbles: true }));
			});
			await expect(page.getByTestId('results-adult-hidden')).toHaveCount(goes ? 0 : 1);
			await settledScroll(page);
			await expect(rowAt(page, 0)).toBeInViewport({ ratio: 1 });
			expect(await topOf(page, 0)).toBeGreaterThanOrEqual(Math.round(await pinned(page)) - 1);
		});
	}
	for (const change of ['sort', 'query']) {
		test(`a new ${change} with the banner up starts at its first row, ${width} px`, async ({
			page,
			mock
		}) => {
			await page.setViewportSize({ width, height: 800 });
			const { banner, arrive } = await liveRows(page, mock);
			await bring(page, 20);
			await arrive();
			if (change === 'sort')
				await page.locator('.tb select[id$="-sort"]').evaluate((el: HTMLSelectElement) => {
					el.value = [...el.options].find((o) => o.label === 'Largest')!.value;
					el.dispatchEvent(new Event('change', { bubbles: true }));
				});
			else {
				await page.getByRole('combobox', { name: 'Search torrents' }).focus();
				await page.keyboard.press('End');
				await page.keyboard.type(' keeper');
				await page.keyboard.press('Enter');
			}
			await expect(banner).toHaveCount(0);
			await settledScroll(page);
			await expect(rowAt(page, 0)).toBeInViewport({ ratio: 1 });
			expect(await topOf(page, 0)).toBeGreaterThanOrEqual(Math.round(await pinned(page)) - 1);
		});
	}

	// Without a new answer, everyone stays where they are.
	for (const [where, past] of [
		['a little past the first row', 30],
		['mid-list', 1200]
	] as const) {
		test(`a notice that comes and goes leaves a reader ${where}, ${width} px`, async ({
			page,
			go,
			mock
		}) => {
			await page.setViewportSize({ width, height: 800 });
			server(mock, () => body(hits(50)));
			await go('/search?q=lantern');
			await ready(page);
			await expect(rowAt(page, 0)).toBeVisible();
			// Past the place where the first row stands at the bars.
			await page.evaluate(() => scrollTo(0, 300));
			const bars = await pinned(page);
			await page.evaluate(
				([bars, past]) => {
					const first = document
						.querySelector('main [data-index="0"]')!
						.getBoundingClientRect().top;
					scrollBy(0, first - bars! + past!);
				},
				[bars, past]
			);
			await expect.poll(() => topOf(page, 0).then((y) => y <= bars - past + 1)).toBe(true);
			const y = await settledScroll(page);
			const seen = Math.ceil(past / 64) + 1;
			const before = await topOf(page, seen);
			await page.evaluate(() => {
				const notice = document.createElement('div');
				notice.id = 'notice';
				notice.style.cssText = 'height: 60px; flex: none';
				document.querySelector('.rp-list')!.before(notice);
			});
			expect(await settledScroll(page)).toBeGreaterThanOrEqual(y);
			const at = await topOf(page, seen);
			// Near the first row the notice shows, so the rows make room; further down nothing moves.
			if (past > 1000) expect(at).toBe(before);
			await page.evaluate(() => document.getElementById('notice')!.remove());
			await settledScroll(page);
			expect(await topOf(page, seen)).toBe(at);
		});
	}
}

for (const width of [390, 1366]) {
	test(`"N new results" leaves a reader whose focus is on the whole results, ${width} px`, async ({
		page,
		mock
	}) => {
		await page.setViewportSize({ width, height: 800 });
		mock.on('searchHiddenCount', { hidden_total: 2 });
		const { arrive } = await liveRows(page, mock);
		// "2 hidden · Show" goes with its count, and hands its focus to the results as a whole.
		await page.locator('.tb').getByRole('button', { name: 'Show', exact: true }).click();
		await expect(page.locator('#results')).toBeFocused();
		await expect(page).toHaveURL(/hidden/);
		await expect(rowAt(page, 0)).toBeVisible();
		await bring(page, 18);
		const y = await settledScroll(page);
		expect(y).toBeGreaterThan(800);
		const at = await topOf(page, 18);
		await arrive();
		await settledScroll(page);
		expect(await topOf(page, 18)).toBe(at);
	});
}

for (const [width, density] of [
	[390, 'comfortable'],
	[390, 'compact'],
	[390, 'cards'],
	[768, 'comfortable'],
	[1366, 'comfortable'],
	[1366, 'compact']
] as const) {
	test(`the bulk bar doesn't cover the row it came for, ${width} px, ${density}`, async ({
		page,
		mock
	}) => {
		await page.setViewportSize({ width, height: 800 });
		server(mock, () => body(hits(50)));
		await page.goto(`/search?q=lantern&density=${density}`);
		await ready(page);
		await expect(rowAt(page, 0)).toBeVisible();
		// The arrows bring each row in by the least, so the focused one ends at the window's end.
		const first = density === 'cards' ? rowAt(page, 0).locator('.cd-tile') : rowAt(page, 0);
		await first.focus();
		for (let i = 0; i < 20; i++) {
			await page.keyboard.press('ArrowDown');
			await settledScroll(page);
		}
		await expect.poll(async () => (await rect(page)).bottom).toBeGreaterThan(700);
		await page.keyboard.press('x');
		const bar = page.locator('.bb');
		await expect(bar).toBeVisible();
		await expect
			.poll(async () => (await rect(page)).bottom - (await bar.boundingBox())!.y)
			.toBeLessThanOrEqual(1);
	});
}

/** What lies over the focused element at its middle, near its top or near its bottom, if anything. */
const covered = (page: Page) =>
	page.evaluate(() => {
		const el = document.activeElement!;
		const r = el.getBoundingClientRect();
		const name = `${el.tagName} "${(el.getAttribute('aria-label') ?? el.textContent ?? '').trim().slice(0, 40)}"`;
		if (r.width < 2 || r.height < 2) return null; // for screen readers only
		if (r.bottom <= 0 || r.top >= innerHeight) return `${name} is off screen`;
		const x = r.left + r.width / 2;
		for (const y of [r.top + 3, r.top + r.height / 2, r.bottom - 3]) {
			const top = document.elementFromPoint(x, y);
			if (!top || !(el.contains(top) || top.contains(el)))
				return `${name} at ${Math.round(y)}: under ${top?.className || top?.tagName}`;
		}
		return null;
	});

// WCAG 2.4.11, for everything the keyboard reaches, whatever is pinned.
for (const [width, height] of [
	[390, 800],
	[768, 800],
	[1366, 800],
	[320, 480]
] as const) {
	for (const bulk of [false, true]) {
		for (const [how, text] of [
			['100% text', 1],
			['200% text', 2],
			// Older browsers leave what is on screen where it is: here none of them helps at all.
			['no scroll margins', 1]
		] as const) {
			// The bulk bar and the query bar leave a low window no room for a row this tall.
			if (height === 480 && bulk && text > 1) continue;
			test(`nothing with focus is covered, ${width} × ${height}${bulk ? ', bulk bar' : ''}, ${how}`, async ({
				page,
				mock
			}) => {
				await page.setViewportSize({ width, height });
				if (text > 1) await enlarge(page, text);
				// A second page that fails: its message and Retry are under the rows.
				const { arrive } = await liveRows(page, mock, '', (sent) =>
					sent.cursor ? busy : body(hits(50), { next_cursor: 'p2', total: 100 })
				);
				if (how === 'no scroll margins')
					await page.addStyleTag({
						content: `#results, #results *:not([role$='grid']) { scroll-margin: 0 !important; }`
					});
				await bring(page, 12);
				await rowAt(page, 12).focus();
				if (bulk) {
					await page.keyboard.press('x');
					await expect(page.locator('.bb')).toBeVisible();
				} else if (height > 480) await arrive(); // two low windows down, it waits
				const seen: string[] = [];
				for (const [key, stops] of [
					['Shift+Tab', 30],
					['Tab', 60]
				] as const)
					for (let i = 0; i < stops; i++) {
						await page.keyboard.press(key);
						await settledScroll(page);
						// Past the page's first or last stop.
						if (await page.evaluate(() => document.activeElement === document.body)) break;
						const found = await covered(page);
						if (found) seen.push(`${key} ${i}: ${found}`);
					}
				expect(seen).toEqual([]);
			});
		}
	}
}

for (const width of [390, 1366]) {
	test(`using what is pinned leaves the page where it is, ${width} px`, async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width, height: 800 });
		server(mock, () => body(hits(50)));
		await go('/search?q=lantern');
		await ready(page);
		await bring(page, 25);
		const box = page.getByRole('combobox', { name: 'Search torrents' });
		await box.click();
		await expect(page.locator('#search-query-message[data-live]')).toBeAttached();
		const y = await settledScroll(page);
		await expect(rowAt(page, 25)).toBeInViewport();
		// Not a letter: that would run a new search, which rightly starts at its first row.
		for (const key of ['End', 'ArrowLeft', 'Home', 'ArrowRight']) {
			await page.keyboard.press(key);
			expect(await settledScroll(page)).toBe(y);
		}
		// By focus(), as Tab here would take a suggestion, which is a new search too.
		for (const name of ['Syntax', 'Builder', 'Natural phrasing']) {
			await page.locator('[data-search-bar]').getByRole('button', { name }).focus();
			expect(await settledScroll(page)).toBe(y);
		}
		// The toolbar is pinned from 1024 px, and the bulk bar everywhere.
		if (width >= 1024) {
			await page.locator('.tb select').first().focus();
			expect(await settledScroll(page)).toBe(y);
		}
		await rowAt(page, 25).focus();
		await page.keyboard.press('x');
		const bulk = page.locator('.bb');
		await expect(bulk).toBeVisible();
		const now = await settledScroll(page);
		await bulk.getByRole('button').first().focus();
		expect(await settledScroll(page)).toBe(now);
	});
}

for (const width of [390, 1366]) {
	test(`focus on Show, or in the drawer, moves no row under the banner at ${width} px`, async ({
		page,
		mock
	}) => {
		await page.setViewportSize({ width, height: 800 });
		const { banner, arrive } = await liveRows(page, mock);
		await rowAt(page, 0).focus();
		await page.keyboard.press('End');
		await expect(rowAt(page, 49)).toBeFocused();
		await pressTo(page, 'ArrowUp', 15);
		await arrive();
		await clearOf(page);
		const y = await settledScroll(page);
		await page.getByTestId('results-live-show').focus();
		expect(await settledScroll(page)).toBe(y);
		await rowAt(page, 15).focus();
		await page.keyboard.press('Enter');
		await expect(drawer(page).locator('h2').first()).toBeFocused();
		await expect(banner).toBeAttached();
		expect(await settledScroll(page)).toBe(y);
		await page.keyboard.press('Escape');
		await expect(drawer(page)).toHaveCount(0);
		await focusedInView(page, 15);
	});
}

for (const width of [390, 768, 1366]) {
	test(`the "Details couldn't load" box sticks under the query bar at ${width} px`, async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width, height: 800 });
		server(mock, () => body(hits(50)));
		await go('/search?q=lantern');
		await ready(page);
		// The page's own box, as routes/search draws it when the drawer's chunk fails (chunk-load).
		await page.evaluate(() => {
			const box = document.createElement('div');
			box.className = 'sticky top-0 z-10 mb-4 p-6';
			box.id = 'failed';
			box.textContent = 'failed';
			document.getElementById('results')!.prepend(box);
			scrollTo(0, 1500);
		});
		await expect
			.poll(() =>
				page.evaluate(() => {
					const at = (s: string) => document.querySelector(s)!.getBoundingClientRect();
					return Math.round(at('#failed').top - at('[data-search-bar]').bottom);
				})
			)
			.toBe(0);
	});
}
