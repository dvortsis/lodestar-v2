// S-search-3 against the OpenAPI mock: the results toolbar (count, sort, density, Create alert),
// the "Load more" fallback and end line under the list, no layout shift on a pasted link, and axe.
import type { Page } from '@playwright/test';
import { expectNoA11yViolations } from './a11y';
import {
	body,
	expect,
	hits,
	indexState,
	toAst,
	resultsCalls,
	row,
	rowOf,
	server
} from './search-results.fixtures';
import { test } from './support/test';

const count = (page: Page) => page.getByTestId('results-count');
const sortOf = (page: Page) => new URL(page.url()).searchParams.get('sort');
const sentSorts = (mock: Parameters<typeof resultsCalls>[0]) =>
	mock
		.calls('searchPost')
		.map((r) => r.postDataJSON() as { limit: number; sort: string | null })
		.filter((b) => b.limit !== 1)
		.map((b) => b.sort);

test('the count is the server’s, ≈ and compact only when it says so', async ({
	page,
	go,
	mock
}) => {
	server(mock, (sent) =>
		JSON.stringify(sent.ast).includes('many')
			? body(hits(3), { total: 2_400_000, total_approx: true })
			: body(hits(3), { total: 1284 })
	);
	await go('/search?q=lantern');
	await expect(count(page)).toHaveText('1,284 results');
	// Visual only: the panel's polite region announces it, once.
	await expect(count(page)).not.toHaveAttribute('aria-live');
	await go('/search?q=many');
	await expect(count(page)).toHaveText('≈ 2.4M results');
});

test('"N hidden · Show" counts what a filter rule hid, and Show adds them (P7)', async ({
	page,
	go,
	mock
}) => {
	server(mock, (sent) =>
		(sent as { hidden?: boolean }).hidden
			? body(hits(5), { total: 5 })
			: body(hits(3), { total: 3 })
	);
	// Asked after the rows, with the rows' query; held a moment so the count shows alone first.
	let release!: () => void;
	const held = new Promise<void>((r) => (release = r));
	mock.on('searchHiddenCount', async () => (await held, { hidden_total: 2 }));
	await go('/search?q=lantern');
	await expect(row(page, 1)).toBeVisible();
	await expect(count(page)).toHaveText('3 results');
	const box = await count(page).boundingBox();
	release();
	await expect(count(page)).toHaveText('3 results · 2 hidden by filters · Show', {
		useInnerText: true
	});
	// The line keeps its height: nothing under it moves.
	expect((await count(page).boundingBox())?.height).toBe(box?.height);
	const sent = mock.calls('searchHiddenCount').map((r) => r.postDataJSON());
	expect(sent).toHaveLength(1);
	expect(sent[0]).toMatchObject({ hidden: false, ast: toAst('lantern') });
	const show = page.getByRole('button', { name: 'Show', exact: true });
	await expect(show).toHaveAccessibleDescription('2 hidden by filters');
	await show.click();
	await expect.poll(() => new URL(page.url()).searchParams.get('hidden')).toBe('1');
	await expect(count(page)).toHaveText('5 results');
	// Focus goes to the results it opened, not the page.
	await expect(page.locator('#results')).toBeFocused();
	await expect(page.getByTestId('results-hidden-show')).toHaveCount(0);
	await expectNoA11yViolations(page);
});

test('sort goes to the URL and the request; Back walks it', async ({ page, go, mock }) => {
	server(mock, () => body(hits(3)));
	await go('/search?q=lantern');
	await expect(row(page, 1)).toBeVisible();
	const sort = page.getByLabel('Sort');
	await expect(sort).toHaveValue('relevance');
	await sort.selectOption({ label: 'Largest' });
	await expect.poll(() => sortOf(page)).toBe('-size');
	await expect.poll(() => sentSorts(mock).at(-1)).toBe('-size');
	await page.goBack();
	await expect.poll(() => sortOf(page)).toBeNull();
	await expect(sort).toHaveValue('relevance');
	// A pasted link's bare field is the descending option.
	await go('/search?q=lantern&sort=discovered');
	await expect(page.getByLabel('Sort')).toHaveValue('-discovered');
});

test('the view switches the rows and stays in the URL', async ({ page, go, mock }) => {
	server(mock, () => body(hits(3)));
	await go('/search?q=lantern');
	await expect(row(page, 1)).toHaveAttribute('data-density', 'comfortable');
	await page.getByTestId('view-select').selectOption('compact');
	await expect(page).toHaveURL(/density=compact/);
	await expect(row(page, 1)).toHaveAttribute('data-density', 'compact');
	await expect(page.getByTestId('view-select')).toHaveValue('compact');
	await page.getByTestId('view-select').selectOption('list');
	await expect(page).not.toHaveURL(/density=/);
	await expect(row(page, 1)).toHaveAttribute('data-density', 'comfortable');
});

test('Create alert saves the shown query and sort, and stays on the page', async ({
	page,
	go,
	mock
}) => {
	server(mock, () => body(hits(3)));
	mock.on('createSavedSearch', (request) => ({
		status: 201,
		body: {
			alert: true,
			alerts: 0,
			ast: { op: 'all' },
			created_at: 0,
			last_alert_at: null,
			paused: false,
			q: 'lantern',
			rss: false,
			sort: '-size',
			unread: 0,
			updated_at: 0,
			id: 9,
			name: (request.postDataJSON() as { name: string }).name
		}
	}));
	await go('/search?q=lantern&sort=-size');
	await page.getByRole('button', { name: 'Create alert' }).click();
	const dialog = page.getByRole('dialog', { name: 'Create alert' });
	await expect(dialog.getByLabel('Query')).toHaveValue('lantern');
	await dialog.getByLabel('Name').fill('Lanterns');
	await dialog.getByRole('button', { name: 'Create alert' }).click();
	await expect(page.getByText('Alert created')).toBeVisible();
	await expect(dialog).toHaveCount(0);
	expect(mock.calls('createSavedSearch')[0]!.postDataJSON()).toMatchObject({
		name: 'Lanterns',
		q: 'lantern',
		sort: '-size'
	});
	await expect(page).toHaveURL(/\/search\?q=lantern&sort=-size/);
});

test('Load more asks for the next page once, then its first row takes focus', async ({
	page,
	go,
	mock,
	kbd
}) => {
	await page.setViewportSize({ width: 1366, height: 900 });
	server(mock, () => body(hits(50), { next_cursor: 'p2', total: 60 }));
	// The next page waits for the test. Reaching the button brings the page's end into view, which
	// asks for it already; pressing the button meanwhile asks no second time.
	let answer = () => {};
	const held = new Promise<void>((resolve) => (answer = resolve));
	mock.on('searchPost', async (request) => {
		if ((request.postDataJSON() as { cursor?: string | null }).cursor !== 'p2')
			return body(hits(50), { next_cursor: 'p2', total: 60 });
		await held;
		return body(hits(10, 50));
	});
	await go('/search?q=lantern');
	await expect(row(page, 1)).toBeVisible();
	const more = page.getByRole('button', { name: 'Load more torrents' });
	await kbd.tabTo(more);
	await kbd.press('Enter');
	await expect(more).toBeFocused(); // it keeps focus while the page loads
	answer();
	// The page's first row, so none of its rows is passed over; the end line comes after them.
	await expect(rowOf(page, 51)).toBeFocused();
	await expect(rowOf(page, 51)).toBeInViewport({ ratio: 1 });
	await expect(more).toHaveCount(0);
	await expect(page.getByTestId('results-end')).toBeAttached();
	expect(resultsCalls(mock).filter((c) => c.cursor === 'p2')).toHaveLength(1);
});

for (const width of [1366, 768, 390, 360, 320]) {
	test(`a pasted link does not shift as the toolbar and its count arrive at ${width} px`, async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width, height: 900 });
		server(mock, () => body(hits(3), { total: 3 }));
		// A grown index: no "still growing" banner, which a slow state read can add above the rows
		// (an existing shift that has nothing to do with the toolbar).
		mock.on('searchIndexState', indexState(5_000_000));
		await page.addInitScript(() => {
			const w = window as unknown as { __cls: number };
			w.__cls = 0;
			(w as unknown as { __mine: number }).__mine = 0;
			new PerformanceObserver((list) => {
				for (const e of list.getEntries() as unknown as {
					value: number;
					hadRecentInput: boolean;
					sources?: { node?: Node | null }[];
				}[]) {
					if (e.hadRecentInput) continue;
					w.__cls += e.value;
					// Attribution: a shift whose moved node is the Filters host, the toolbar or anything in
					// the results region is this slice's, at any size.
					const own = (e.sources ?? []).some((x) => {
						const n = x.node?.nodeType === 3 ? x.node.parentElement : (x.node as Element | null);
						return !!n?.closest?.('#search-rail, #results');
					});
					if (own) (w as unknown as { __mine: number }).__mine += e.value;
				}
			}).observe({ type: 'layout-shift', buffered: true });
		});
		await go('/search?q=lantern');
		await expect(count(page)).toHaveText('3 results');
		await expect(row(page, 1)).toBeVisible();
		const { cls, mine } = await page.evaluate(() => ({
			cls: (window as unknown as { __cls: number }).__cls,
			mine: (window as unknown as { __mine: number }).__mine
		}));
		// A shift of the Filters host, the toolbar or the results region fails at any size. What is
		// left (CI's fonts leave a sub-pixel 1e-5 here and there, outside those elements) is bounded
		// far under the page's 0.02 budget.
		expect(mine).toBe(0);
		expect(cls).toBeLessThan(0.001);
	});
}

// CI answers the toolbar's chunk later than the results panel's: the Filters host must not move
// when it arrives (a slow chunk, which a fast local run hides).
for (const width of [768, 390, 320]) {
	test(`a pasted link does not shift when a slow toolbar chunk arrives at ${width} px`, async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width, height: 900 });
		server(mock, () => body(hits(3), { total: 3 }));
		// A grown index: no "still growing" banner, which a slow state read can add above the rows
		// (an existing shift that has nothing to do with the toolbar).
		mock.on('searchIndexState', indexState(5_000_000));
		await page.addInitScript(() => {
			const w = window as unknown as { __cls: number };
			w.__cls = 0;
			(w as unknown as { __mine: number }).__mine = 0;
			new PerformanceObserver((list) => {
				for (const e of list.getEntries() as unknown as {
					value: number;
					hadRecentInput: boolean;
					sources?: { node?: Node | null }[];
				}[]) {
					if (e.hadRecentInput) continue;
					w.__cls += e.value;
					// Attribution: a shift whose moved node is the Filters host, the toolbar or anything in
					// the results region is this slice's, at any size.
					const own = (e.sources ?? []).some((x) => {
						const n = x.node?.nodeType === 3 ? x.node.parentElement : (x.node as Element | null);
						return !!n?.closest?.('#search-rail, #results');
					});
					if (own) (w as unknown as { __mine: number }).__mine += e.value;
				}
			}).observe({ type: 'layout-shift', buffered: true });
		});
		// A slow CPU, as on CI: the first frames come apart.
		const cdp = await page.context().newCDPSession(page);
		await cdp.send('Emulation.setCPUThrottlingRate', { rate: 4 });
		await page.route('**/_app/immutable/**/*.js', async (route) => {
			try {
				const res = await route.fetch();
				const body = await res.body();
				if (body.includes('results-toolbar')) await new Promise((done) => setTimeout(done, 600));
				await route.fulfill({ response: res, body });
			} catch {
				// A fetch that failed under load goes to the network as it is; a closed page ignores this.
				await route.continue().catch(() => {});
			}
		});
		await go('/search?q=lantern');
		await expect(count(page)).toHaveText('3 results', { timeout: 30_000 });
		await expect(row(page, 1)).toBeVisible({ timeout: 30_000 });
		const { cls, mine } = await page.evaluate(() => ({
			cls: (window as unknown as { __cls: number }).__cls,
			mine: (window as unknown as { __mine: number }).__mine
		}));
		// A shift of the Filters host, the toolbar or the results region fails at any size. What is
		// left (CI's fonts leave a sub-pixel 1e-5 here and there, outside those elements) is bounded
		// far under the page's 0.02 budget.
		expect(mine).toBe(0);
		expect(cls).toBeLessThan(0.001);
	});
}

for (const mode of ['light', 'dark'] as const) {
	test.describe(`axe, Riverstone ${mode}`, () => {
		test.use({ themeId: `riverstone-${mode}`, colorMode: mode });
		for (const width of [1366, 390]) {
			test(`the toolbar, Load more and the end line at ${width} px`, async ({ page, go, mock }) => {
				await page.setViewportSize({ width, height: 900 });
				server(mock, (sent) =>
					JSON.stringify(sent.ast).includes('more')
						? body(hits(50), { next_cursor: 'p2', total: 60 })
						: body(hits(3))
				);
				await go('/search?q=lantern');
				await expect(page.getByTestId('results-end')).toBeVisible();
				await expectNoA11yViolations(page);
				await go('/search?q=more&density=compact');
				await expect(page.getByRole('button', { name: 'Load more torrents' })).toBeVisible();
				await expectNoA11yViolations(page);
			});
		}
	});
}

test('on a phone the controls fit one row above the first result, and More is a disclosure', async ({
	page,
	go,
	mock
}) => {
	server(mock, () => body(hits(3), { total: 1284 }));
	mock.on('searchIndexState', indexState(84_210, { growing: true, growth_per_hour: 2104.5 }));
	await page.setViewportSize({ width: 390, height: 800 });
	await go('/search?q=lantern');
	await expect(row(page, 1)).toBeVisible();
	const filters = await page.getByTestId('facet-open').boundingBox();
	const sort = await page.getByLabel('Sort').boundingBox();
	const first = await row(page, 1).boundingBox();
	// Filters and Sort share a line, and the first row starts well above the old 515 px.
	expect(Math.abs(filters!.y - sort!.y)).toBeLessThan(16);
	expect(first!.y).toBeLessThan(420);
	expect(filters!.x + filters!.width).toBeLessThanOrEqual(sort!.x);
	// With filters active the label grows ("Filters (1)"): the button still never overlaps the row.
	await go('/search?q=lantern+type:movie');
	await expect(row(page, 1)).toBeVisible();
	const wide = await page.getByTestId('facet-open').boundingBox();
	const sort2 = await page.getByLabel('Sort').boundingBox();
	expect(wide!.x + wide!.width).toBeLessThanOrEqual(sort2!.x);
	await expect(page.getByTestId('select-mode')).toBeHidden();
	// "Still growing" stays, as one line with its icon.
	const banner = page.locator('.rp-growing');
	expect((await banner.boundingBox())!.height).toBeLessThan(36);
	await expect(banner.locator('svg')).toBeVisible();
	const more = page
		.getByTestId('results-toolbar')
		.getByRole('button', { name: 'More', exact: true });
	await more.click();
	await expect(page.getByRole('button', { name: 'Create alert' })).toBeVisible();
	await page.keyboard.press('Escape');
	await expect(page.getByRole('button', { name: 'Create alert' })).toBeHidden();
	await expect(more).toBeFocused();
	await expectNoA11yViolations(page);
});

const compactCache = () =>
	localStorage.setItem('lodestar.appearance', JSON.stringify({ density: 'compact' }));

test('a Compact preference sets the bare link’s view, and typing keeps every key and runs one search', async ({
	page,
	mock
}) => {
	server(mock, () => body(hits(3), { total: 3 }));
	await page.addInitScript(compactCache);
	// `go` adds the project's density to the URL, which would name a view: load the bare link.
	await page.goto('/search');
	const editor = page.getByRole('combobox', { name: 'Search torrents' });
	await editor.click();
	await page.keyboard.type('lantern');
	await expect(editor).toHaveText('lantern');
	await expect(row(page, 1)).toHaveAttribute('data-density', 'compact');
	await expect(page.getByTestId('view-select')).toHaveValue('compact');
	await expect(page).not.toHaveURL(/density=/);
	await expect.poll(() => resultsCalls(mock).length).toBe(1);
	// One view pick is written, and a List stays a List though the preference is Compact.
	await page.getByTestId('view-select').selectOption('list');
	await expect(page).toHaveURL(/density=comfortable/);
	await expect(row(page, 1)).toHaveAttribute('data-density', 'comfortable');
	expect(resultsCalls(mock)).toHaveLength(1);
});

test('typing slowly into a bare link keeps every key under a Compact preference', async ({
	page,
	mock
}) => {
	server(mock, () => body(hits(3), { total: 3 }));
	await page.addInitScript(compactCache);
	await page.goto('/search');
	const editor = page.getByRole('combobox', { name: 'Search torrents' });
	await editor.click();
	await page.keyboard.type('lantern', { delay: 120 });
	await expect(editor).toHaveText('lantern');
	await expect(row(page, 1)).toHaveAttribute('data-density', 'compact');
	await expect(page).not.toHaveURL(/density=/);
	// Each key may have asked once; the settled query ran, and the last answer is the one shown.
	await expect.poll(() => resultsCalls(mock).at(-1)?.ast !== undefined).toBe(true);
});

for (const width of [390, 1440]) {
	test(`a preference the shell applies after the rows are up moves nothing at ${width} px`, async ({
		page,
		mock
	}) => {
		server(mock, () => body(hits(3), { total: 3 }));
		mock.on('searchIndexState', indexState(5_000_000)); // no banner, which a slow read can add
		await page.setViewportSize({ width, height: 900 });
		await page.addInitScript(() => {
			const w = window as unknown as { __cls: number };
			w.__cls = 0;
			(w as unknown as { __mine: number }).__mine = 0;
			new PerformanceObserver((list) => {
				for (const e of list.getEntries() as unknown as {
					value: number;
					hadRecentInput: boolean;
					sources?: { node?: Node | null }[];
				}[]) {
					if (e.hadRecentInput) continue;
					w.__cls += e.value;
					// Attribution: a shift whose moved node is the Filters host, the toolbar or anything in
					// the results region is this slice's, at any size.
					const own = (e.sources ?? []).some((x) => {
						const n = x.node?.nodeType === 3 ? x.node.parentElement : (x.node as Element | null);
						return !!n?.closest?.('#search-rail, #results');
					});
					if (own) (w as unknown as { __mine: number }).__mine += e.value;
				}
			}).observe({ type: 'layout-shift', buffered: true });
		});
		await page.goto('/search?q=lantern');
		await expect(row(page, 1)).toBeVisible();
		await expect(count(page)).toHaveText('3 results');
		const shift = () => page.evaluate(() => (window as unknown as { __cls: number }).__cls);
		const before = await shift();
		// The shell applies the saved preference with the first interaction, after the page starts.
		await page.evaluate(() => (document.documentElement.dataset.density = 'compact'));
		await expect(page.getByTestId('view-select')).toHaveValue('list');
		await expect(row(page, 1)).toHaveAttribute('data-density', 'comfortable');
		// Two frames, so a shift the change would cause has been reported.
		await page.evaluate(
			() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))
		);
		expect(await shift()).toBe(before);
	});
}

test('a preference the shell applies late does not switch the rows when the drawer closes', async ({
	page,
	mock
}) => {
	server(mock, () => body(hits(3), { total: 3 }));
	await page.goto('/search?q=lantern');
	await expect(row(page, 2)).toBeVisible();
	await page.evaluate(() => (document.documentElement.dataset.density = 'compact'));
	await row(page, 2).click();
	await expect(page).toHaveURL(/\/t\//);
	await expect(page.getByTestId('drawer')).toBeVisible();
	await page.keyboard.press('Escape');
	await expect(page).toHaveURL(/\/search\?q=lantern/);
	await expect(rowOf(page, 2)).toBeFocused();
	await expect(row(page, 2)).toHaveAttribute('data-density', 'comfortable');
	await expect(page.getByTestId('view-select')).toHaveValue('list');
});

test.describe('the Filters button at 390 px never covers other content', () => {
	test.use({ viewport: { width: 390, height: 800 } });
	const overlaps = (a: { x: number; y: number; width: number; height: number }, b: typeof a) =>
		a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height;

	test('the home screen has no Filters button to cover its title', async ({ page, mock }) => {
		server(mock, () => body([], { total: 0 }));
		await page.goto('/search?q=%20%20');
		await expect(page.getByTestId('results-empty-title')).toBeVisible();
		// X-shell-home: the home has no facets, so the button is hidden with the rail.
		await expect(page.getByTestId('facet-open')).toBeHidden();
	});

	test('with no results for a real query, the Filters button does not cover the empty state', async ({
		page,
		mock
	}) => {
		server(mock, () => body([], { total: 0 }));
		await page.goto('/search?q=nothingmatchesthis');
		const none = page.getByText('No torrents match').first();
		await expect(none).toBeVisible();
		// For a real query the facets are there, so the button shows (the home has none).
		const filters = page.getByTestId('facet-open');
		await expect(filters).toBeVisible();
		expect(overlaps((await filters.boundingBox())!, (await none.boundingBox())!)).toBe(false);
	});

	test('on a results page the Filters button does not cover the count', async ({ page, mock }) => {
		server(mock, () => body(hits(3), { total: 3 }));
		await page.goto('/search?q=lantern');
		await expect(row(page, 1)).toBeVisible();
		const count = page.getByTestId('results-count');
		const filters = page.getByTestId('facet-open');
		await expect(count).toBeVisible();
		await expect(filters).toBeVisible();
		expect(overlaps((await filters.boundingBox())!, (await count.boundingBox())!)).toBe(false);
	});

	test('the “Details couldn’t load” alert above the toolbar', async ({ page, mock }) => {
		server(mock, () => body(hits(3), { total: 3 }));
		await page.goto('/search?q=lantern');
		await expect(row(page, 1)).toBeVisible();
		// What the page puts first in the results region when the drawer's chunk fails to load.
		await page.evaluate(() => {
			const alert = document.createElement('div');
			alert.setAttribute('role', 'alert');
			alert.textContent = 'Details couldn’t load.';
			alert.style.cssText = 'padding:24px;border:1px solid';
			document.getElementById('results')!.prepend(alert);
		});
		const alert = page.getByRole('alert').filter({ hasText: /Details couldn.t load/ });
		await expect(alert).toBeVisible();
		const filters = page.getByTestId('facet-open');
		expect(overlaps((await filters.boundingBox())!, (await alert.boundingBox())!)).toBe(false);
	});
});

test.describe('"N hidden · Show" under a coarse pointer', () => {
	test.use({ hasTouch: true, isMobile: true, viewport: { width: 390, height: 800 } });

	test('Show is a 44 px target and its arrival leaves the count line as it was', async ({
		page,
		go,
		mock
	}) => {
		server(mock, () => body(hits(3), { total: 3 }));
		let release!: () => void;
		const held = new Promise<void>((r) => (release = r));
		mock.on('searchHiddenCount', async () => (await held, { hidden_total: 2 }));
		await go('/search?q=lantern');
		await expect(row(page, 1)).toBeVisible();
		await expect(count(page)).toHaveText('3 results');
		const before = await count(page).boundingBox();
		const first = await row(page, 1).boundingBox();
		release();
		const show = page.getByTestId('results-hidden-show');
		await expect(show).toBeVisible();
		const after = await count(page).boundingBox();
		expect(after?.height).toBe(before?.height);
		expect((await row(page, 1).boundingBox())?.y).toBe(first?.y);
		const target = await show.evaluate((el) => {
			const r = el.getBoundingClientRect();
			const s = getComputedStyle(el);
			const pad = (a: string, b: string) => parseFloat(s[a as never]) + parseFloat(s[b as never]);
			return { w: r.width, h: r.height, py: pad('paddingTop', 'paddingBottom') };
		});
		// Padding taken back by a negative margin: the box is at least 44 px, the line unchanged.
		expect(target.w).toBeGreaterThanOrEqual(44);
		expect(target.h).toBeGreaterThanOrEqual(44);
		expect(target.py).toBeGreaterThan(0);
	});
});

// X-hidden-count (runner): the note arrives after the rows and moves nothing. Where even "N filtered
// · Show" would wrap the count line or the controls it shows no note ("Show hidden" stays in
// Filters). From 128rem (2,048 px) the toolbar is as wide as the rows and its controls end at that
// box's edge (L3, toolbar.css), so they hold their x as well.
for (const [width, shows] of [
	[360, false],
	[390, true],
	[768, false],
	[900, true],
	[1024, true],
	[1366, true],
	[2048, true],
	[2560, true]
] as const) {
	test(`at ${width} px the hidden count ${shows ? 'shows' : 'stays out'} and nothing moves`, async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width, height: 900 });
		server(mock, () => body(hits(3), { total: 2196 }));
		let release!: () => void;
		const held = new Promise<void>((r) => (release = r));
		mock.on('searchHiddenCount', async () => (await held, { hidden_total: 12 }));
		await go('/search?q=lantern');
		await expect(row(page, 1)).toBeVisible();
		const toolbar = page.getByTestId('results-toolbar');
		const before = await toolbar.boundingBox();
		const first = (await row(page, 1).boundingBox())?.y;
		const sort = await page.getByLabel('Sort').boundingBox();
		release();
		const show = page.getByTestId('results-hidden-show');
		await expect(show).toHaveCount(1);
		if (shows) await expect(show).toBeVisible();
		else await expect(show).toBeHidden();
		expect((await toolbar.boundingBox())?.height).toBe(before?.height);
		expect((await row(page, 1).boundingBox())?.y).toBe(first);
		const after = await page.getByLabel('Sort').boundingBox();
		expect(after?.y).toBe(sort?.y);
		expect(after?.x).toBe(sort?.x);
	});
}

// The worst cases for the count's length from 128rem: exact totals stop at 200,000, so the longest
// exact line is 199,999 and the longest approximate one is "≈ 123.5M" in en and "≈ 1234.6万" in zh,
// each with a 7-digit hidden count and the full words.
const WORST = [
	{
		lang: 'en',
		total: { total: 123_456_789, total_approx: true },
		text: '≈ 123.5M results · 9,999,999 hidden by filters · Show',
		label: 'Sort'
	},
	{
		lang: 'en',
		total: { total: 199_999 },
		text: '199,999 results · 9,999,999 hidden by filters · Show',
		label: 'Sort'
	},
	{
		lang: 'zh-CN',
		total: { total: 12_345_678, total_approx: true },
		text: '≈ 1234.6万 个结果 · 9,999,999 个已被过滤器隐藏 · 显示',
		label: '排序'
	},
	{
		lang: 'zh-CN',
		total: { total: 199_999 },
		text: '199,999 个结果 · 9,999,999 个已被过滤器隐藏 · 显示',
		label: '排序'
	}
] as const;
for (const { lang, total, text, label } of WORST) {
	for (const width of [2048, 2560]) {
		test.describe(`the longest count in ${lang} (${text.slice(0, 8)}) at ${width} px`, () => {
			test.use({ locale: lang });
			test('is one row, ends at the box, and moves nothing', async ({ page, go, mock }) => {
				await page.setViewportSize({ width, height: 900 });
				server(mock, () => body(hits(3), total));
				let release!: () => void;
				const held = new Promise<void>((r) => (release = r));
				mock.on('searchHiddenCount', async () => (await held, { hidden_total: 9_999_999 }));
				await go('/search?q=lantern');
				await expect(row(page, 1)).toBeVisible();
				const toolbar = page.getByTestId('results-toolbar');
				const before = await toolbar.boundingBox();
				const first = (await row(page, 1).boundingBox())?.y;
				const sort = await page.getByLabel(label).boundingBox();
				release();
				await expect(page.getByTestId('results-hidden-show')).toBeVisible();
				await expect(count(page)).toHaveText(text, { useInnerText: true });
				// One row: as tall as a dense control. The box is capped (L3, 1,152 px).
				expect(before?.height).toBe(sort?.height);
				expect(before!.width).toBe(1152);
				// The longest line and the controls leave at least 48 px of room in the box.
				const room = await toolbar.evaluate((el) => {
					const r = document.createRange();
					r.selectNodeContents(el.querySelector('[data-testid="results-count"]')!);
					const controls = el.querySelector('.tb-controls')!.getBoundingClientRect();
					return (
						el.getBoundingClientRect().width - r.getBoundingClientRect().width - controls.width
					);
				});
				expect(room).toBeGreaterThanOrEqual(48 + 16);
				expect(await page.getByLabel(label).boundingBox()).toEqual(sort);
				// The controls end at the box's right edge.
				const edge = await toolbar.evaluate(
					(el) =>
						el.querySelector('.tb-controls')!.getBoundingClientRect().right -
						el.getBoundingClientRect().right
				);
				expect(edge).toBe(0);
				expect((await toolbar.boundingBox())?.height).toBe(before?.height);
				expect((await row(page, 1).boundingBox())?.y).toBe(first);
			});
		});
	}
}

// The toolbar settles (the drawer making room): its box is the same two frames running.
async function settled(page: Page) {
	const toolbar = page.getByTestId('results-toolbar');
	let last = '';
	await expect(async () => {
		await page.evaluate(
			() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))
		);
		const b = JSON.stringify(await toolbar.boundingBox());
		const same = b === last;
		last = b;
		expect(same).toBe(true);
	}).toPass({ timeout: 10_000 });
}

// A grouped count ("N groups · N torrents") is a long line, so its hidden note shows only from 72rem
// of toolbar (1,152 px) and not at all below it. The toolbar is one row at every width, with the
// drawer open or closed (X-hidden-count-drawer-wrap: the drawer's 528-840 px boxes wrapped it), and
// nothing moves when the note arrives, in either language.
const GROUPED = [
	{
		lang: 'en',
		label: 'Sort',
		extra: {
			total: 123_456_789,
			total_approx: true,
			collapsed: true,
			groups: 123_456_789,
			groups_approx: true
		},
		text: '≈ 123.5M groups · ≈ 123.5M torrents · 9,999,999 hidden by filters · Show'
	},
	{
		lang: 'en',
		label: 'Sort',
		extra: { total: 199_999, collapsed: true, groups: 150_000 },
		text: '150,000 groups · 199,999 torrents · 9,999,999 hidden by filters · Show'
	},
	{
		lang: 'zh-CN',
		label: '排序',
		extra: {
			total: 12_345_678,
			total_approx: true,
			collapsed: true,
			groups: 12_345_678,
			groups_approx: true
		},
		text: '≈ 1234.6万 个组 · ≈ 1234.6万 个种子 · 9,999,999 个已被过滤器隐藏 · 显示'
	},
	{
		lang: 'zh-CN',
		label: '排序',
		extra: { total: 199_999, collapsed: true, groups: 150_000 },
		text: '150,000 个组 · 199,999 个种子 · 9,999,999 个已被过滤器隐藏 · 显示'
	}
] as const;
const FULL_FROM = 72 * 16; // 72rem of toolbar, in px
// Where the note shows with the drawer closed: the box is 688, 745, 1,030, 1,264, then the 1,152 cap.
const SHOWS_AT: Record<number, boolean> = {
	900: false,
	1024: false,
	1064: false,
	1144: false,
	1366: false,
	1600: true,
	2048: true,
	2560: true
};
for (const { lang, label, extra, text } of GROUPED) {
	for (const [width, drawer] of [
		[900, false],
		[1024, false],
		// Just above the toolbar's 49rem and 54rem steps (boxes of about 785 and 865 px; 900 px is its
		// 43rem step, a 688 px box).
		[1064, false],
		[1144, false],
		[1366, false],
		[1600, false],
		[2048, false],
		[2560, false],
		[2560, true],
		// With the drawer open the box is about 528 to 840 px (X-hidden-count-drawer-wrap).
		[1368, true],
		[1440, true],
		[1536, true],
		[1600, true],
		[1680, true],
		[1760, true]
	] as const) {
		test.describe(`a grouped count in ${lang} (${text.slice(0, 7)}) at ${width} px${drawer ? ' with the drawer open' : ''}`, () => {
			test.use({ locale: lang });
			test('shows its note only where the line fits, and moves nothing', async ({
				page,
				go,
				mock
			}) => {
				await page.setViewportSize({ width, height: 900 });
				server(mock, () => body(hits(3), extra as never));
				let release!: () => void;
				const held = new Promise<void>((r) => (release = r));
				mock.on('searchHiddenCount', async () => (await held, { hidden_total: 9_999_999 }));
				await go('/search?q=lantern');
				await expect(row(page, 1)).toBeVisible();
				if (drawer) {
					await row(page, 2).click();
					await expect(page.getByTestId('drawer')).toBeVisible();
				}
				const toolbar = page.getByTestId('results-toolbar');
				await settled(page);
				const before = await toolbar.boundingBox();
				const first = (await row(page, 1).boundingBox())?.y;
				const sort = await page.getByLabel(label).boundingBox();
				// One row: as tall as a dense control, or as the Filters button and its gap below 64rem
				// (`--tb-rail-h`, DR-a-02). The widths say what didn't fit if it wraps.
				const rail = await page.evaluate(
					() =>
						parseFloat(
							getComputedStyle(document.querySelector('#results')!).getPropertyValue('--tb-rail-h')
						) || 0
				);
				const widths = await toolbar.evaluate((el) => {
					const r = document.createRange();
					r.selectNodeContents(el.querySelector('[data-testid="results-count"]')!);
					const w = (e: Element) => Math.round(e.getBoundingClientRect().width * 10) / 10;
					return `box ${w(el)}, count ${Math.round(r.getBoundingClientRect().width * 10) / 10}, controls ${w(el.querySelector('.tb-controls')!)}`;
				});
				expect(before?.height, widths).toBe(Math.max(sort?.height ?? 0, width < 1024 ? rail : 0));
				// One line, not two: the count's middle is Sort's (the toolbar's height alone can't say,
				// since below 64rem it is the Filters button's row).
				const line = await page.getByTestId('results-count').boundingBox();
				expect(
					Math.abs(line!.y + line!.height / 2 - (sort!.y + sort!.height / 2)),
					widths
				).toBeLessThan(10);
				release();
				const show = page.getByTestId('results-hidden-show');
				await expect(show).toHaveCount(1);
				const shows = drawer ? before!.width >= FULL_FROM : SHOWS_AT[width];
				// The rule is the box's: the measured width and the expectation agree.
				expect(before!.width >= FULL_FROM).toBe(shows);
				if (shows) {
					await expect(show).toBeVisible();
					await expect(page.getByTestId('results-count')).toHaveText(text, { useInnerText: true });
				} else {
					await expect(show).toBeHidden();
				}
				expect(await page.getByLabel(label).boundingBox()).toEqual(sort);
				expect((await toolbar.boundingBox())?.height).toBe(before?.height);
				if (!drawer) expect((await row(page, 1).boundingBox())?.y).toBe(first);
			});
		});
	}
}

// The toolbar's steps follow its width alone, whatever the count (X-hidden-count-drawer-wrap,
// runner): Select and Save are among the controls from 43rem of toolbar, Group versions from 54rem.
for (const [width, drawer] of [
	[1024, false],
	[1368, true],
	[1760, true]
] as const) {
	test(`a plain count has the same controls as a grouped one at ${width} px${drawer ? ' with the drawer open' : ''}`, async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width, height: 900 });
		server(mock, () => body(hits(3), { total: 3 }));
		await go('/search?q=lantern&group=0');
		await expect(row(page, 1)).toBeVisible();
		if (drawer) {
			await row(page, 2).click();
			await expect(page.getByTestId('drawer')).toBeVisible();
		}
		await settled(page);
		const toolbar = page.getByTestId('results-toolbar');
		const tb = (await toolbar.boundingBox())!;
		const select = page.getByTestId('select-mode');
		if (tb.width >= 43 * 16) await expect(select).toBeVisible();
		else await expect(select).toBeHidden();
		const inline = toolbar.locator('.tb-controls > .tb-group');
		if (tb.width >= 54 * 16) await expect(inline).toBeVisible();
		else await expect(inline).toBeHidden();
		expect(tb.height).toBe((await page.getByLabel('Sort').boundingBox())?.height);
	});
}

const GROUPS = { total: 199_999, collapsed: true, groups: 150_000 } as never;

// Sets the window so the toolbar's box is `box` px with the drawer closed (the box follows the
// window one to one there), and returns it.
async function boxAt(page: Page, box: number) {
	const toolbar = page.getByTestId('results-toolbar');
	let width = 1128;
	await page.setViewportSize({ width, height: 900 });
	await settled(page);
	width += box - Math.round((await toolbar.boundingBox())!.width);
	await page.setViewportSize({ width, height: 900 });
	await settled(page);
	return (await toolbar.boundingBox())!.width;
}

// Between 52rem and 54rem of toolbar Group versions waits in More for every count, so switching it
// by keyboard keeps the switch: it was inline beside a plain count and in More beside a grouped one,
// and focus fell to the page when the count changed kind under it.
test('at 52 to 54rem of toolbar, Group versions switched by keyboard keeps focus', async ({
	page,
	go,
	mock
}) => {
	server(mock, (sent) =>
		body(hits(3), (sent as { collapse?: unknown }).collapse ? GROUPS : ({ total: 3 } as never))
	);
	await page.setViewportSize({ width: 1128, height: 900 });
	await go('/search?q=lantern&group=1');
	await expect(row(page, 1)).toBeVisible();
	const tb = await boxAt(page, 848);
	expect(tb).toBeGreaterThanOrEqual(52 * 16);
	expect(tb).toBeLessThan(54 * 16);
	const toolbar = page.getByTestId('results-toolbar');
	await expect(toolbar.locator('.tb-controls > .tb-group')).toBeHidden();
	const more = toolbar.getByRole('button', { name: 'More' });
	await more.focus();
	await page.keyboard.press('Enter');
	const pop = toolbar.locator('.tb-pop');
	await expect(pop).toBeVisible();
	const toggle = pop.getByRole('switch', { name: 'Group versions' });
	await page.keyboard.press('Tab');
	await expect(toggle).toBeFocused();
	for (const on of [false, true]) {
		await page.keyboard.press('Space');
		await expect(page).toHaveURL(new RegExp(`[?&]group=${on ? 1 : 0}(&|$)`));
		await expect(toggle).toBeChecked({ checked: on });
		await expect(more).toBeVisible();
		await expect(toggle).toBeFocused();
	}
});

// A mouse press on the switch among the controls (from 54rem of toolbar) follows the URL too: a
// cancelled click used to put the old state back after the new one had landed.
test('Group versions pressed with the mouse shows the state the URL has', async ({
	page,
	go,
	mock
}) => {
	server(mock, (sent) =>
		body(hits(3), (sent as { collapse?: unknown }).collapse ? GROUPS : ({ total: 3 } as never))
	);
	await page.setViewportSize({ width: 1366, height: 900 });
	await go('/search?q=lantern&group=1');
	await expect(row(page, 1)).toBeVisible();
	const toggle = page
		.getByTestId('results-toolbar')
		.locator('.tb-controls > .tb-group')
		.getByRole('switch', { name: 'Group versions' });
	for (const on of [false, true]) {
		await toggle.click();
		await expect(page).toHaveURL(new RegExp(`[?&]group=${on ? 1 : 0}(&|$)`));
		await expect(toggle).toBeChecked({ checked: on });
	}
});

// A first answer that is grouped moves no control: the count is empty while it is out, and the
// steps don't depend on it.
for (const box of [700, 760, 800, 848]) {
	test(`a grouped first answer moves no control at a ${box} px toolbar`, async ({
		page,
		go,
		mock
	}) => {
		let release!: () => void;
		const held = new Promise<void>((r) => (release = r));
		server(mock, (sent) =>
			JSON.stringify(sent.ast).includes('harbor')
				? (held.then(() => body(hits(3), GROUPS)) as never)
				: body(hits(3))
		);
		await page.setViewportSize({ width: 1128, height: 900 });
		await go('/search?q=lantern&group=1');
		await expect(row(page, 1)).toBeVisible();
		await boxAt(page, box);
		// A new search (not a refinement), so the count empties while its answer is out.
		await go('/search?q=harbor&group=1');
		await expect(count(page)).toHaveText('');
		await settled(page);
		const toolbar = page.getByTestId('results-toolbar');
		const controls = toolbar.locator('.tb-controls');
		const before = await controls.boundingBox();
		const sort = await page.getByLabel('Sort').boundingBox();
		release();
		await expect(count(page)).toHaveText(/^150,000 groups · 199,999 torrents/);
		await settled(page);
		expect(await controls.boundingBox()).toEqual(before);
		expect(await page.getByLabel('Sort').boundingBox()).toEqual(sort);
		expect((await toolbar.boundingBox())?.height).toBe(sort?.height);
	});
}

// Below 43rem of toolbar (a 1,368 px window with the drawer open), Select and Save are in More,
// where they work as on a phone.
test('below 43rem of toolbar, Select and Save are in More', async ({ page, go, mock }) => {
	await page.setViewportSize({ width: 1368, height: 900 });
	server(mock, () => body(hits(3), GROUPS));
	await go('/search?q=lantern&group=1');
	await expect(row(page, 1)).toBeVisible();
	await row(page, 2).click();
	await expect(page.getByTestId('drawer')).toBeVisible();
	await settled(page);
	const toolbar = page.getByTestId('results-toolbar');
	expect((await toolbar.boundingBox())!.width).toBeLessThan(43 * 16);
	await expect(page.getByTestId('select-mode')).toBeHidden();
	for (const name of ['Sort', 'View'])
		await expect(page.getByRole('combobox', { name, exact: true })).toBeVisible();
	await toolbar.getByRole('button', { name: 'More' }).click();
	const pop = toolbar.locator('.tb-pop');
	await expect(pop).toBeVisible();
	await expect(pop.getByRole('button', { name: 'Create alert' })).toBeVisible();
	const select = pop.getByRole('button', { name: 'Select', exact: true });
	await expect(select).toHaveAttribute('aria-pressed', 'false');
	await select.click();
	await expect(pop).toBeHidden();
	await expect(page.getByTestId('select-mode')).toHaveAttribute('aria-pressed', 'true');
	await expectNoA11yViolations(page);
});

test('below 49rem of toolbar Sort and View keep their names, without visible labels', async ({
	page,
	go,
	mock
}) => {
	await page.setViewportSize({ width: 1024, height: 900 });
	server(mock, () => body(hits(3)));
	await go('/search?q=lantern');
	await expect(row(page, 1)).toBeVisible();
	for (const name of ['Sort', 'View']) {
		await expect(page.getByRole('combobox', { name, exact: true })).toBeVisible();
		const label = page.locator('.tb-lbl > span', { hasText: name }).first();
		expect((await label.boundingBox())?.width).toBeLessThanOrEqual(1);
	}
});
