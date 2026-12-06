// X-results-drawer-adaptive (owner §2.66 items 1 to 3; architecture §10.15; UI review I1, I3, L5):
// from 1366 px the detail drawer sits beside the results instead of over them, result rows adapt
// to their own width, a fact that doesn't fit drops whole instead of clipping mid-word, also under
// WCAG 1.4.12 text spacing, and Discover's Newest leads with the discovered time. Name ends in
// `routes.test.ts` so the `core` project runs it.
import type { Locator, Page } from '@playwright/test';
import {
	group,
	hit,
	newest,
	response,
	showAdultSettings
} from '../src/lib/features/discover/testing';
import { body, expect, grid, hashOf, hits, row, rowOf, server } from './search-results.fixtures';
import { expectPageSnapshot, freezeClock } from './snapshot';
import { test } from './support/test';

// The text-spacing check injects a style sheet; the preview's CSP would refuse it.
test.use({ bypassCSP: true });

const host = (page: Page) => page.locator('.ls-detail-host');
const drawer = (page: Page) => page.getByTestId('drawer');
const panel = (page: Page) => page.locator('.rp');

async function openRow(page: Page, n: number) {
	await expect(row(page, n)).toBeVisible();
	await rowOf(page, n).focus();
	await page.keyboard.press('Enter');
	await expect(drawer(page)).toBeVisible();
}

const box = async (l: Locator) => {
	const b = await l.boundingBox();
	expect(b).not.toBeNull();
	return b!;
};

/** Every facts line is one line tall, and every fact on it is either wholly inside the part
 * that shows (the line, as far as the row's text column reaches) or wrapped out of it: none is
 * cut at the end. Returns how many facts were checked. */
async function factsWhole(page: Page): Promise<number> {
	const cut = await page.evaluate(() => {
		const bad: string[] = [];
		let seen = 0;
		for (const line of document.querySelectorAll<HTMLElement>('.rr-facts')) {
			const l = line.getBoundingClientRect();
			if (l.width === 0) continue;
			const lh = parseFloat(getComputedStyle(line).lineHeight);
			if (l.height > lh + 1) bad.push(`a facts line ${l.height} px tall (one line: ${lh})`);
			const right = Math.min(l.right, line.closest('.rr-main')!.getBoundingClientRect().right);
			for (const fact of line.children) {
				const f = fact.getBoundingClientRect();
				if (f.width === 0) continue; // display: none in this tier
				seen++;
				const wrapped = f.top >= l.bottom - 1;
				const inside = f.right <= right + 1 && f.left >= l.left - 1;
				if (!wrapped && !inside) bad.push(`${fact.className}: ${fact.textContent?.trim()}`);
			}
		}
		return { bad, seen };
	});
	expect(cut.bad, 'facts cut at the end of their line').toEqual([]);
	return cut.seen;
}

/** The fact is on its line's visible part: not wrapped out, not cut at the end. `toBeVisible`
 * can't tell, since it ignores clipping by `overflow: hidden`. */
async function onLine(l: Locator) {
	const shown = await l.evaluate((el) => {
		const fact = el.closest('.rr-facts > *') ?? el;
		const line = fact.closest('.rr-facts')!.getBoundingClientRect();
		const f = fact.getBoundingClientRect();
		return f.width > 0 && f.top < line.bottom - 1 && f.right <= line.right + 1;
	});
	expect(shown).toBe(true);
}

/** The control's centre is its own: nothing (the drawer) covers it. */
async function uncovered(l: Locator) {
	const hitSelf = await l.evaluate((el) => {
		const r = el.getBoundingClientRect();
		const top = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
		return top !== null && (top === el || el.contains(top));
	});
	expect(hitSelf).toBe(true);
}

test.describe('the drawer beside the results', () => {
	for (const width of [1366, 1440]) {
		test(`at ${width} px it sits beside the results at its minimum width`, async ({
			page,
			go,
			mock
		}) => {
			await page.setViewportSize({ width, height: 900 });
			server(mock, () => body(hits(6)));
			await go('/search?q=lantern');
			await openRow(page, 2);
			await expect(host(page)).toHaveAttribute('data-mode', 'inline');
			const d = await box(drawer(page));
			const r = await box(panel(page));
			// Beside, not over: the results end where the drawer begins.
			expect(r.x + r.width).toBeLessThanOrEqual(d.x + 1);
			// The results keep at least the 480 px floor (§2.66).
			expect(r.width).toBeGreaterThanOrEqual(480);
			// The drawer opens at --drawer-min-width until the window fits more.
			expect(d.width).toBeGreaterThanOrEqual(480);
			expect(d.width).toBeLessThanOrEqual(560);
			// The toolbar and every row stay usable.
			await uncovered(page.getByTestId('results-count'));
			// The toolbar's last control, the first the old overlay covered (I1).
			await uncovered(page.getByTestId('results-toolbar').getByRole('button').last());
			await uncovered(rowOf(page, 1));
			await factsWhole(page);
			// The narrower rows still show the choice facts (I3).
			for (const fact of ['size', 'swarm', 'discovered'])
				await onLine(page.getByTestId(`result-${hashOf(1)}-${fact}`));
		});
	}

	test('at 1366 px the drawer is 480 px and the results about 542 px', async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width: 1366, height: 900 });
		server(mock, () => body(hits(3)));
		await go('/search?q=lantern');
		await openRow(page, 1);
		await expect(host(page)).toHaveAttribute('data-mode', 'inline');
		const d = await box(drawer(page));
		expect(d.width).toBe(480);
		// Inside the window, not pushed past its edge.
		expect(d.x + d.width).toBeLessThanOrEqual(1366 + 0.5);
		// Narrower than --results-min-width, never under the floor (§2.66). About 542 px with
		// overlay scrollbars; a classic scrollbar takes its width from it.
		const r = (await box(panel(page))).width;
		expect(r).toBeLessThan(560);
		expect(r).toBeGreaterThanOrEqual(480);
	});

	test('a stored width is used once the window fits it', async ({ page, go, mock }) => {
		await page.addInitScript(() => localStorage.setItem('lodestar.drawer.width', '640'));
		server(mock, () => body(hits(3)));
		// Too narrow for 640 beside 560 px of results: the drawer gives way first.
		await page.setViewportSize({ width: 1440, height: 900 });
		await go('/search?q=lantern');
		await openRow(page, 1);
		await expect(host(page)).toHaveAttribute('data-mode', 'inline');
		const narrow = (await box(drawer(page))).width;
		expect(narrow).toBeGreaterThanOrEqual(480);
		expect(narrow).toBeLessThan(640);
		expect((await box(panel(page))).width).toBeGreaterThanOrEqual(480);
		// Wide enough: the stored width.
		await page.setViewportSize({ width: 1920, height: 900 });
		await expect.poll(async () => (await box(drawer(page))).width).toBe(640);
		// Resizing never stored the narrowed width.
		expect(await page.evaluate(() => localStorage.getItem('lodestar.drawer.width'))).toBe('640');
	});

	test('widening by keyboard at the cap stores nothing', async ({ page, go, mock }) => {
		await page.addInitScript(() => localStorage.setItem('lodestar.drawer.width', '640'));
		server(mock, () => body(hits(3)));
		await page.setViewportSize({ width: 1440, height: 900 });
		await go('/search?q=lantern');
		await openRow(page, 1);
		const handle = drawer(page).getByRole('separator');
		const capped = Number(await handle.getAttribute('aria-valuenow'));
		expect(capped).toBeLessThan(640);
		await handle.focus();
		await page.keyboard.press('ArrowLeft');
		await page.keyboard.press('Home');
		await expect(handle).toHaveAttribute('aria-valuenow', String(capped));
		expect(await page.evaluate(() => localStorage.getItem('lodestar.drawer.width'))).toBe('640');
		// Narrowing is a choice, and is stored.
		await page.keyboard.press('ArrowRight');
		await expect
			.poll(() => page.evaluate(() => localStorage.getItem('lodestar.drawer.width')))
			.toBe(String(capped - 16));
	});

	test('below 1366 px it still overlays, keeping the list visible', async ({ page, go, mock }) => {
		await page.setViewportSize({ width: 1365, height: 900 });
		server(mock, () => body(hits(3)));
		await go('/search?q=lantern');
		await openRow(page, 1);
		await expect(host(page)).toHaveAttribute('data-mode', 'overlay');
		await expect(grid(page)).toBeVisible();
	});

	test('the 1440 px cell with the drawer open', async ({ page, go, mock }) => {
		await freezeClock(page);
		await page.setViewportSize({ width: 1440, height: 900 });
		server(mock, () => body(hits(6)));
		await go('/search?q=lantern');
		await openRow(page, 2);
		await expect(host(page)).toHaveAttribute('data-mode', 'inline');
		// The Technical details section loads when it scrolls near, and the shot's own resize doesn't wait
		// for it: scroll it into view, wait for it, and put every scroller back before the shot.
		// Scroll to Related's mount, the drawer's last section: it exists only once the torrent has
		// loaded, and is never replaced. The view's last child can still be the loading placeholder,
		// which the loaded detail replaces mid-scroll.
		await page.getByTestId('detail-related-mount').scrollIntoViewIfNeeded();
		await expect(page.locator('[data-section="technical"]')).toBeVisible({ timeout: 10_000 });
		await page.evaluate(() => {
			window.scrollTo(0, 0);
			for (const el of document.querySelectorAll('*')) if (el.scrollTop > 0) el.scrollTop = 0;
		});
		await expectPageSnapshot(page, 'search-drawer-1440');
	});
});

// Review 02 §3a: the 768 and 1024 px cells with result rows on them.
for (const width of [768, 1024]) {
	test(`the ${width} px cell with result rows`, async ({ page, go, mock }) => {
		await freezeClock(page);
		await page.setViewportSize({ width, height: 900 });
		server(mock, () => body(hits(6)));
		await go('/search?q=lantern');
		await expect(row(page, 6)).toBeVisible();
		await expectPageSnapshot(page, `search-rows-${width}`);
	});
}

test.describe('rows adapt to their own width', () => {
	for (const width of [390, 768, 1024, 1366, 1920]) {
		test(`no fact is cut mid-word at ${width} px`, async ({ page, go, mock }) => {
			await page.setViewportSize({ width, height: 900 });
			server(mock, () => body(hits(6)));
			await go('/search?q=lantern');
			await expect(row(page, 1)).toBeVisible();
			expect(await factsWhole(page)).toBeGreaterThan(0);
			// Size, availability and the discovered time survive every width (I3).
			const id = `result-${hashOf(1)}`;
			for (const fact of ['size', 'swarm', 'discovered'])
				await onLine(page.getByTestId(`${id}-${fact}`));
		});
	}

	test('the tiers follow the row, not the window', async ({ page, go, mock }) => {
		server(mock, () => body(hits(3)));
		const id = `result-${hashOf(1)}`;
		// A 1024 px window: rows about 704 px, 680 px inside their padding (container queries read
		// the content box), under the 720 px tier. The composition fact goes;
		// the file count stays. A viewport query would keep both.
		await page.setViewportSize({ width: 1024, height: 900 });
		await go('/search?q=lantern');
		await expect(row(page, 1)).toBeVisible();
		await expect(page.getByTestId(`${id}-composition`)).toBeHidden();
		await onLine(page.getByTestId(`${id}-files`));
		// A wider window, a wider row: both show.
		await page.setViewportSize({ width: 1920, height: 900 });
		await onLine(page.getByTestId(`${id}-composition`));
		await onLine(page.getByTestId(`${id}-files`));
		// The same page at 1366 px with the drawer in flow: rows about 542 px (518 px inside), under
		// the 600 px tier, so the file count goes too.
		await page.setViewportSize({ width: 1366, height: 900 });
		await openRow(page, 2);
		await expect(host(page)).toHaveAttribute('data-mode', 'inline');
		await expect(page.getByTestId(`${id}-files`)).toBeHidden();
		await expect(page.getByTestId(`${id}-composition`)).toBeHidden();
		for (const fact of ['size', 'swarm', 'discovered'])
			await onLine(page.getByTestId(`${id}-${fact}`));
	});

	test("Discover's side panels: a narrow row in a wide window", async ({ page, go, mock }) => {
		mock.on('getSettings', showAdultSettings(false));
		mock.on('getDiscover', () =>
			response({
				newest: newest({ hits: [hit(1)], total: 1, type: null }),
				rising: group({ hits: [hit(3)] }),
				recently_resolved: group({ hits: [hit(4)] })
			})
		);
		// At 1366 px the side panels' rows are about 429 px: the 480 px tier, in a desktop window.
		await page.setViewportSize({ width: 1366, height: 900 });
		await go('/discover');
		const side = page.locator('[aria-labelledby="discover-rising-h"] .rr-row').first();
		await expect(side).toBeVisible();
		expect((await box(side)).width).toBeLessThanOrEqual(480);
		await expect(side.locator('.rr-badges')).toBeHidden();
		await expect(side.locator('.rr-files')).toBeHidden();
		for (const fact of ['.rr-size', '.rr-swarm', '.rr-discovered'])
			await onLine(side.locator(fact));
		// At 1920 px they're about 614 px, 590 px inside their padding (container queries read the
		// content box): past the 480 px tier, so the badges come back, but the composition fact and
		// file count stay out.
		await page.setViewportSize({ width: 1920, height: 900 });
		await expect.poll(async () => (await box(side)).width).toBeGreaterThan(600);
		await onLine(side.locator('.rr-badges'));
		await expect(side.locator('.rr-files')).toBeHidden();
		await expect(side.locator('.rr-comp')).toBeHidden();
		for (const fact of ['.rr-size', '.rr-swarm', '.rr-discovered'])
			await onLine(side.locator(fact));
		expect(await factsWhole(page)).toBeGreaterThan(0);
	});

	test.describe('compact', () => {
		test.use({ density: 'compact' });
		test('compact rows cut no fact either', async ({ page, go, mock }) => {
			await page.setViewportSize({ width: 768, height: 900 });
			server(mock, () => body(hits(6)));
			await go('/search?q=lantern');
			await expect(row(page, 1)).toHaveAttribute('data-density', 'compact');
			expect(await factsWhole(page)).toBeGreaterThan(0);
		});
	});

	test('under WCAG 1.4.12 text spacing, facts still drop whole', async ({ page, go, mock }) => {
		await page.setViewportSize({ width: 1024, height: 900 });
		server(mock, () => body(hits(6)));
		await go('/search?q=lantern');
		await expect(row(page, 1)).toBeVisible();
		await page.addStyleTag({
			content:
				'* { line-height: 1.5 !important; letter-spacing: 0.12em !important; word-spacing: 0.16em !important; } p { margin-bottom: 2em !important; }'
		});
		expect(await factsWhole(page)).toBeGreaterThan(0);
	});
});

test('Discover Newest leads with the discovered time', async ({ page, go, mock }) => {
	await page.setViewportSize({ width: 390, height: 844 });
	mock.on('getSettings', showAdultSettings(false));
	mock.on('getDiscover', () =>
		response({ newest: newest({ hits: [hit(1), hit(2)], total: 2, type: null }) })
	);
	await go('/discover');
	const section = page.locator('[aria-labelledby="discover-newest-h"]');
	const facts = section.locator('.rr-facts').first();
	await expect(facts).toBeVisible();
	// Ordered by `order`: the leftmost fact on the line's visible part is the discovered time.
	const leftmost = await facts.evaluate((line) => {
		const bottom = line.getBoundingClientRect().bottom;
		const shown = [...line.children]
			.map((e) => ({ e, r: e.getBoundingClientRect() }))
			.filter(({ r }) => r.width > 0 && r.top < bottom - 1);
		shown.sort((a, b) => a.r.left - b.r.left);
		return shown[0]?.e.classList.contains('rr-discovered') ?? false;
	});
	expect(leftmost).toBe(true);
});

// X-dra-results-rows (design review DR-a-19, DR-a-10, DR-a-11; §10.4, §10.12, §10.15).
const LONG = 'Ilsa Marrowfield - The Lantern Keeper of the Northern Reach, Complete Series';
const longHits = (n: number) => hits(n).map((h) => ({ ...h, title: `${LONG} ${h.id}` }));
const toolbar = (page: Page) => page.getByTestId('results-toolbar');

/** After the next two frames: whatever the observers set has painted. */
const frames = (page: Page) =>
	page.evaluate(
		() =>
			new Promise<void>((done) => requestAnimationFrame(() => requestAnimationFrame(() => done())))
	);

/** The drawer's top edge against the toolbar's bottom edge, both on screen now. */
const drawerBelowToolbar = (page: Page) =>
	page.evaluate(() => {
		const bar = document.querySelector('[data-testid="results-toolbar"]')!.getBoundingClientRect();
		const drawer = document.querySelector('[data-testid="drawer"]')!.getBoundingClientRect();
		return { bar: Math.round(bar.bottom), drawer: Math.round(drawer.top), height: bar.height };
	});

test.describe('the overlay at x-large keeps the list readable (DR-a-19)', () => {
	test('at 1024 px the rows end at the drawer and the toolbar stays whole', async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width: 1024, height: 900 });
		server(mock, () => body(longHits(6)));
		await go('/search?q=lantern');
		await openRow(page, 2);
		await expect(host(page)).toHaveAttribute('data-mode', 'overlay');
		// B: the drawer starts below the toolbar, so the count and the controls are its own.
		const at = await drawerBelowToolbar(page);
		expect(at.drawer).toBe(at.bar);
		await uncovered(page.getByTestId('results-count'));
		for (const control of await toolbar(page).locator('select:visible, button:visible').all())
			await uncovered(control);
		// A: every row ends at the drawer's edge, in its narrow tier: a title that doesn't fit ends
		// in an ellipsis inside the visible strip, and no fact is cut.
		const d = await box(drawer(page));
		const rows = await page.locator('.rr-row').evaluateAll((els) =>
			els.map((el) => {
				const title = el.querySelector<HTMLElement>('.rr-title')!;
				return {
					right: el.getBoundingClientRect().right,
					title: title.getBoundingClientRect().right,
					ellipsis: getComputedStyle(title).textOverflow,
					clipped: title.scrollWidth > title.clientWidth
				};
			})
		);
		expect(rows.length).toBeGreaterThan(0);
		for (const r of rows) {
			expect(r.right).toBeLessThanOrEqual(d.x + 1);
			expect(r.title).toBeLessThanOrEqual(d.x + 1);
			expect(r.ellipsis).toBe('ellipsis');
			expect(r.clipped).toBe(true);
		}
		expect(await factsWhole(page)).toBeGreaterThan(0);
		// No scrim: the rows beside the drawer are still the page's to click (at the title's start;
		// its end is where a hovered row's actions lie, DR-a-10).
		const start = await page.getByTestId(`result-${hashOf(1)}-title`).evaluate((el) => {
			const r = el.getBoundingClientRect();
			const top = document.elementFromPoint(r.left + 8, r.top + r.height / 2);
			return top === el || el.contains(top);
		});
		expect(start).toBe(true);
		// Closed, the rows take the full width again.
		await page.keyboard.press('Escape');
		await expect(drawer(page)).toHaveCount(0);
		await expect
			.poll(async () => (await box(row(page, 1))).width, { timeout: 10_000 })
			.toBeGreaterThan(d.x);
	});

	test('the drawer follows the toolbar as it resizes, in the same frame', async ({
		page,
		go,
		mock
	}) => {
		// The toolbar is built to stay on one line across x-large (toolbar.css): measured at 1024 to
		// 1365 px, at 100% and 150% text, it doesn't wrap on width alone. It grows when a line joins
		// it (the "came ungrouped" note, a longer translation), which the padding below stands in for.
		await page.setViewportSize({ width: 1365, height: 900 });
		server(mock, () => body(longHits(6)));
		await go('/search?q=lantern');
		await openRow(page, 2);
		await expect(host(page)).toHaveAttribute('data-mode', 'overlay');
		await frames(page);
		const wide = await drawerBelowToolbar(page);
		expect(wide.drawer).toBe(wide.bar);
		// Checked in the frame the toolbar resizes in: an observer registered after the drawer's runs
		// after it in that frame, before paint, so the drawer must already be in place there.
		await page.evaluate(() => {
			const bar = document.querySelector('[data-testid="results-toolbar"]')!;
			const seen: [number, number, number][] = [];
			(window as unknown as { seen: typeof seen }).seen = seen;
			new ResizeObserver(() => {
				const d = document.querySelector('[data-testid="drawer"]')!.getBoundingClientRect();
				const b = bar.getBoundingClientRect();
				seen.push([Math.round(b.height), Math.round(b.bottom), Math.round(d.top)]);
			}).observe(bar, { box: 'border-box' });
		});
		// Across x-large: the toolbar narrows with the window.
		await page.setViewportSize({ width: 1024, height: 900 });
		await frames(page);
		const narrow = await drawerBelowToolbar(page);
		expect(narrow.drawer).toBe(narrow.bar);
		// The toolbar grows again while open, with the results column held still (a tall rail), so
		// only the toolbar's own resize can move the drawer.
		await page.addStyleTag({ content: '#search-rail { min-height: 200rem; }' });
		await frames(page);
		await page.addStyleTag({
			content: '[data-testid="results-toolbar"] { padding-block-end: 3rem !important; }'
		});
		await frames(page);
		const grown = await drawerBelowToolbar(page);
		expect(grown.height).toBeGreaterThan(narrow.height);
		expect(grown.drawer).toBe(grown.bar);
		const seen = await page.evaluate(
			() => (window as unknown as { seen: [number, number, number][] }).seen
		);
		// Seen at the narrower width and at the grown height, each time already in place.
		expect(seen.map(([h]) => h)).toContain(grown.height);
		expect(seen.length).toBeGreaterThanOrEqual(2);
		for (const [, bottom, top] of seen) expect(top, 'no frame at the old top').toBe(bottom);
	});
});

test.describe('narrow rows give the title the width (DR-a-10)', () => {
	const fullTitle = async (page: Page) =>
		row(page, 1).evaluate((el) => {
			const r = el.getBoundingClientRect();
			const main = el.querySelector('.rr-main')!.getBoundingClientRect();
			const pad = parseFloat(getComputedStyle(el).paddingRight);
			return Math.round(r.right - pad - main.right);
		});

	for (const width of [320, 390]) {
		test(`at ${width} px with a mouse the hidden actions hold no space`, async ({
			page,
			go,
			mock
		}) => {
			await page.setViewportSize({ width, height: 844 });
			server(mock, () => body(longHits(3)));
			await go('/search?q=lantern');
			await expect(row(page, 1)).toBeVisible();
			expect(await page.evaluate(() => matchMedia('(pointer: coarse)').matches)).toBe(false);
			// The text column reaches the row's padding: nothing is held for the actions.
			expect(await fullTitle(page)).toBeLessThanOrEqual(1);
			const actions = row(page, 1).locator('.rr-actions');
			await expect(actions).toHaveCSS('opacity', '0');
			// Keyboard focus shows them, as hover does, over the row's end, inside the row.
			await rowOf(page, 1).focus();
			await expect(actions).toHaveCSS('opacity', '1');
			const a = await box(actions);
			const r = await box(row(page, 1));
			expect(a.x + a.width).toBeLessThanOrEqual(r.x + r.width + 1);
			await uncovered(row(page, 1).getByRole('button', { name: /more/i }));
			// Inside the focused row's inset ring, never over it: the ring's corner is the row's.
			const ring = await rowOf(page, 1).evaluate((wrap) => {
				const r = wrap.getBoundingClientRect();
				const at = document.elementFromPoint(r.right - 1, r.top + 1);
				return at !== null && wrap.contains(at) && !at.closest('.rr-actions');
			});
			expect(ring).toBe(true);
			// Hover, too.
			await rowOf(page, 1).blur();
			await row(page, 2).hover();
			await expect(row(page, 2).locator('.rr-actions')).toHaveCSS('opacity', '1');
		});
	}

	test.describe('touch', () => {
		test.use({ hasTouch: true, isMobile: true });
		test('at 390 px under a coarse pointer the actions stay in the row', async ({
			page,
			go,
			mock
		}) => {
			await page.setViewportSize({ width: 390, height: 844 });
			server(mock, () => body(longHits(3)));
			await go('/search?q=lantern');
			await expect(row(page, 1)).toBeVisible();
			expect(await page.evaluate(() => matchMedia('(pointer: coarse)').matches)).toBe(true);
			// Always shown (§10.4), so in flow: the title ends before them, never under them.
			const actions = row(page, 1).locator('.rr-actions');
			await expect(actions).toHaveCSS('opacity', '1');
			await expect(actions).toHaveCSS('position', 'static');
			const a = await box(actions);
			const title = await box(page.getByTestId(`result-${hashOf(1)}-title`));
			expect(title.x + title.width).toBeLessThanOrEqual(a.x);
		});
	});
});

test('a never-scraped row shows the seeders arrow before its "—" (DR-a-11)', async ({
	page,
	go,
	mock
}) => {
	const never = hits(2).map((h, i) =>
		i === 0 ? { ...h, seeders: null, leechers: null, trackers_checked: null } : h
	);
	server(mock, () => body(never));
	for (const width of [390, 1366]) {
		await page.setViewportSize({ width, height: 900 });
		await go('/search?q=lantern');
		const id = `result-${hashOf(1)}`;
		const dash = page.getByTestId(`${id}-never-scraped`);
		await expect(dash).toHaveText('—');
		await expect(dash).toHaveAccessibleName('Never scraped');
		const arrow = page.getByTestId(`${id}-swarm`).locator('svg.rr-icon');
		await expect(arrow).toBeVisible();
		expect((await box(arrow)).x).toBeLessThan((await box(dash)).x);
		await onLine(dash);
	}
});
