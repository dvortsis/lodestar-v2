// The top bar's destinations hold still at boot (X-shell-nav-cls; §10.1 CLS, §10.3): at 1440 px the
// static bar from app.html paints the five links before Atkinson has arrived (font-display: swap,
// no preload), and when the face swaps in each label narrows by 1 to 5 px and the brand name by
// about 10 px, so the links moved left (about 9e-5 at 4x CPU, runner records r16). app.html's boot
// script now keeps the nav transparent (opacity 0: laid out, in the accessibility tree, focusable and
// clickable) until its layout shows the swap and holds still for a frame (or two frames after a
// failed load), or 2 s have passed, or focus lands in it. Only shifts whose moved node is inside the bar's nav count here. Name ends in
// `routes.test.ts` so the `core` project runs it.
import type { Page } from '@playwright/test';
import { expect, test } from './support/test';

type W = {
	__nav: { value: number; startTime: number; moved: string[] }[];
	__navObserver: PerformanceObserver;
	__navTake: (entries: PerformanceEntryList) => void;
};

/** Records every layout shift (not after input) with a source inside `header nav`, and what moved. */
const watchNav = (page: Page) =>
	page.addInitScript(() => {
		const w = window as unknown as W;
		w.__nav = [];
		w.__navTake = (entries) => {
			for (const e of entries as unknown as {
				value: number;
				startTime: number;
				hadRecentInput: boolean;
				sources?: { node?: Node | null }[];
			}[]) {
				if (e.hadRecentInput) continue;
				const moved = (e.sources ?? [])
					.map((s) => (s.node instanceof Element ? s.node : (s.node?.parentElement ?? null)))
					.filter((el): el is Element => !!el?.closest('header nav'))
					.map((el) => el.getAttribute('data-testid') ?? el.nodeName);
				if (moved.length) w.__nav.push({ value: e.value, startTime: e.startTime, moved });
			}
		};
		w.__navObserver = new PerformanceObserver((list) => w.__navTake(list.getEntries()));
		w.__navObserver.observe({ type: 'layout-shift', buffered: true });
	});
/** The nav's shifts so far. Two frames first, so the frame after the last change has been painted
 *  (Chrome makes a layout-shift entry when it paints the frame), then the observer's queue is
 *  drained with takeRecords, so an entry made but not yet delivered to the callback still counts. */
const navShifts = (page: Page) =>
	page.evaluate(async () => {
		const w = window as unknown as W;
		await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
		w.__navTake(w.__navObserver.takeRecords());
		return w.__nav;
	});

/** The bar's nav is drawn (the boot hold makes it transparent, not hidden). */
const navShown = (page: Page) =>
	expect(page.locator('header nav').first()).toHaveCSS('opacity', '1', { timeout: 10_000 });

/** Whether the UI face is loaded in this document (so the swap, if any, has happened). */
const atkinson = (page: Page) =>
	page.evaluate(() => document.fonts.check('14px "Atkinson Hyperlegible Next"'));

/** Holds every font request until the returned `release` is called (call it in `finally`). */
async function holdFonts(page: Page) {
	let release!: () => void;
	const state = { held: 0 };
	const font = new Promise<void>((r) => (release = r));
	await page.route('**/fonts/*.woff2', async (route) => {
		state.held++;
		await font;
		await route.continue().catch(() => {}); // the page may be gone by then
	});
	return { state, release };
}

/** The boot script has run: on /search it unhides the static heading in the same task as the nav
 *  hold (or the app has mounted, which comes later and shows its own). */
const bootScriptRan = (page: Page) =>
	expect(page.getByRole('heading', { level: 1, name: 'Search' }).first()).toBeVisible({
		timeout: 10_000
	});

const settings = (page: Page) => page.locator('header nav a[data-testid="nav-settings"]');

test.describe('the top bar at boot, 1440 px', () => {
	test.use({ viewport: { width: 1440, height: 900 } });

	test('the destinations keep their place when the font arrives after the first paint', async ({
		page
	}) => {
		// The face is held until the static bar has painted in the fallback face, then released: the
		// order a slow connection or a busy CPU gives, made certain. Released as soon as the bar is up,
		// well inside the boot script's 2 s cap.
		const { state, release } = await holdFonts(page);
		await watchNav(page);
		try {
			// A font request stays pending on purpose, so no load event can be the gate.
			await page.goto('/search', { waitUntil: 'commit' });
			await bootScriptRan(page);
			await expect.poll(() => state.held, { timeout: 10_000 }).toBeGreaterThan(0);
			expect(await atkinson(page), 'the face is still held').toBe(false);
			// Not retried: the links wait for the face, laid out but not drawn...
			const opacity = await page
				.locator('header nav')
				.first()
				.evaluate((n) => getComputedStyle(n).opacity);
			expect(opacity, 'the links wait for the face').toBe('0');
			// ...and stay in the accessibility tree meanwhile (W9: the landmark is there before any key).
			await expect(
				page.getByRole('navigation', { name: 'Main' }).getByRole('link', { name: 'Settings' })
			).toHaveCount(1);
			release();
			await expect.poll(() => atkinson(page), { timeout: 10_000 }).toBe(true);
			await navShown(page);
			const nav = await navShifts(page);
			expect(nav, JSON.stringify(nav)).toEqual([]);
		} finally {
			release();
		}
	});

	test('the destinations hold still through boot on a 4x slower CPU', async ({ page, go }) => {
		const cdp = await page.context().newCDPSession(page);
		await cdp.send('Emulation.setCPUThrottlingRate', { rate: 4 });
		await watchNav(page);
		await go('/search');
		// The app has taken the bar over (#boot is gone) and the face has swapped in.
		await expect(page.locator('#boot')).toHaveCount(0, { timeout: 30_000 });
		await expect.poll(() => atkinson(page), { timeout: 10_000 }).toBe(true);
		await navShown(page);
		const nav = await navShifts(page);
		expect(nav, JSON.stringify(nav)).toEqual([]);
	});

	test('a face that never arrives does not keep the links unseen, and they take focus', async ({
		page
	}) => {
		const { state, release } = await holdFonts(page);
		try {
			await page.goto('/search', { waitUntil: 'commit' });
			await expect.poll(() => state.held, { timeout: 10_000 }).toBeGreaterThan(0);
			// No input and no face: only the 2 s cap can show them.
			await navShown(page);
			expect(await atkinson(page), 'the face is still held').toBe(false);
			await settings(page).focus();
			await expect(settings(page)).toBeFocused();
		} finally {
			release();
		}
	});

	test('a failed font request does not keep the links unseen', async ({ page }) => {
		await page.route('**/fonts/*.woff2', (route) => route.abort());
		await page.goto('/search', { waitUntil: 'commit' });
		await navShown(page);
	});

	test('Tab before the face arrives reaches the links and shows them', async ({ page }) => {
		// The static shell alone (app scripts blocked) and the face held: focus landing is the reveal.
		await page.route('**/_app/immutable/**/*.js', (route) => route.abort());
		const { state, release } = await holdFonts(page);
		try {
			await page.goto('/search', { waitUntil: 'commit' });
			await bootScriptRan(page);
			await expect.poll(() => state.held, { timeout: 10_000 }).toBeGreaterThan(0);
			// Skip link, brand, then the first destination.
			for (let i = 0; i < 3; i++) await page.keyboard.press('Tab');
			await expect(page.locator('header nav a[data-testid="nav-search"]')).toBeFocused();
			await navShown(page);
		} finally {
			release();
		}
	});
});
