// The top bar's destinations hold still at boot (X-shell-nav-cls; §10.1 CLS, §10.3): at 1440 px the
// static bar from app.html paints the five links before Atkinson has arrived (font-display: swap,
// no preload), and when the face swaps in each label narrows by 1 to 5 px and the brand name by
// about 10 px, so the links moved left (about 9e-5 at 4x CPU, runner records r16). app.html's boot
// script now keeps the nav hidden (visibility, so its box is laid out) until the face has loaded,
// failed, or 2 s have passed, or the first key or pointer press. Only shifts whose moved node is
// inside the bar's nav count here. Name ends in `routes.test.ts` so the `core` project runs it.
import type { Page } from '@playwright/test';
import { expect, test } from './support/test';

type W = { __nav: { value: number; startTime: number; moved: string[] }[] };

/** Records every layout shift (not after input) with a source inside `header nav`, and what moved. */
const watchNav = (page: Page) =>
	page.addInitScript(() => {
		const w = window as unknown as W;
		w.__nav = [];
		new PerformanceObserver((list) => {
			for (const e of list.getEntries() as unknown as {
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
		}).observe({ type: 'layout-shift', buffered: true });
	});
const navShifts = (page: Page) => page.evaluate(() => (window as unknown as W).__nav);

/** Two frames: a layout that just changed has landed, and any shift it caused is reported. */
const frames = (page: Page) =>
	page.evaluate(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))));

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
			await frames(page);
			expect(await atkinson(page), 'the face is still held').toBe(false);
			// Not retried: the links wait for the face, laid out but not drawn.
			expect(await settings(page).isVisible(), 'the links wait for the face').toBe(false);
			release();
			await expect.poll(() => atkinson(page), { timeout: 10_000 }).toBe(true);
			await expect(settings(page)).toBeVisible({ timeout: 10_000 });
			await frames(page);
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
		await expect(settings(page)).toBeVisible({ timeout: 10_000 });
		await frames(page);
		const nav = await navShifts(page);
		expect(nav, JSON.stringify(nav)).toEqual([]);
	});

	test('a face that never arrives does not keep the links hidden, and they take focus', async ({
		page
	}) => {
		const { state, release } = await holdFonts(page);
		try {
			await page.goto('/search', { waitUntil: 'commit' });
			await expect.poll(() => state.held, { timeout: 10_000 }).toBeGreaterThan(0);
			// No input and no face: only the 2 s cap can show them.
			await expect(settings(page)).toBeVisible({ timeout: 10_000 });
			expect(await atkinson(page), 'the face is still held').toBe(false);
			await settings(page).focus();
			await expect(settings(page)).toBeFocused();
		} finally {
			release();
		}
	});

	test('a failed font request does not keep the links hidden', async ({ page }) => {
		await page.route('**/fonts/*.woff2', (route) => route.abort());
		await page.goto('/search', { waitUntil: 'commit' });
		await expect(settings(page)).toBeVisible({ timeout: 10_000 });
	});

	test('Tab before the face arrives shows the links and reaches them', async ({ page }) => {
		// The static shell alone (app scripts blocked) and the face held: the keypress is the reveal.
		await page.route('**/_app/immutable/**/*.js', (route) => route.abort());
		const { state, release } = await holdFonts(page);
		try {
			await page.goto('/search', { waitUntil: 'commit' });
			await bootScriptRan(page);
			await expect.poll(() => state.held, { timeout: 10_000 }).toBeGreaterThan(0);
			// Skip link, brand, then the first destination.
			for (let i = 0; i < 3; i++) await page.keyboard.press('Tab');
			await expect(page.locator('header nav a[data-testid="nav-search"]')).toBeFocused();
			await expect(settings(page)).toBeVisible();
		} finally {
			release();
		}
	});
});
