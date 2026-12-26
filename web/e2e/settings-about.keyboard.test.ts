// Settings → About (S-about) against the OpenAPI mock, by keyboard alone, with axe: the screen
// renders the build and the connections, a tab left open across an upgrade is offered a reload,
// Check now runs the signed check, the diagnostics are shown before they are copied, and a server
// that doesn't answer still leaves the page standing.
import { expectNoA11yViolations } from './a11y';
import { index, NOW, system, updates, type System, type Updates } from './support/about';
import { NOTICE_VERSION } from './support/notice';
import { expect as baseExpect, test } from './support/test';
import {
	SettingsBackend,
	type MockLike
} from '../src/lib/features/settings/form/testing/e2e-backend';

const expect = baseExpect.configure({ timeout: 10_000 });

test.describe('keyboard: Settings → About', () => {
	let checks: number;
	let current: System;
	let state: Updates;
	test.beforeEach(async ({ mock }) => {
		new SettingsBackend(index, []).attach(mock as unknown as MockLike);
		const on = mock.on.bind(mock) as (id: string, f: unknown) => unknown;
		checks = 0;
		current = system();
		state = updates();
		on('getSystem', () => ({ status: 200, body: current }));
		on('getUpdates', () => ({ status: 200, body: state }));
		on('checkUpdates', () => {
			checks++;
			state = updates({
				releases: [
					{
						version: '0.5.3',
						date: NOW,
						notes: 'Fixes.',
						notes_url: 'https://github.com/example/lodestar/releases/tag/v0.5.3',
						blocked_by: [],
						eligible: false,
						installs_at: null,
						level: 'fix',
						manual_steps: false,
						migrates: false,
						reindex: false,
						reindex_bytes: 0,
						security: false
					}
				]
			});
			return { status: 200, body: state };
		});
	});

	test('the logo stays visible when illustrations are off', async ({ page, go }) => {
		await go('/settings/about');
		await page.evaluate(() => (document.documentElement.dataset.illustrations = 'false'));
		await expect(page.getByRole('img', { name: 'Lodestar', exact: true })).toBeVisible();
	});

	test('renders the build and what it connects to, and passes axe', async ({ page, go }) => {
		await go('/settings/about');
		await expect(page.getByRole('heading', { level: 2, name: 'Lodestar 0.5.2' })).toBeVisible();
		// The screen's own title, not the one that stands in while it loads: seen, not for screen
		// readers only.
		expect((await page.locator('#about-title').boundingBox())!.height).toBeGreaterThan(20);
		await expect(page.getByRole('heading', { level: 1 })).toHaveCount(1);
		await expect(page.getByRole('link', { name: 'DHT and peers' })).toBeVisible();
		await expect(page.getByText('Not in this version')).toBeVisible();
		await expect(page.getByText('This page is from an older version')).toHaveCount(0);
		await expectNoA11yViolations(page);
	});

	test('the technical details are folded, and open by keyboard or by their link', async ({
		page,
		go,
		kbd
	}) => {
		await go('/settings/about');
		const target = page.getByText('x86_64-unknown-linux-musl');
		await expect(page.getByRole('heading', { name: 'Build details' })).toBeVisible();
		await expect(target).toBeHidden();
		await kbd.tabTo(page.locator('summary', { hasText: 'Build details' }), 100);
		await kbd.press('Enter');
		await expect(target).toBeVisible();
		await expectNoA11yViolations(page);
		await page.goto('/settings/about#about-install');
		await expect(page.getByText('/data', { exact: true })).toBeVisible();
		await expect(page.getByRole('heading', { name: 'This installation' })).toBeFocused();
	});

	test('Report a problem, among the first links, opens the report and moves there', async ({
		page,
		go,
		kbd
	}) => {
		await go('/settings/about');
		await kbd.tabTo(page.getByRole('button', { name: 'Report a problem' }), 80);
		await kbd.press('Enter');
		await expect(
			page.getByText('Nothing is sent unless you submit the issue on GitHub.')
		).toBeVisible();
		const heading = page.getByRole('heading', { name: 'Diagnostics', exact: true });
		await expect(heading).toBeFocused();
		await expect(heading).toBeInViewport();
	});

	test('offers a reload when the server runs another interface build', async ({ page, go }) => {
		current = system({ build: { ...system().build, ui_build_id: 'another-build' } });
		await go('/settings/about');
		await expect(page.getByText('This page is from an older version of Lodestar.')).toBeVisible();
		await expect(page.getByRole('button', { name: 'Reload' })).toBeVisible();
	});

	test('Check now runs the signed check and shows the release', async ({ page, go, kbd }) => {
		await go('/settings/about');
		await kbd.tabTo(page.getByRole('button', { name: 'Check now' }), 80);
		await kbd.press('Enter');
		await expect(page.getByText('Lodestar 0.5.3 is available.')).toBeVisible();
		expect(checks).toBe(1);
	});

	test('shows the diagnostics before anything is copied', async ({ page, go, kbd }) => {
		await go('/settings/about');
		await kbd.tabTo(page.getByRole('button', { name: 'Show diagnostics' }), 80);
		await kbd.press('Enter');
		const block = page.getByTestId('about-diagnostics');
		await expect(block).toContainText('network.port (env)');
		await expect(block).not.toContainText('/data');
		// The one under the diagnostics; the other is among the first links.
		await kbd.tabTo(page.getByRole('button', { name: 'Report a problem' }).last(), 5);
		await kbd.press('Enter');
		await expect(
			page.getByText('Nothing is sent unless you submit the issue on GitHub.')
		).toBeVisible();
		await expectNoA11yViolations(page);
	});

	test('the licence list opens on request', async ({ page, go, kbd }) => {
		await go('/settings/about');
		await kbd.tabTo(page.getByRole('button', { name: 'Show open-source components' }), 100);
		await kbd.press('Enter');
		await expect(page.getByRole('searchbox', { name: 'Search components' })).toBeVisible();
		await expect(page.getByText('Search components', { exact: true })).toBeVisible();
	});

	test('the Legal Notice opens on request, with its version', async ({ page, go, kbd }) => {
		await go('/settings/about');
		await expect(page.getByRole('heading', { name: 'Legal', exact: true })).toBeVisible();
		await kbd.tabTo(page.getByRole('button', { name: 'Show the Legal Notice' }), 100);
		await kbd.press('Enter');
		await expect(page.getByTestId('about-notice-version')).toHaveText(`Version ${NOTICE_VERSION}`);
		await expect(page.getByRole('region', { name: 'Legal Notice' })).toContainText(
			'Who publishes Lodestar'
		);
		await expectNoA11yViolations(page);
	});

	test('keeps the page when the server does not answer', async ({ page, go, mock }) => {
		const on = mock.on.bind(mock) as (id: string, f: unknown) => unknown;
		on('getSystem', () => ({
			status: 500,
			body: { error: { code: 'internal', message: 'down' } }
		}));
		await go('/settings/about');
		await expect(page.getByRole('button', { name: 'Try again' })).toBeVisible();
		await expect(page.getByText('Every node is a new discovery')).toBeVisible();
		await expect(page.getByText(/^Lodestar explores the BitTorrent network/)).toBeVisible();
		await expect(page.getByRole('heading', { level: 1 })).toHaveCount(1);
		await expect(page.locator('main a[target="_blank"]')).toHaveCount(0);
		// It says which interface this is and that the links are missing, instead of guessing them.
		await expect(page.getByText(/the project's links.*this tab is build \S+\.$/)).toBeVisible();
	});
});
