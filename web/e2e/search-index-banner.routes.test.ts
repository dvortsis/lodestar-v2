// The "still growing" banner never moves painted rows (X-index-banner-late; §10.4 States): with
// /search/state answered only after the rows are on screen, at 390 and 1440 px on a normal and a 4x
// slower CPU. Name ends in `routes.test.ts` so the `core` project runs it.
import type { Page, Request } from '@playwright/test';
import { body, expect, hits, indexState, row, server } from './search-results.fixtures';
import { test } from './support/test';

type W = { __cls: number; __mine: number };
/**
 * Layout shifts: `__cls` counts every shift since the last `resetShift`, `__mine` those whose moved
 * node is in the results region (`#results`) since the page opened. A boot-time nudge of the nav
 * links (sub-1e-4, 4x CPU at 1440 px, before any row) is outside both the region and the window.
 */
const observeShift = (page: Page) =>
	page.addInitScript(() => {
		const w = window as unknown as W;
		w.__cls = 0;
		w.__mine = 0;
		new PerformanceObserver((list) => {
			for (const e of list.getEntries() as unknown as {
				value: number;
				hadRecentInput: boolean;
				sources?: { node?: Node | null }[];
			}[]) {
				if (e.hadRecentInput) continue;
				w.__cls += e.value;
				const own = (e.sources ?? []).some((x) => {
					const n = x.node?.nodeType === 3 ? x.node.parentElement : (x.node as Element | null);
					return !!n?.closest?.('#results');
				});
				if (own) w.__mine += e.value;
			}
		}).observe({ type: 'layout-shift', buffered: true });
	});
const resetShift = (page: Page) => page.evaluate(() => void ((window as unknown as W).__cls = 0));
const shift = (page: Page) =>
	page.evaluate(() => ({
		cls: (window as unknown as W).__cls,
		mine: (window as unknown as W).__mine
	}));
/** Two frames: a layout that just changed has landed, and any shift it caused is reported. */
const frames = (page: Page) =>
	page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));
/** What the browser kept from the last /search/state (`index-memory.ts`). */
const kept = (page: Page) => page.evaluate(() => localStorage.getItem('lodestar.indexState'));

/** /search/state answers only when `release` runs: after the rows, past the panel's wait for it. */
function lateState(
	mock: Parameters<typeof server>[0],
	searchable: number,
	answer: unknown = indexState(searchable, { growing: true, growth_per_hour: 2104.5 })
) {
	let release!: () => void;
	const late = new Promise<void>((r) => (release = r));
	mock.on('searchIndexState', (async () => {
		await late;
		return answer;
	}) as never);
	return () => release();
}

/** An earlier visit's answer, as `index-memory.ts` keeps it. */
const seed = (page: Page, searchable: number, rate: number | null) =>
	page.addInitScript(
		([searchable_torrents, growth_per_hour]) =>
			localStorage.setItem(
				'lodestar.indexState',
				JSON.stringify({ v: 1, growing: true, searchable_torrents, growth_per_hour })
			),
		[searchable, rate] as const
	);

/** Runs a query from the bar (a query in place, as a user types one). */
async function query(page: Page, text: string) {
	await page.getByRole('combobox', { name: 'Search torrents' }).click();
	await page.keyboard.press('ControlOrMeta+a');
	await page.keyboard.type(text);
	await page.keyboard.press('Enter');
}

/** Rows (3) for any query but one with "nothing" in it, which matches none. */
const rowsUnlessNothing = (mock: Parameters<typeof server>[0]) =>
	server(mock, (sent) =>
		JSON.stringify(sent.ast).includes('nothing') ? body([]) : body(hits(3), { total: 3 })
	);

/** The app's own files still on their way, by page. */
const loading = new WeakMap<Page, Set<Request>>();
/** Every part the page has asked for is in: one that comes later could move something, or miss the
 *  rows it belongs to. */
async function partsIn(page: Page) {
	await expect
		.poll(async () => (await frames(page), loading.get(page)!.size), { timeout: 30_000 })
		.toBe(0);
	await frames(page);
}

async function setUp(page: Page, width: number, cpu: number) {
	const open = new Set<Request>();
	loading.set(page, open);
	page.on('request', (r) => r.url().includes('/_app/immutable/') && open.add(r));
	page.on('requestfinished', (r) => open.delete(r));
	page.on('requestfailed', (r) => open.delete(r));
	await page.setViewportSize({ width, height: 900 });
	if (cpu > 1) {
		const cdp = await page.context().newCDPSession(page);
		await cdp.send('Emulation.setCPUThrottlingRate', { rate: cpu });
	}
	await observeShift(page);
}

for (const cpu of [1, 4]) {
	for (const width of [390, 1440]) {
		test(`a late "still growing" never moves the rows at ${width} px, CPU ${cpu}x`, async ({
			page,
			go,
			mock
		}) => {
			await setUp(page, width, cpu);
			// An earlier visit saw a growing index of 80,000.
			await seed(page, 80_000, 2104.5);
			rowsUnlessNothing(mock);
			const release = lateState(mock, 84_210);
			await go('/search?q=lantern');
			await expect(row(page, 1)).toBeVisible({ timeout: 30_000 });
			// The remembered banner is there with the first rows.
			const line = page.getByTestId('results-cold-start');
			await expect(line).toContainText('80,000');
			const before = (await row(page, 1).boundingBox())!.y;
			const tall = (await page.locator('.rp-growing').boundingBox())!.height;
			await partsIn(page);
			await resetShift(page);
			release();
			// The answer has landed (the browser keeps it); over painted rows the line keeps its text.
			await expect
				.poll(async () => JSON.parse((await kept(page)) ?? '{}').searchable_torrents, {
					timeout: 30_000
				})
				.toBe(84_210);
			await frames(page);
			await expect(line).toContainText('80,000');
			expect((await page.locator('.rp-growing').boundingBox())!.height).toBe(tall);
			expect((await row(page, 1).boundingBox())!.y).toBe(before);
			const { cls, mine } = await shift(page);
			expect(mine).toBe(0);
			expect(cls).toBeLessThan(1e-9);
			// No rows: the live figures show.
			await query(page, 'nothing');
			await expect(page.getByTestId('results-none')).toBeVisible({ timeout: 30_000 });
			await expect(line).toContainText('84,210');
		});

		test(`a first visit holds a late "still growing" until no rows show at ${width} px, CPU ${cpu}x`, async ({
			page,
			go,
			mock
		}) => {
			await setUp(page, width, cpu);
			let open!: () => void;
			const gate = new Promise<void>((r) => (open = r));
			server(mock, (async (sent: { ast: unknown }) => {
				const text = JSON.stringify(sent.ast);
				if (text.includes('nothing')) return body([]);
				if (text.includes('slow')) await gate;
				return body(hits(3), { total: 3 });
			}) as never);
			const release = lateState(mock, 84_210);
			await go('/search?q=lantern');
			await expect(row(page, 1)).toBeVisible({ timeout: 30_000 });
			const before = (await row(page, 1).boundingBox())!.y;
			await partsIn(page);
			await resetShift(page);
			release();
			// The answer has landed (the browser keeps it), but the rows are on screen: no banner yet.
			await expect.poll(() => kept(page), { timeout: 30_000 }).not.toBeNull();
			await frames(page);
			await expect(page.getByTestId('results-cold-start')).toHaveCount(0);
			expect((await row(page, 1).boundingBox())!.y).toBe(before);
			const { cls, mine } = await shift(page);
			expect(mine).toBe(0);
			expect(cls).toBeLessThan(1e-9);
			// A query with no matches: no rows, so the banner shows now.
			await query(page, 'nothing');
			await expect(page.getByTestId('results-none')).toBeVisible({ timeout: 30_000 });
			await expect(page.getByTestId('results-cold-start')).toContainText('84,210');
			// And the next query's first load keeps it above its skeletons, where its rows will land.
			await query(page, 'slow');
			await expect(page.getByTestId('results-loading')).toBeVisible({ timeout: 30_000 });
			await expect(page.getByTestId('results-cold-start')).toBeVisible();
			open();
			await expect(row(page, 1)).toBeVisible({ timeout: 30_000 });
			await expect(page.getByTestId('results-cold-start')).toBeVisible();
		});
	}
}

for (const [name, answer] of [
	['says "not growing"', indexState(5_000_000)],
	['fails', { status: 500, body: { error: { code: 'internal', message: 'down' } } }]
] as const) {
	test(`a remembered banner stays over the rows when a late answer ${name}, then goes`, async ({
		page,
		go,
		mock
	}) => {
		await setUp(page, 390, 1);
		await seed(page, 80_000, 2104.5);
		rowsUnlessNothing(mock);
		const release = lateState(mock, 0, answer);
		await go('/search?q=lantern');
		await expect(row(page, 1)).toBeVisible({ timeout: 30_000 });
		await expect(page.getByTestId('results-cold-start')).toContainText('80,000');
		const before = (await row(page, 1).boundingBox())!.y;
		await partsIn(page);
		await resetShift(page);
		const answered = page.waitForResponse((r) => r.url().includes('/search/state'));
		release();
		await answered;
		await frames(page);
		await expect(page.getByTestId('results-cold-start')).toContainText('80,000');
		expect((await row(page, 1).boundingBox())!.y).toBe(before);
		const { cls, mine } = await shift(page);
		expect(mine).toBe(0);
		expect(cls).toBeLessThan(1e-9);
		// No rows: the banner goes.
		await query(page, 'nothing');
		await expect(page.getByTestId('results-none')).toBeVisible({ timeout: 30_000 });
		await expect(page.getByTestId('results-cold-start')).toHaveCount(0);
	});
}

test('a longer live line waits over the rows at 360 px', async ({ page, go, mock }) => {
	await setUp(page, 360, 1);
	// Remembered without a rate; the live answer has one (and a digit more): a longer line.
	await seed(page, 9_800, null);
	rowsUnlessNothing(mock);
	const release = lateState(mock, 84_210);
	await go('/search?q=lantern');
	await expect(row(page, 1)).toBeVisible({ timeout: 30_000 });
	const line = page.getByTestId('results-cold-start');
	await expect(line).toContainText('9,800');
	const before = (await row(page, 1).boundingBox())!.y;
	const tall = (await page.locator('.rp-growing').boundingBox())!.height;
	await partsIn(page);
	await resetShift(page);
	release();
	await expect
		.poll(async () => JSON.parse((await kept(page)) ?? '{}').searchable_torrents, {
			timeout: 30_000
		})
		.toBe(84_210);
	await frames(page);
	await expect(line).toContainText('9,800');
	expect((await page.locator('.rp-growing').boundingBox())!.height).toBe(tall);
	expect((await row(page, 1).boundingBox())!.y).toBe(before);
	const { cls, mine } = await shift(page);
	expect(mine).toBe(0);
	expect(cls).toBeLessThan(1e-9);
	await query(page, 'nothing');
	await expect(page.getByTestId('results-none')).toBeVisible({ timeout: 30_000 });
	await expect(line).toContainText('84,210');
	await expect(line).toContainText('/h');
});

test('a shorter live line never shrinks a two-line banner over the rows (320 px, 20 px root font)', async ({
	page,
	go,
	mock
}) => {
	await setUp(page, 320, 1);
	await page.addInitScript(() =>
		document.addEventListener('DOMContentLoaded', () => {
			document.documentElement.style.fontSize = '20px';
		})
	);
	// Remembered with a rate; the live answer (a paused crawler) has none: a shorter line.
	await seed(page, 84_210, 2104.5);
	rowsUnlessNothing(mock);
	const release = lateState(mock, 84_215, indexState(84_215, { growing: true }));
	await go('/search?q=lantern');
	await expect(row(page, 1)).toBeVisible({ timeout: 30_000 });
	const line = page.getByTestId('results-cold-start');
	await expect(line).toContainText('/h');
	const before = (await row(page, 1).boundingBox())!.y;
	const tall = (await page.locator('.rp-growing').boundingBox())!.height;
	// The remembered line wraps: two line boxes.
	expect(await line.evaluate((el) => el.getClientRects().length)).toBe(2);
	await partsIn(page);
	await resetShift(page);
	release();
	await expect
		.poll(async () => JSON.parse((await kept(page)) ?? '{}').searchable_torrents, {
			timeout: 30_000
		})
		.toBe(84_215);
	await frames(page);
	await expect(line).toContainText('/h');
	expect((await page.locator('.rp-growing').boundingBox())!.height).toBe(tall);
	expect((await row(page, 1).boundingBox())!.y).toBe(before);
	const { cls, mine } = await shift(page);
	expect(mine).toBe(0);
	expect(cls).toBeLessThan(1e-9);
	await query(page, 'nothing');
	await expect(page.getByTestId('results-none')).toBeVisible({ timeout: 30_000 });
	await expect(line).toContainText('84,215');
	await expect(line).not.toContainText('/h');
});

// X-search-recheck-line: stored torrents are being checked again after a rules change.
const recheck = (progress: number) => indexState(5_000_000, { core_gate: { phase: 2, progress } });

for (const width of [390, 1440]) {
	test(`the recheck line is there before the rows, follows each search and goes at ${width} px`, async ({
		page,
		go,
		mock
	}) => {
		await setUp(page, width, 1);
		rowsUnlessNothing(mock);
		mock.on('searchIndexState', recheck(0.42));
		await go('/search?q=lantern');
		await expect(row(page, 1)).toBeVisible({ timeout: 30_000 });
		const line = page.getByTestId('results-recheck');
		await expect(line).toContainText('42% done');
		expect((await shift(page)).mine).toBe(0);
		// Over an empty answer too, with where the check is by then.
		mock.on('searchIndexState', recheck(0.6));
		await query(page, 'nothing');
		await expect(page.getByTestId('results-none')).toBeVisible({ timeout: 30_000 });
		await expect(line).toContainText('60% done');
		// The check is over: the next search says nothing, and later ones don't ask.
		mock.on('searchIndexState', indexState(5_000_000));
		await query(page, 'lantern');
		await expect(row(page, 1)).toBeVisible({ timeout: 30_000 });
		await query(page, 'nothing');
		await expect(page.getByTestId('results-none')).toBeVisible({ timeout: 30_000 });
		await expect(line).toHaveCount(0);
		const asked = mock.calls('searchIndexState').length;
		await query(page, 'lantern');
		await expect(row(page, 1)).toBeVisible({ timeout: 30_000 });
		expect(mock.calls('searchIndexState')).toHaveLength(asked);
	});

	test(`a late recheck line never moves the rows at ${width} px`, async ({ page, go, mock }) => {
		await setUp(page, width, 1);
		rowsUnlessNothing(mock);
		const release = lateState(mock, 0, recheck(0.42));
		await go('/search?q=lantern');
		await expect(row(page, 1)).toBeVisible({ timeout: 30_000 });
		const before = (await row(page, 1).boundingBox())!.y;
		await partsIn(page);
		await resetShift(page);
		release();
		// The answer has landed (the browser keeps it), but the rows are on screen: no line yet.
		await expect.poll(() => kept(page), { timeout: 30_000 }).not.toBeNull();
		await frames(page);
		await expect(page.getByTestId('results-recheck')).toHaveCount(0);
		expect((await row(page, 1).boundingBox())!.y).toBe(before);
		expect((await shift(page)).mine).toBe(0);
		await query(page, 'nothing');
		await expect(page.getByTestId('results-none')).toBeVisible({ timeout: 30_000 });
		await expect(page.getByTestId('results-recheck')).toContainText('42% done');
	});
}

/** Rows whose hashes tell the queries apart: 1 to 3 for "lantern", from 11 for "amber", 21 "cobalt". */
const FROM = { lantern: 0, amber: 10, cobalt: 20 };
const rowsOf = (ast: unknown) => {
	const word = JSON.stringify(ast);
	const from = Object.entries(FROM).find(([w]) => word.includes(w))?.[1] ?? 0;
	return body(hits(3, from), { total: 3 });
};
/** Every frame from now on: the first row's id with the line above it, each new pair once. */
const watchFrames = (page: Page) =>
	page.evaluate(() => {
		const seen: string[] = ((window as unknown as { __seen: string[] }).__seen = []);
		const look = () => {
			const first = document.querySelector('#results [data-hash]')?.getAttribute('data-hash');
			const line = document.querySelector(
				'[data-testid=results-recheck], [data-testid=results-cold-start], [data-testid=results-loading]'
			);
			const pair = `${first ? parseInt(first.slice(-4).replace(/a/g, '0'), 16) : '-'} ${
				/\d[\d,]*%?/.exec(line?.textContent ?? '')?.[0] ?? 'none'
			}`;
			if (seen.at(-1) !== pair) seen.push(pair);
			requestAnimationFrame(look);
		};
		look();
	});
const seenFrames = (page: Page) =>
	page.evaluate(() => (window as unknown as { __seen: string[] }).__seen);

for (const width of [390, 1440]) {
	test(`the rows wait for a late recheck line's code at ${width} px`, async ({
		page,
		go,
		mock
	}) => {
		await setUp(page, width, 1);
		// A slow link on a first visit: the line's code lands well after the 1 s wait for the answer.
		await page.route('**/_app/immutable/**/*.js', async (route) => {
			try {
				const res = await route.fetch();
				const js = await res.body();
				if (js.includes('results-recheck')) await new Promise((done) => setTimeout(done, 2500));
				await route.fulfill({ response: res, body: js });
			} catch {
				// A fetch that failed under load goes to the network as it is; a closed page ignores this.
				await route.continue().catch(() => {});
			}
		});
		rowsUnlessNothing(mock);
		mock.on('searchIndexState', recheck(0.42));
		await go('/search?q=lantern');
		await watchFrames(page);
		await expect(row(page, 1)).toBeVisible({ timeout: 30_000 });
		await expect(page.getByTestId('results-recheck')).toContainText('42% done');
		await frames(page);
		expect(await seenFrames(page)).not.toContain('1 none');
		expect((await shift(page)).mine).toBe(0);
	});

	test(`the recheck line follows searches that all match, with their rows, at ${width} px`, async ({
		page,
		go,
		mock
	}) => {
		await setUp(page, width, 1);
		// A search answers once /search/state has: the line and the rows can change together.
		let told = Promise.resolve();
		server(mock, (async (sent: { ast: unknown }) => {
			await told;
			return rowsOf(sent.ast);
		}) as never);
		mock.on('searchIndexState', recheck(0.42));
		await go('/search?q=lantern');
		await expect(row(page, 1)).toBeVisible({ timeout: 30_000 });
		const line = page.getByTestId('results-recheck');
		await expect(line).toContainText('42% done');
		await watchFrames(page);
		const next = async (text: string, state: ReturnType<typeof indexState>) => {
			mock.on('searchIndexState', state);
			told = page
				.waitForResponse((r) => r.url().includes('/search/state'))
				.then(() => frames(page)) as Promise<void>;
			await query(page, text);
			await expect(row(page, FROM[text as keyof typeof FROM] + 1)).toBeVisible({ timeout: 30_000 });
		};
		await next('amber', recheck(0.6));
		await expect(line).toContainText('60% done');
		// The check is over, and no search came back empty: the line goes with these rows.
		await next('cobalt', indexState(5_000_000));
		await expect(line).toHaveCount(0);
		await frames(page);
		// No frame had one query's rows under another's line.
		expect(await seenFrames(page)).toEqual(['1 42%', '11 60%', '21 none']);
		// And later searches don't ask.
		const asked = mock.calls('searchIndexState').length;
		told = Promise.resolve();
		await query(page, 'lantern');
		await expect(row(page, 1)).toBeVisible({ timeout: 30_000 });
		expect(mock.calls('searchIndexState')).toHaveLength(asked);
	});

	test(`"still loading" waits for a new query's rows where the recheck line is, at ${width} px`, async ({
		page,
		go,
		mock
	}) => {
		await setUp(page, width, 1);
		server(mock, (sent) => rowsOf(sent.ast));
		mock.on('searchIndexState', recheck(0.42));
		await go('/search?q=lantern');
		await expect(page.getByTestId('results-recheck')).toContainText('42% done', {
			timeout: 30_000
		});
		await expect(row(page, 1)).toBeVisible({ timeout: 30_000 });
		// The next search's read answers after its rows.
		const release = lateState(
			mock,
			0,
			indexState(84_210, {
				catching_up: { searchable: 84_210, total: 200_000, total_approx: false }
			})
		);
		await query(page, 'amber');
		await expect(row(page, 11)).toBeVisible({ timeout: 30_000 });
		const before = (await row(page, 11).boundingBox())!.y;
		const answered = page.waitForResponse((r) => r.url().includes('/search/state'));
		release();
		await answered;
		await frames(page);
		await expect(page.getByTestId('results-recheck')).toContainText('42% done');
		expect((await row(page, 11).boundingBox())!.y).toBe(before);
		await query(page, 'cobalt');
		await expect(row(page, 21)).toBeVisible({ timeout: 30_000 });
		await expect(page.getByTestId('results-recheck')).toHaveCount(0);
		await expect(page.getByText('84,210 of 200,000')).toBeVisible();
	});
}

test("the growing line's figures follow a new query's rows", async ({ page, go, mock }) => {
	await setUp(page, 1440, 1);
	await seed(page, 80_000, 2104.5);
	server(mock, (sent) => rowsOf(sent.ast));
	const release = lateState(mock, 84_210);
	await go('/search?q=lantern');
	await expect(row(page, 1)).toBeVisible({ timeout: 30_000 });
	await expect(page.getByTestId('results-cold-start')).toContainText('80,000');
	await watchFrames(page);
	release();
	await expect
		.poll(async () => JSON.parse((await kept(page)) ?? '{}').searchable_torrents, {
			timeout: 30_000
		})
		.toBe(84_210);
	await frames(page);
	await query(page, 'amber');
	await expect(row(page, 11)).toBeVisible({ timeout: 30_000 });
	await expect(page.getByTestId('results-cold-start')).toContainText('84,210');
	await frames(page);
	expect(await seenFrames(page)).toEqual(['1 80,000', '11 84,210']);
});

test("a new query's rows show without a line whose code isn't there yet", async ({
	page,
	go,
	mock
}) => {
	await setUp(page, 1440, 1);
	let deliver!: () => void;
	const code = new Promise<void>((r) => (deliver = r));
	let asked = '';
	await page.route('**/_app/immutable/**/*.js', async (route) => {
		try {
			const res = await route.fetch();
			const js = await res.body();
			if (js.includes('results-recheck')) {
				asked = route.request().url();
				await code;
			}
			await route.fulfill({ response: res, body: js });
		} catch {
			// A fetch that failed under load goes to the network as it is; a closed page ignores this.
			await route.continue().catch(() => {});
		}
	});
	server(mock, (sent) => rowsOf(sent.ast));
	const release = lateState(mock, 0, recheck(0.42));
	await go('/search?q=lantern');
	await expect(row(page, 1)).toBeVisible({ timeout: 30_000 });
	await watchFrames(page);
	release();
	// The answer asks for the line's code, which doesn't come.
	await expect.poll(() => asked, { timeout: 30_000 }).not.toBe('');
	await query(page, 'amber');
	await expect(row(page, 11)).toBeVisible({ timeout: 30_000 });
	// Once it has, the line comes with the next query's rows, not above these.
	deliver();
	await page.evaluate((url) => import(url), asked);
	await partsIn(page);
	await expect(page.getByTestId('results-recheck')).toHaveCount(0);
	await query(page, 'cobalt');
	await expect(row(page, 21)).toBeVisible({ timeout: 30_000 });
	await expect(page.getByTestId('results-recheck')).toContainText('42% done');
	await frames(page);
	expect(await seenFrames(page)).toEqual(['1 none', '11 none', '21 42%']);
});

test('a late "still growing" waits through more rows and a reload of the query, then comes with a new query\'s rows', async ({
	page,
	go,
	mock
}) => {
	await setUp(page, 1440, 1);
	let expired = false;
	server(mock, (sent) => {
		if (!JSON.stringify(sent.ast).includes('lantern')) return rowsOf(sent.ast);
		if (sent.cursor === 'c2') {
			expired = true;
			return { status: 410, body: { error: { code: 'cursor_expired', message: 'gone' } } };
		}
		return sent.cursor === 'c1'
			? body(hits(50, 50), { total: 150, next_cursor: 'c2' })
			: body(hits(50), { total: 150, next_cursor: expired ? null : 'c1' });
	});
	const release = lateState(mock, 84_210);
	await go('/search?q=lantern');
	await expect(row(page, 1)).toBeVisible({ timeout: 30_000 });
	release();
	await expect.poll(() => kept(page), { timeout: 30_000 }).not.toBeNull();
	await partsIn(page);
	await watchFrames(page);
	// More rows, then an expired list that starts again from the top: the same query.
	await expect(async () => {
		await page.mouse.move(700, 500);
		await page.mouse.wheel(0, 4000);
		expect(expired).toBe(true);
	}).toPass({ timeout: 30_000 });
	await expect(page.getByTestId('results-cold-start')).toHaveCount(0);
	await query(page, 'amber');
	await expect(row(page, 11)).toBeVisible({ timeout: 30_000 });
	await expect(page.getByTestId('results-cold-start')).toContainText('84,210');
	await frames(page);
	const seen = await seenFrames(page);
	expect(seen.at(-1)).toBe('11 84,210');
	expect(seen.slice(0, -1).every((x) => x.endsWith(' none'))).toBe(true);
});

test("the search home doesn't show the recheck line", async ({ page, go, mock }) => {
	server(mock, () => body(hits(3)));
	mock.on('searchIndexState', recheck(0.42));
	await go('/search');
	await page.getByRole('combobox', { name: 'Search torrents' }).click();
	await expect(page.getByTestId('results-empty-title')).toContainText('5,000,000', {
		timeout: 30_000
	});
	await expect(page.getByTestId('results-recheck')).toHaveCount(0);
});
