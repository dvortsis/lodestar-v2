// Pictures of the new design (UI-look), over the mock's fixtures: `npm run docs:shots -- look`.
// They land beside this file, at twice the pixels.
import { join } from 'node:path';
import type { Page } from '@playwright/test';
import sharp from 'sharp';
import { NOW, serveSearch } from '../docs/library';
import { freeze } from '../docs/capture';
import { expect } from '../search-results.fixtures';
import { expectNoA11yViolations } from '../a11y';
import { crawlerEvent, engage, liveEvents } from '../support/events-server';
import { mockSettings } from '../support/settings-fixture';
import { test } from '../support/test';

const OUT = process.env.LOOK_DIR ?? join(process.cwd(), 'e2e', 'look');
const FIRST = 'result-' + 'a'.repeat(39) + '1';

type Look = { skin: string; mode: 'light' | 'dark'; width: number; height: number; shot: string };
const looks: Look[] = [
	['modern', 'light', 1440, 900],
	['modern', 'dark', 1440, 900],
	['modern', 'light', 768, 1024],
	['modern', 'light', 390, 844],
	['retro-90s', 'dark', 1440, 900],
	['minimalistic', 'light', 1440, 900],
	['retro-futuristic', 'light', 1440, 900],
	['futuristic', 'dark', 1440, 900]
].map(([skin, mode, width, height]) => ({
	skin,
	mode,
	width,
	height,
	shot: `search-${skin}-${mode}-${width}`
})) as Look[];

const plain = (v: unknown) => ({
	value: v,
	source: 'default' as const,
	read_only: false,
	restart_required: false,
	env: null
});
const FIELDS: Record<string, Record<string, ReturnType<typeof plain>>> = {
	preferences: {
		theme: plain('riverstone'),
		theme_dark: plain(''),
		mode: plain('light'),
		density: plain('comfortable'),
		motion: plain('system'),
		illustrations: plain(true)
	},
	content: { show_adult: plain(false) }
};

const shoot = async (page: Page, name: string) => {
	await page.evaluate(() => document.fonts.ready);
	const png = await page.screenshot({ animations: 'disabled', caret: 'hide' });
	await sharp(png)
		.png({ compressionLevel: 9 })
		.toFile(join(OUT, `${name}.png`));
};

test.use({ deviceScaleFactor: Number(process.env.LOOK_SCALE ?? 2) });

async function dress(page: Page, skin: string) {
	await page.addInitScript((s) => localStorage.setItem('lodestar.skin', s), skin);
	await freeze(page);
	await liveEvents(page, crawlerEvent({ at: NOW, searchable: 84_210 }));
}
async function wake(page: Page) {
	await engage(page);
	// The clock is frozen: let the frame's own timers run so its status shows.
	await page.clock.runFor(31_000);
	await expect(page.locator('.status-footer .footer-item').first()).toBeAttached({
		timeout: 15_000
	});
}

for (const look of looks) {
	test.describe(look.shot, () => {
		test.use({
			viewport: { width: look.width, height: look.height },
			themeId: `riverstone-${look.mode}`,
			colorMode: look.mode
		});
		test(look.shot, async ({ page, go, mock }) => {
			serveSearch(mock);
			await dress(page, look.skin);
			await go('/search?q=lantern+res%3A1080p');
			await expect(page.getByTestId(FIRST)).toBeVisible({ timeout: 15_000 });
			await wake(page);
			if (look.width < 1440) await shoot(page, look.shot);
			await page.getByTestId(FIRST).click();
			await expect(page.getByTestId('drawer')).toBeVisible();
			await expect(page.getByTestId('detail-files')).toBeVisible();
			await page.mouse.move(0, 0);
			await expect(page.locator('[data-inspected]')).toHaveCount(1);
			await page.clock.runFor(2_000);
			await shoot(page, look.width < 1440 ? `${look.shot}-details` : look.shot);
		});
	});
}

// The skins that carry the most of their own colours, in those.
for (const skin of ['retro-90s', 'futuristic'])
	test.describe(`${skin} own`, () => {
		test.use({
			viewport: { width: 1440, height: 900 },
			themeId: `skin-${skin}-dark`,
			colorMode: 'dark'
		});
		test(`search-${skin}-own-colors-dark-1440`, async ({ page, go, mock }) => {
			serveSearch(mock);
			await dress(page, skin);
			await go('/search?q=lantern+res%3A1080p');
			await expect(page.getByTestId(FIRST)).toBeVisible({ timeout: 15_000 });
			await wake(page);
			await page.getByTestId(FIRST).click();
			await expect(page.getByTestId('detail-files')).toBeVisible();
			await page.mouse.move(0, 0);
			await page.clock.runFor(2_000);
			await shoot(page, `search-${skin}-own-colors-dark-1440`);
		});
	});

test.describe('others', () => {
	test.use({
		viewport: { width: 1440, height: 900 },
		themeId: 'riverstone-light',
		colorMode: 'light'
	});
	test('search-table', async ({ page, go, mock }) => {
		serveSearch(mock);
		await dress(page, 'modern');
		await go('/search?q=lantern+res%3A1080p&view=table');
		await expect(page.getByTestId('table-row-1')).toBeVisible({ timeout: 15_000 });
		await wake(page);
		await page.getByTestId('select-mode').click();
		for (const n of [1, 2, 4]) await page.getByTestId(`table-select-${n}`).click();
		await expect(page.getByTestId('bulk-bar')).toBeVisible();
		await shoot(page, 'search-table-selection');
	});
	test('table fits', async ({ page, go, mock }) => {
		serveSearch(mock);
		await dress(page, 'modern');
		await go('/search?q=lantern+res%3A1080p&view=table');
		await expect(page.getByTestId('table-row-1')).toBeVisible({ timeout: 15_000 });
		await wake(page);
		for (const width of [2250, 1700, 1440, 1280, 1024, 768, 600, 390, 320]) {
			await page.setViewportSize({ width, height: 900 });
			const over = () => page.locator('.rt-scroll').evaluate((e) => e.scrollWidth - e.clientWidth);
			await expect.poll(over, { message: `at ${width}` }).toBeLessThanOrEqual(0);
		}
	});
	test('search-filters', async ({ page, go, mock }) => {
		serveSearch(mock);
		await dress(page, 'modern');
		await go('/search?q=lantern+res%3A1080p');
		await expect(page.getByTestId(FIRST)).toBeVisible({ timeout: 15_000 });
		await wake(page);
		await page.getByTestId('facet-open').click();
		await expect(page.getByTestId('facet-size-histogram')).toBeVisible();
		await shoot(page, 'search-filters');
	});
	for (const [name, skin] of [
		['appearance', 'modern'],
		['appearance-futuristic', 'futuristic']
	] as const)
		test(name, async ({ page, go, mock }) => {
			mockSettings(mock);
			mock.on('getSettings', (request) => {
				const section = new URL(request.url()).pathname.split('/').at(-1)!;
				return {
					status: 200,
					body: { section, revision: 3, restart_required: [], fields: FIELDS[section] ?? {} }
				};
			});
			await page.setViewportSize({ width: 1440, height: name === 'appearance' ? 900 : 1500 });
			await dress(page, skin);
			await go('/settings/appearance');
			await expect(page.getByTestId('colors-riverstone')).toBeVisible({ timeout: 15_000 });
			await wake(page);
			await shoot(page, name);
		});
});

// axe on Search with its details open, in every skin, light and dark, and on Appearance.
for (const skin of ['modern', 'retro-90s', 'minimalistic', 'retro-futuristic', 'futuristic'])
	for (const mode of ['light', 'dark'] as const)
		test.describe('axe', () => {
			test.use({
				viewport: { width: 1440, height: 900 },
				themeId: `riverstone-${mode}`,
				colorMode: mode,
				deviceScaleFactor: 1
			});
			test(`axe ${skin} ${mode}`, async ({ page, go, mock }) => {
				serveSearch(mock);
				await dress(page, skin);
				await go('/search?q=lantern+res%3A1080p');
				await expect(page.getByTestId(FIRST)).toBeVisible({ timeout: 15_000 });
				await wake(page);
				await page.getByTestId(FIRST).click();
				await expect(page.getByTestId('detail-files')).toBeVisible();
				await page.clock.runFor(2_000);
				await page.clock.resume(); // axe waits on timers
				await expectNoA11yViolations(page);
			});
		});

test.describe('room', () => {
	test.use({ deviceScaleFactor: 1 });
	for (const [width, scale] of [
		[320, 100],
		[390, 125],
		[768, 125],
		[1024, 100],
		[1440, 125],
		[2250, 100]
	] as const)
		test(`no sideways scroll at ${width}, text ${scale}%`, async ({ page, go, mock }) => {
			await page.setViewportSize({ width, height: 900 });
			serveSearch(mock);
			await dress(page, 'futuristic');
			await page.addInitScript((s) => localStorage.setItem('lodestar.scale', s), String(scale));
			await go('/search?q=lantern+res%3A1080p');
			await expect(page.getByTestId(FIRST)).toBeVisible({ timeout: 15_000 });
			await wake(page);
			const over = () => page.evaluate(() => document.documentElement.scrollWidth - innerWidth);
			expect(await over()).toBeLessThanOrEqual(0);
			await page.getByTestId(FIRST).click();
			await expect(page.getByTestId('detail-files')).toBeVisible();
			expect(await over()).toBeLessThanOrEqual(0);
			if (process.env.LOOK_DIR) await shoot(page, `room-${width}`);
			expect(await page.evaluate(() => document.documentElement.dataset.skin)).toBe('futuristic');
		});
	test('a skin and a palette are chosen, and a reload keeps them', async ({ page, go, mock }) => {
		mockSettings(mock);
		// The server remembers the choice. (The harness writes its own theme cache before each load, so
		// this shows the account's answer coming back, not the pre-paint cache.)
		let theme = 'riverstone';
		mock.on('getSettings', (request) => {
			const section = new URL(request.url()).pathname.split('/').at(-1)!;
			return {
				status: 200,
				body: {
					section,
					revision: 3,
					restart_required: [],
					fields:
						section === 'preferences'
							? { ...FIELDS.preferences, theme: plain(theme) }
							: (FIELDS[section] ?? {})
				}
			};
		});
		mock.on('patchSettings', (request) => {
			theme = (request.postDataJSON() as { theme?: string }).theme ?? theme;
			return {
				status: 200,
				body: { section: 'preferences', revision: 4, restart_required: [], fields: {} }
			};
		});
		await go('/settings/appearance');
		await page.getByTestId('skin-minimalistic').click();
		await page.getByTestId('colors-find').fill('slate');
		await page.getByTestId('colors-kit-slate-dark').click();
		const now = () =>
			page.evaluate(() => {
				const { skin, theme, scheme } = document.documentElement.dataset;
				return [skin, theme, scheme, document.documentElement.style.colorScheme].join(' ');
			});
		await expect.poll(now).toBe('minimalistic kit-slate-dark dark dark');
		await expect(page.getByTestId('colors-fixed')).toBeVisible();
		await page.reload({ waitUntil: 'commit' });
		await expect.poll(now).toBe('minimalistic kit-slate-dark dark dark');
	});
});
