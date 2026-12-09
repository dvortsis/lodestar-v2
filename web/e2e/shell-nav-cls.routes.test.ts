// The top bar's destinations hold still at boot (X-shell-nav-cls; §10.1 CLS, §10.3): at 1440 px the
// static bar from app.html paints the five links before Atkinson has arrived (font-display: swap,
// no preload), and when the face swaps in each label narrows by 1 to 5 px and the brand name by
// about 10 px, so every link after the first moved left (about 9e-5 at 4x CPU, runner records r16).
// Only shifts whose moved node is inside the bar's nav count here. Name ends in `routes.test.ts` so
// the `core` project runs it.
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

test.describe('the top bar at boot, 1440 px', () => {
	test.use({ viewport: { width: 1440, height: 900 } });

	test('the destinations keep their place when the font arrives after the first paint', async ({
		page
	}) => {
		// The face is held until the static bar has painted in the fallback face, then released: the
		// order a slow connection or a busy CPU gives, made certain.
		let release!: () => void;
		let held = 0;
		const font = new Promise<void>((r) => (release = r));
		await page.route('**/fonts/*.woff2', async (route) => {
			held++;
			await font;
			await route.continue();
		});
		await watchNav(page);
		try {
			// A font request stays pending on purpose, so the load event can't be the gate.
			await page.goto('/search', { waitUntil: 'domcontentloaded' });
			// The bar is up (its links may wait for the face; they must be in place either way).
			await expect(page.locator('header').first()).toBeVisible({ timeout: 10_000 });
			await expect(page.locator('header nav a[data-testid="nav-settings"]')).toBeAttached();
			await expect.poll(() => held, { timeout: 10_000 }).toBeGreaterThan(0);
			await frames(page);
			expect(await atkinson(page), 'the face is still held').toBe(false);
			release();
			await expect.poll(() => atkinson(page), { timeout: 10_000 }).toBe(true);
			await frames(page);
			await expect(page.locator('header nav a[data-testid="nav-settings"]')).toBeVisible();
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
		await frames(page);
		await expect(page.locator('header nav a[data-testid="nav-settings"]')).toBeVisible();
		const nav = await navShifts(page);
		expect(nav, JSON.stringify(nav)).toEqual([]);
	});
});
