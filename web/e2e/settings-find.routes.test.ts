// Going to a setting (X-va-settings) with the mouse and slow answers, against the OpenAPI mock: the
// part stays on screen while the page above it loads, nothing is taken from someone already doing
// something else, unsaved changes come first, and Back, Forward and links go there too. By keyboard
// alone, with axe: settings-find.keyboard.test.ts.
import type { Page } from '@playwright/test';
import { liveEvents } from './support/events-server';
import { expect as baseExpect, test } from './support/test';
import {
	FIXTURE_INDEX,
	SettingsBackend,
	fixtureValues,
	type MockLike
} from '../src/lib/features/settings/form/testing/e2e-backend';

const expect = baseExpect.configure({ timeout: 10_000 });

/** Waits until the page has drawn what was just done to it, its scroll events included. */
const drawn = (page: Page) =>
	page.evaluate(
		() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))
	);
const box = (page: Page) => page.locator('.settings-navigation input');
/** Searches for `text` and opens the first result, which is `label`. */
async function open(page: Page, text: string, label: string) {
	await box(page).fill(text);
	await expect(page.getByRole('option').first()).toContainText(label);
	await box(page).press('Enter');
}

test.describe('Settings search: going there', () => {
	test.beforeEach(async ({ mock, page }) => {
		await liveEvents(page);
		new SettingsBackend(FIXTURE_INDEX, fixtureValues()).attach(mock as unknown as MockLike);
		const on = mock.on.bind(mock) as (id: string, f: unknown) => unknown;
		on('getNetworkCheck', () => ({ status: 200, body: { reachable: true } }));
		on('listKeys', { keys: [] });
	});

	test.use({ viewport: { width: 1366, height: 768 } });

	/** The API keys of Security, which load above most of its parts: answered when `release` runs. */
	async function heldKeys(page: Page) {
		let release = () => {};
		const held = new Promise<void>((done) => (release = done));
		const key = (id: number) => ({
			id,
			name: `App ${id}`,
			kind: 'api_key',
			scopes: ['torznab'],
			status: 'active',
			prefix: 'ls_k7Qd',
			created_at: 1_700_000_000,
			last_used_at: null,
			expires_at: null,
			revoked_at: null,
			saved_search_id: null
		});
		await page.route('**/api/v1/keys', async (route) => {
			await held;
			await route.fulfill({ json: { keys: Array.from({ length: 12 }, (_, i) => key(i + 1)) } });
		});
		return release;
	}

	test('a part stays on screen when something above it loads late', async ({ page }) => {
		const release = await heldKeys(page);
		// A direct link, which goes there as a result does.
		await page.goto('/settings/security#security-cookies');
		const heading = page.getByRole('heading', { name: 'Secure cookies' });
		await expect(heading).toBeFocused();
		await expect(heading).toBeInViewport();
		const y = () => heading.evaluate((el) => el.getBoundingClientRect().top + scrollY);
		const before = await y();
		release();
		await expect(page.getByText('App 12')).toBeAttached();
		expect(await y()).toBeGreaterThan(before + 300);
		await expect(heading).toBeInViewport();
		await expect(heading).toBeFocused();
	});

	test('a page that loads late never takes the scroll or the focus from the person', async ({
		page
	}) => {
		const release = await heldKeys(page);
		await page.goto('/settings/security#security-cookies');
		const heading = page.getByRole('heading', { name: 'Secure cookies' });
		await expect(heading).toBeFocused();
		await box(page).click();
		await page.keyboard.type('a');
		await page.mouse.move(900, 400);
		await page.mouse.wheel(0, -5000);
		await expect.poll(() => page.evaluate(() => scrollY)).toBe(0);
		release();
		await expect(page.getByText('App 12')).toBeAttached();
		await drawn(page);
		expect(await page.evaluate(() => scrollY)).toBe(0);
		await expect(box(page)).toBeFocused();
	});

	test('a scroll by anything else ends it too', async ({ page }) => {
		const release = await heldKeys(page);
		await page.goto('/settings/security#security-cookies');
		const heading = page.getByRole('heading', { name: 'Secure cookies' });
		await expect(heading).toBeFocused();
		expect(await page.evaluate(() => scrollY)).toBeGreaterThan(0);
		// As a screen reader or the browser's own find bar does: no wheel, key or pointer.
		await page.evaluate(() => scrollTo(0, 0));
		release();
		await expect(page.getByText('App 12')).toBeAttached();
		await drawn(page);
		expect(await page.evaluate(() => scrollY)).toBe(0);
	});

	test('a page that gets shorter while it loads is no scroll of the person', async ({ page }) => {
		const release = await heldKeys(page);
		await page.goto('/settings/security#security-cookies');
		const heading = page.getByRole('heading', { name: 'Secure cookies' });
		await expect(heading).toBeFocused();
		const y = () => page.evaluate(() => scrollY);
		// As in Safari, which doesn't follow what loads above.
		await page.addStyleTag({ content: '* { overflow-anchor: none !important; }' });
		const block = (id: string, where: 'prepend' | 'append', height: number) =>
			page.evaluate(
				([id, where, height]) => {
					const el = document.createElement('div');
					el.id = id;
					el.style.height = `${height}px`;
					document.querySelector('main')![where](el);
				},
				[id, where, height] as const
			);
		const before = await y();
		await block('late-below', 'append', 2000);
		await block('late-above', 'prepend', 40);
		await expect.poll(y).toBeGreaterThan(before + 40);
		const aligned = await y();
		// Shorter: the browser goes back to the end of the page.
		await page.evaluate(() => document.getElementById('late-below')!.remove());
		await expect.poll(y).toBeLessThan(aligned);
		await drawn(page);
		release();
		await expect(page.getByText('App 12')).toBeAttached();
		await drawn(page);
		await expect(heading).toBeInViewport();
	});

	test('with unsaved changes, it goes there only once they are discarded', async ({ page, go }) => {
		await go('/settings/crawler');
		const paused = page.locator('[data-field="crawler.paused"]').getByRole('switch');
		await paused.click();
		await expect(page.getByTestId('save-bar')).toContainText('1 unsaved change');
		const search = async () => {
			await open(page, 'secure cookies', 'Secure cookies');
			await expect(page.getByRole('dialog')).toBeVisible();
		};
		await search();
		await page.getByRole('button', { name: 'Keep editing' }).click();
		await expect(page.getByRole('dialog')).toBeHidden();
		await expect(page).toHaveURL(/\/settings\/crawler\?/);
		await search();
		await page.getByRole('button', { name: 'Discard' }).last().click();
		await expect(page).toHaveURL(/\/settings\/security#security-cookies$/);
		const heading = page.getByRole('heading', { name: 'Secure cookies' });
		await expect(heading).toBeFocused();
		await expect(heading).toBeInViewport();
		await expect(page.locator('section', { has: heading })).toHaveCSS('outline-style', 'solid');
	});

	test('a part of the Overview opened from the Overview, and Forward to a part, focus it', async ({
		page,
		go
	}) => {
		await go('/settings');
		await open(page, 'backups', 'Backups');
		await expect(page).toHaveURL(/\/settings#start-backups$/);
		const row = page.locator('#start-backups');
		await expect(row.getByRole('link')).toBeFocused();
		await expect(row).toHaveCSS('outline-style', 'solid');
		// The same one again, from its own address.
		await open(page, 'backups', 'Backups');
		await expect(row.getByRole('link')).toBeFocused();

		await open(page, 'secure cookies', 'Secure cookies');
		const heading = page.getByRole('heading', { name: 'Secure cookies' });
		await expect(heading).toBeFocused();
		await page.goBack();
		await expect(page).toHaveURL(/\/settings#start-backups$/);
		await page.goForward();
		await expect(heading).toBeFocused();
		await expect(heading).toBeInViewport();
	});

	for (const height of [500, 768, 1080])
		test(`the last screen is on screen at the top of the page, ${height} px high`, async ({
			page,
			go
		}) => {
			await page.setViewportSize({ width: 1366, height });
			await go('/settings/crawler');
			const about = page.getByRole('link', { name: 'About', exact: true });
			const list = page.locator('.settings-list');
			const atEnd = () => list.evaluate((el) => (el.scrollTop = el.scrollHeight));
			// Tried again: the list goes to the current screen's item once, as the page settles.
			const reached = async () =>
				expect(async () => {
					await atEnd();
					await expect(about).toBeInViewport({ ratio: 1, timeout: 500 });
				}).toPass({ timeout: 10_000 });
			await reached();
			// Something new above the navigation, as a banner is: its room comes off too.
			await page.evaluate(() => {
				const banner = document.createElement('div');
				banner.style.height = '60px';
				document.querySelector('main')!.before(banner);
			});
			await reached();
			expect(await page.evaluate(() => scrollY)).toBe(0);
		});

	test('a very long search wraps', async ({ page, go }) => {
		await go('/settings');
		await box(page).fill('z'.repeat(400));
		await expect(page.getByRole('link', { name: 'Look in Help' })).toBeVisible();
		const wide = (sel: string) =>
			page.locator(sel).evaluate((el) => el.scrollWidth - el.clientWidth);
		expect(await wide('.settings-list')).toBe(0);
		expect(await wide('html')).toBe(0);
	});
});
