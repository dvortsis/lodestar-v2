// X-safari-press: what a press does where the browser doesn't focus the pressed button, as in Safari
// (support/safari-press.ts). The query bar's own cases are in search-bar-open.routes.test.ts.
// Name ends in `routes.test.ts` so the `core` project runs it.
import { body, expect, grid, hits, server } from './search-results.fixtures';
import { liveEvents } from './support/events-server';
import { pressLikeSafari } from './support/safari-press';
import { test } from './support/test';

for (const touch of [false, true])
	for (const safari of [false, true])
		test.describe(`${safari ? 'Safari' : 'Chromium'}, ${touch ? 'touch' : 'mouse'}`, () => {
			test.use({ hasTouch: touch, isMobile: touch });
			test('a popover opens and closes by its button', async ({ page, go, mock }) => {
				server(mock, () => body(hits(3)));
				await go('/search?q=lantern');
				await expect(grid(page)).toBeVisible();
				if (safari) await pressLikeSafari(page);
				const button = page.getByRole('button', { name: 'Syntax', exact: true });
				const panel = page.getByRole('dialog', { name: 'Search syntax' });
				const press = () => (touch ? button.tap() : button.click());
				// Counts what the panel does, so one that closes and opens again can't pass in between.
				await page.evaluate(() => {
					const w = window as unknown as { opened: number };
					w.opened = 0;
					new MutationObserver((all) => {
						for (const { addedNodes } of all)
							for (const node of addedNodes)
								if (node instanceof Element && node.querySelector('[role="dialog"]')) w.opened++;
								else if (node instanceof Element && node.matches('[role="dialog"]')) w.opened++;
					}).observe(document.body, { childList: true, subtree: true });
				});
				for (const time of [1, 2]) {
					await press();
					await expect(panel).toBeVisible();
					await press();
					await expect(panel).toHaveCount(0);
					expect(await page.evaluate(() => (window as unknown as { opened: number }).opened)).toBe(
						time
					);
				}
			});
		});

test('a popover opened by a press in Safari still closes when Tab leaves it', async ({
	page,
	go,
	mock
}) => {
	server(mock, () => body(hits(3)));
	await go('/search?q=lantern');
	await expect(grid(page)).toBeVisible();
	await pressLikeSafari(page);
	await page.getByRole('button', { name: 'Syntax', exact: true }).click();
	const panel = page.getByRole('dialog', { name: 'Search syntax' });
	await expect(panel).toBeVisible();
	await panel.getByRole('button').last().focus();
	await page.keyboard.press('Tab');
	await expect(panel).toHaveCount(0);
});

test('Change stops listening after a press elsewhere, in Safari', async ({ page, go, mock }) => {
	const field = <T>(value: T) => ({
		value,
		env: null,
		read_only: false,
		restart_required: false,
		source: 'db' as const
	});
	mock.on('getSettings', {
		section: 'preferences',
		revision: 1,
		restart_required: [],
		fields: { shortcuts: field(true), shortcut_keys: field({}) }
	});
	await liveEvents(page);
	await go('/dev/shortcuts');
	const change = page.getByTestId('shortcut-change-results.next');
	await expect(change).toBeVisible();
	await pressLikeSafari(page);
	await change.click();
	await expect(change).toHaveAttribute('aria-pressed', 'true');
	await page.getByRole('heading').first().click();
	await expect(change).toHaveAttribute('aria-pressed', 'false');
	await change.click(); // its own button still ends it
	await expect(change).toHaveAttribute('aria-pressed', 'true');
	await change.click();
	await expect(change).toHaveAttribute('aria-pressed', 'false');
	// Another row's button takes over at once.
	await change.click();
	const other = page.getByTestId('shortcut-change-results.previous');
	await other.click();
	await expect(change).toHaveAttribute('aria-pressed', 'false');
	await expect(other).toHaveAttribute('aria-pressed', 'true');
});
