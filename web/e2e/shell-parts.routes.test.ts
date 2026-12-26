// The shell loads its parts on demand. One that can't load (a dropped connection, a server that was
// updated meanwhile) is no uncaught error, and the page goes on without it.
// Name ends in `routes.test.ts` so the `core` project runs it.
import type { Page } from '@playwright/test';
import { expectNoA11yViolations } from './a11y';
import { body, expect, grid, hashOf, hits, row, server } from './search-results.fixtures';
import { chunk } from './support/chunk';
import { liveEvents } from './support/events-server';
import { test } from './support/test';
import { enlargeRoot } from './support/text-size';

for (const [part, module] of [
	['the sign-in handler', 'src/lib/shell/later.svelte.ts'],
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

const line = (page: Page) => page.getByTestId('shell-missing');
/** What the server says when asked whether it's there; 0: nothing, only the network is. */
const probe = (page: Page, status: 200 | 503 | 0) =>
	page.route('**/_app/version.json', (route) =>
		status ? route.fulfill({ status, json: { version: 'x' } }) : route.abort()
	);
/** Counts the page's loads from now on. */
const countLoads = (page: Page) => {
	const seen = { loads: 0 };
	page.on('domcontentloaded', () => seen.loads++);
	return seen;
};
/** A request made after what came before it has been answered. */
const settled = (page: Page) =>
	page.evaluate(() => fetch('/robots.txt').then(() => new Promise((r) => setTimeout(r))));

test.describe('on a phone, without the full header', () => {
	test.use({ viewport: { width: 390, height: 844 } });
	test.beforeEach(async ({ page, mock }) => {
		await liveEvents(page);
		server(mock, () => body(hits(3)));
	});

	test('the line shows without a press on the menu, for the keyboard and screen readers', async ({
		page,
		go
	}) => {
		const gate = await chunk(page, 'src/lib/shell/Chrome.svelte');
		gate.mode = 'fail';
		await go('/search?q=lantern');
		await expect(grid(page)).toBeVisible();
		await page.keyboard.press('Shift');
		await expect(line(page)).toHaveText(LINE);
		await expect(line(page)).toHaveAttribute('role', 'alert');
		expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(390);
		await expectNoA11yViolations(page);
		// From 1024 px the static links are there, and nothing is behind the picture...
		await page.setViewportSize({ width: 1100, height: 800 });
		await expect(menu(page)).toBeHidden();
		await expect(line(page)).toBeHidden();
		// ...but large text needs the menu there too.
		await enlargeRoot(page, 2);
		await expect(menu(page)).toBeVisible();
		await expect(line(page)).toBeVisible();
	});

	test('a press on the menu reloads the page, once, and the menu opens after it', async ({
		page,
		go
	}) => {
		await probe(page, 200);
		const gate = await chunk(page, 'src/lib/shell/Chrome.svelte');
		gate.mode = 'fail';
		await go('/search?q=lantern');
		await expect(grid(page)).toBeVisible();
		await page.locator('h1').click();
		await expect(line(page)).toBeVisible();
		const seen = countLoads(page);
		await menu(page).click();
		await expect.poll(() => seen.loads).toBe(1);
		await expect(grid(page)).toBeVisible();
		// The same again after the reload: only a press reloads, the page never does by itself.
		await page.locator('h1').click();
		await expect(line(page)).toBeVisible();
		await settled(page);
		expect(seen.loads).toBe(1);
		await gate.release();
		await menu(page).click();
		await expect.poll(() => seen.loads).toBe(2);
		await expect(grid(page)).toBeVisible();
		await menu(page).or(page.getByTestId('menu-button')).click();
		await expect(page.locator('#nav-panel')).toBeVisible();
		await expect(line(page)).toHaveCount(0);
		expect(seen.loads).toBe(2);
	});

	test('the press that asked for the header reloads too, when the header fails after it', async ({
		page,
		go
	}) => {
		await probe(page, 200);
		const gate = await chunk(page, 'src/lib/shell/Chrome.svelte');
		gate.mode = 'hold';
		await go('/search?q=lantern');
		await expect(grid(page)).toBeVisible();
		const seen = countLoads(page);
		await menu(page).click();
		await expect.poll(() => gate.asked).toBeGreaterThan(0);
		await settled(page); // the click is over
		expect(seen.loads).toBe(0);
		gate.refuse();
		await expect.poll(() => seen.loads).toBe(1);
	});

	test('the server is down: a press keeps the page and its line', async ({ page, go }) => {
		const gate = await chunk(page, 'src/lib/shell/Chrome.svelte');
		gate.mode = 'fail';
		await go('/search?q=lantern');
		await expect(grid(page)).toBeVisible();
		const seen = countLoads(page);
		for (const status of [0, 503] as const) {
			await probe(page, status);
			const asked = page.waitForRequest('**/_app/version.json');
			await menu(page).click();
			await asked;
			await settled(page);
		}
		await expect(line(page)).toHaveCount(1);
		await expect(grid(page)).toBeVisible();
		expect(seen.loads).toBe(0);
	});

	test('with another part missing too, only one line is announced', async ({ page }) => {
		for (const module of ['shell/Chrome', 'features/search/table/ResultsTable'])
			(await chunk(page, `src/lib/${module}.svelte`)).mode = 'fail';
		await page.goto('/search?q=lantern&view=table');
		await expect(page.getByTestId('part-missing')).toBeVisible();
		await page.keyboard.press('Shift');
		await expect(line(page)).toBeVisible();
		await expect(page.getByRole('alert').filter({ hasText: LINE })).toHaveCount(1);
	});
});

for (const [name, module] of [
	['the full header', 'src/lib/shell/Chrome.svelte'],
	['the toasts', 'src/lib/ui/feedback/Toaster.svelte']
] as const)
	test(`without ${name}, a press that can't be answered says so where the page is`, async ({
		page,
		go,
		mock
	}) => {
		await liveEvents(page);
		server(mock, () => body(hits(8), { total: 8 }));
		for (const m of [module, 'src/lib/ui/overlays/Menu.svelte'])
			(await chunk(page, m)).mode = 'fail';
		await go('/search?q=lantern');
		await page.setViewportSize({ width: 1366, height: 420 });
		await row(page, 7).scrollIntoViewIfNeeded();
		await row(page, 7).hover();
		await expect(line(page)).toBeHidden();
		await page.getByTestId(`result-${hashOf(7)}-more`).click();
		await expect(line(page)).toBeInViewport();
		await expect(line(page)).toHaveAttribute('role', 'alert');
	});
