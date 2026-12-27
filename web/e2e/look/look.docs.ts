// Pictures of the new design (UI-look), over the mock's fixtures: `npm run docs:shots -- look`.
// They land beside this file, at twice the pixels.
import { join } from 'node:path';
import type { Page } from '@playwright/test';
import sharp from 'sharp';
import { showAdultSettings } from '../../src/lib/features/discover/testing';
import { NOW, serveSearch } from '../docs/library';
import { freeze } from '../docs/capture';
import { expect } from '../search-results.fixtures';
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

const shoot = async (page: Page, name: string) => {
	await page.evaluate(() => document.fonts.ready);
	const png = await page.screenshot({ animations: 'disabled', caret: 'hide' });
	await sharp(png)
		.png({ palette: true, quality: 95, effort: 8 })
		.toFile(join(OUT, `${name}.png`));
};

test.use({ deviceScaleFactor: Number(process.env.LOOK_SCALE ?? 2) });

async function dress(page: Page, skin: string) {
	await page.addInitScript((s) => localStorage.setItem('lodestar.skin', s), skin);
	await freeze(page);
	await liveEvents(page, crawlerEvent({ at: NOW, searchable: 1_234_567 }));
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
	test('appearance', async ({ page, go, mock }) => {
		mockSettings(mock);
		mock.on('getSettings', showAdultSettings(false));
		await dress(page, 'modern');
		await go('/settings/appearance');
		await wake(page);
		await shoot(page, 'appearance');
	});
});
