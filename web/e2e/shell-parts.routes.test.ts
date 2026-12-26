// The shell loads its parts on demand. One that can't load (a dropped connection, a server that was
// updated meanwhile) is no uncaught error, and the page goes on without it.
// Name ends in `routes.test.ts` so the `core` project runs it.
import type { Page } from '@playwright/test';
import { expectNoA11yViolations } from './a11y';
import { body, expect, grid, hits, server } from './search-results.fixtures';
import { chunk } from './support/chunk';
import { liveEvents } from './support/events-server';
import { test } from './support/test';

for (const [part, module] of [
	['the sign-in handler', 'src/lib/shell/later.ts'],
	['the saved language', 'src/lib/i18n/boot.ts'],
	['the full header', 'src/lib/shell/Chrome.svelte'],
	['the toasts', 'src/lib/ui/feedback/Toaster.svelte'],
	['the error screen', 'src/lib/shell/ErrorView.svelte'],
	['the progress facts', 'src/lib/shell/progress.ts'],
	['the restart watch', 'src/lib/features/restart/watch.svelte.ts'],
	['the palette', 'src/lib/shell/CommandPalette.svelte'],
	['the overflow menu', 'src/lib/shell/OverflowMenu.svelte']
] as const)
	test(`${part} can't load: no uncaught error, and the page works`, async ({ page, go, mock }) => {
		await liveEvents(page);
		server(mock, () => body(hits(3)));
		const errors: string[] = [];
		page.on('pageerror', (error) => errors.push(error.message));
		const gate = await chunk(page, module);
		gate.mode = 'fail';
		await go('/search?q=lantern');
		await expect(grid(page)).toBeVisible();
		const field = page.getByRole('combobox', { name: 'Search torrents' });
		await field.click();
		if (part !== 'the full header')
			await expect(page.getByTestId('status-pill')).toHaveAttribute('data-state', /./);
		if (part === 'the palette')
			await expect(async () => {
				await page.keyboard.press('Control+k');
				expect(gate.asked).toBeGreaterThan(0);
			}).toPass({ timeout: 10_000 });
		if (part === 'the overflow menu') await page.getByTestId('more-button').hover();
		await expect.poll(() => gate.asked).toBeGreaterThan(0);
		// What failed has reached the page: a request made after it has been answered.
		await page.evaluate(() => fetch('/robots.txt').then(() => new Promise((r) => setTimeout(r))));
		expect(errors).toEqual([]);
		await field.click();
		await page.keyboard.press('End');
		await page.keyboard.type(' keeper');
		await page.keyboard.press('Enter');
		await expect(page).toHaveURL(/[?&]q=lantern\+keeper/);
		await expect(grid(page)).toBeVisible();
		expect(errors).toEqual([]);
	});

/** The static bar's menu picture: a button only once the full header is here. */
const menu = (page: Page) => page.locator('#boot-header .x-large\\:hidden');
const LINE = "This part of the page couldn't load. Reload the page and try again.";

test.describe('on a phone, without the full header', () => {
	test.use({ viewport: { width: 390, height: 844 } });

	test('a press on the menu reloads the page, once, and the menu opens after it', async ({
		page,
		go,
		mock
	}) => {
		await liveEvents(page);
		server(mock, () => body(hits(3)));
		const gate = await chunk(page, 'src/lib/shell/Chrome.svelte');
		gate.mode = 'fail';
		await go('/search?q=lantern');
		await expect(grid(page)).toBeVisible();
		let loads = 0;
		page.on('domcontentloaded', () => loads++);
		await menu(page).click();
		await expect.poll(() => loads).toBe(1);
		await expect(grid(page)).toBeVisible();
		// The same again after the reload: only a press reloads, the page never does by itself.
		await page.locator('h1').click();
		await expect.poll(() => gate.asked).toBeGreaterThan(1);
		await page.evaluate(() => fetch('/robots.txt').then(() => new Promise((r) => setTimeout(r))));
		expect(loads).toBe(1);
		// A later press, once the header has already failed.
		await gate.release();
		await menu(page).click();
		await expect.poll(() => loads).toBe(2);
		await expect(grid(page)).toBeVisible();
		await menu(page).or(page.getByTestId('menu-button')).click();
		await expect(page.locator('#nav-panel')).toBeVisible();
		expect(loads).toBe(2);
	});

	test('offline, a press says so instead, once', async ({ page, go, mock }) => {
		await liveEvents(page);
		server(mock, () => body(hits(3)));
		const gate = await chunk(page, 'src/lib/shell/Chrome.svelte');
		gate.mode = 'fail';
		const words = await chunk(page, 'src/lib/shell/later.ts');
		words.mode = 'hold';
		await go('/search?q=lantern');
		await expect(grid(page)).toBeVisible();
		await page.evaluate(() =>
			Object.defineProperty(navigator, 'onLine', { value: false, configurable: true })
		);
		let loads = 0;
		page.on('domcontentloaded', () => loads++);
		await menu(page).click();
		await expect.poll(() => gate.asked).toBeGreaterThan(0);
		await words.release();
		const line = page.getByRole('alert').filter({ hasText: LINE });
		await expect(line).toBeVisible();
		await menu(page).click();
		await expect(line).toHaveCount(1);
		expect(loads).toBe(0);
		expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(390);
		await expectNoA11yViolations(page);
	});
});
