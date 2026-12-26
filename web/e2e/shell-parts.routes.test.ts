// The shell loads its parts on demand. One that can't load (a dropped connection, a server that was
// updated meanwhile) is no uncaught error, and the page goes on without it.
// Name ends in `routes.test.ts` so the `core` project runs it.
import { body, expect, grid, hits, server } from './search-results.fixtures';
import { chunk } from './support/chunk';
import { liveEvents } from './support/events-server';
import { test } from './support/test';

for (const [part, module] of [
	['the sign-in handler', 'src/lib/features/auth/session.svelte.ts'],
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
