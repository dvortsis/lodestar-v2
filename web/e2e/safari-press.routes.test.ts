// X-safari-press: what a press does where the browser doesn't focus the pressed button, as in Safari
// (support/safari-press.ts). The query bar's own cases are in search-bar-open.routes.test.ts.
// Name ends in `routes.test.ts` so the `core` project runs it.
import { body, expect, grid, hits, server } from './search-results.fixtures';
import { liveEvents } from './support/events-server';
import type { OpenApiMock } from './support/openapi-mock';
import { pressLikeSafari } from './support/safari-press';
import { test } from './support/test';

/** The Keyboard screen's settings, every shortcut at its default. */
function settings(mock: OpenApiMock) {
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
}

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

for (const how of ['let go elsewhere', 'made with the right button'])
	test(`a press ${how} leaves no popover over what Tab reaches, in Safari`, async ({
		page,
		go,
		mock
	}) => {
		server(mock, () => body(hits(3)));
		await page.setViewportSize({ width: 1366, height: 800 });
		await go('/search?q=lantern');
		await expect(grid(page)).toBeVisible();
		await pressLikeSafari(page);
		const button = page.getByRole('button', { name: 'Syntax', exact: true });
		await button.click();
		const panel = page.getByRole('dialog', { name: 'Search syntax' });
		await expect(panel).toBeVisible();
		if (how === 'let go elsewhere') {
			await button.hover();
			await page.mouse.down();
			await page.mouse.move(700, 780);
			await page.mouse.up();
		} else await button.click({ button: 'right' });
		await page.keyboard.press('Tab');
		await expect(panel).toHaveCount(0);
	});

test('Change stops listening after a press elsewhere, in Safari', async ({ page, go, mock }) => {
	settings(mock);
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

for (const touch of [false, true])
	for (const safari of [false, true])
		test.describe(`a refused key, then another row, ${safari ? 'Safari' : 'Chromium'}, ${touch ? 'touch' : 'mouse'}`, () => {
			test.use({ hasTouch: touch, isMobile: touch, viewport: { width: 390, height: 800 } });
			test('the press on the other row counts', async ({ page, go, mock }) => {
				settings(mock);
				await liveEvents(page);
				await go('/dev/shortcuts');
				const change = page.getByTestId('shortcut-change-results.next');
				const other = page.getByTestId('shortcut-change-results.previous');
				await expect(change).toBeVisible();
				if (safari) await pressLikeSafari(page);
				await (touch ? change.tap() : change.click());
				await expect(change).toHaveAttribute('aria-pressed', 'true');
				await page.keyboard.press('Control+b');
				await expect(page.getByText('Use a key without Ctrl, Alt or Win')).toBeVisible();
				await (touch ? other.tap() : other.click());
				await expect(other).toHaveAttribute('aria-pressed', 'true');
				await expect(change).toHaveAttribute('aria-pressed', 'false');
				await expect(page.getByText('Use a key without Ctrl, Alt or Win')).toHaveCount(0);
			});
		});
