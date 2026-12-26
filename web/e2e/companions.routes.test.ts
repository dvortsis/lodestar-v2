// Settings → Companions (CMP-9a) against the OpenAPI mock: the list renders what the server says,
// the install confirmation shows the offer and sends nothing on Cancel, only the offer's version
// and SHA-256 on Install, a refusal reads as plain words, and axe finds nothing. Waits are
// conditions only. (Named `.routes.test.ts` so the `core` project picks it up.)
import { expectNoA11yViolations } from './a11y';
import { dialogSettled } from './support/dialog';
import { expect as baseExpect, test } from './support/test';
import {
	SettingsBackend,
	type MockLike
} from '../src/lib/features/settings/form/testing/e2e-backend';
import type { components } from '../src/lib/api/schema';

const expect = baseExpect.configure({ timeout: 10_000 });
type Index = components['schemas']['SettingsIndex'];
type Companion = components['schemas']['Companion'];
type Offer = components['schemas']['InstallOffer'];

const SHA = '0123456789abcdef'.repeat(4);
const index = { sections: [] } as unknown as Index;
const rows: Companion[] = [
	{
		added: null,
		available: '5.0.1',
		credentials: ['webui_password'],
		egress: { from: 'saved', setting: { route: 'direct' } },
		failure: null,
		health: 'healthy',
		id: 'qbittorrent',
		installed: '5.0.0',
		interface: 'follows',
		licence: 'GPL-2.0-or-later',
		login: null,
		sign_in_as: null,
		name: 'qBittorrent',
		opt_in: false,
		refusal: null,
		runs: 'lodestar',
		sandbox: { level: 'full', reason: 'landlock' },
		sandbox_confirmed: 'full',
		held: null,
		templates: ['compose']
	},
	{
		added: null,
		available: null,
		credentials: [],
		egress: null,
		failure: null,
		health: null,
		id: 'prowlarr',
		installed: null,
		interface: null,
		licence: 'GPL-3.0-only',
		login: null,
		sign_in_as: null,
		name: 'Prowlarr',
		opt_in: false,
		refusal: 'native_in_container',
		runs: 'own_container',
		sandbox: null,
		sandbox_confirmed: null,
		held: null,
		templates: []
	}
];
const offer: Offer = {
	id: 'qbittorrent',
	disk_read_only: false,
	licence: 'GPL-2.0-or-later',
	name: 'qBittorrent',
	replaces: '5.0.0',
	sha256: SHA,
	sandbox: { level: 'full', reason: 'landlock' },
	size_bytes: 12_582_912,
	version: '5.0.1'
};

test.describe('Settings → Companions', () => {
	let installs: unknown[];
	test.beforeEach(async ({ mock }) => {
		new SettingsBackend(index, []).attach(mock as unknown as MockLike);
		const on = mock.on.bind(mock) as (id: string, f: unknown) => unknown;
		installs = [];
		on('listCompanions', { companions: rows });
		on('getCompanionInstallOffer', offer);
		on('installCompanion', (request: { postDataJSON(): unknown }) => {
			installs.push(request.postDataJSON());
			return { status: 200, body: { ...rows[0], installed: '5.0.1', available: null } };
		});
	});

	test('lists the companions with a refusal in words, and passes axe', async ({ page, go }) => {
		await go('/settings/companions');
		await expect(page.getByRole('heading', { name: 'qBittorrent' })).toBeVisible();
		await expect(page.getByText(/can't install this program itself/)).toBeVisible();
		await expect(page.getByText('native_in_container')).toHaveCount(0);
		// X-vpn-companions: the row says whether it follows the VPN interface, never by its code.
		await expect(page.getByText('Follows your VPN interface.')).toBeVisible();
		await expect(page.getByText(/^follows$/)).toHaveCount(0);
		await expectNoA11yViolations(page);
	});

	test('an added address says whether it answers, and can be removed', async ({
		page,
		go,
		mock
	}) => {
		const on = mock.on.bind(mock) as (id: string, f: unknown) => unknown;
		const none = { ...rows[1]!, id: 'qbittorrent', name: 'qBittorrent' };
		const at = {
			...none,
			runs: 'yours',
			added: { address: 'http://192.168.1.5:8080', confirmed: false, seen: 'no_answer' }
		};
		on('listCompanions', { companions: [at] });
		on('getCompanion', none);
		let forgotten = 0;
		on('forgetCompanion', () => {
			forgotten += 1;
			return {
				status: 200,
				body: { credential_in_use: false, deleted: [], id: 'qbittorrent' }
			};
		});
		await go('/settings/companions');
		const row = page.locator('[data-companion="qbittorrent"]');
		await expect(row.locator('[data-added-address]')).toHaveText('http://192.168.1.5:8080');
		await expect(row.getByText(/can't reach it there/)).toBeVisible();
		await expectNoA11yViolations(page);
		await row.getByRole('button', { name: 'Remove address' }).click();
		const dialog = page.getByRole('dialog');
		await dialogSettled(page);
		await expectNoA11yViolations(page);
		await dialog.getByRole('button', { name: 'Remove address' }).click();
		await expect(row.getByText('Address removed.')).toBeVisible();
		await expect(row.locator('[data-added]')).toHaveCount(0);
		expect(forgotten).toBe(1);
	});

	test('Cancel sends nothing; Install sends only the offer', async ({ page, go }) => {
		await go('/settings/companions');
		await page.getByRole('button', { name: 'Update' }).click();
		await dialogSettled(page);
		const dialog = page.getByRole('dialog');
		await expect(dialog).toContainText(SHA);
		await expect(dialog).toContainText('GPL-2.0-or-later');
		await expectNoA11yViolations(page);
		await dialog.getByRole('button', { name: 'Cancel' }).click();
		await expect(dialog).toHaveCount(0);
		expect(installs).toEqual([]);
		await page.getByRole('button', { name: 'Update' }).click();
		await dialogSettled(page);
		await page.getByRole('dialog').getByRole('button', { name: 'Update' }).click();
		await expect.poll(() => installs.length).toBe(1);
		expect(installs[0]).toEqual({ version: '5.0.1', sha256: SHA });
	});

	// X-cmp-first-start: an install whose first start failed is undone; the dialog, then the row, say
	// how far it got, and its log can still be read.
	test('a first start that failed says why, and its log stays', async ({ page, go, mock }) => {
		const on = mock.on.bind(mock) as (id: string, f: unknown) => unknown;
		const fresh: Companion = {
			...rows[0]!,
			installed: null,
			health: null,
			sandbox_confirmed: null
		};
		const failure = { code: 'start_ended', file: null, setting: null };
		on('listCompanions', { companions: [fresh, rows[1]] });
		on('getCompanionInstallOffer', { ...offer, replaces: null });
		on('installCompanion', () => ({
			status: 409,
			body: { error: { code: 'start_ended', message: 'raw text' } }
		}));
		on('getCompanion', { ...fresh, failure });
		on('getCompanionLogs', { lines: ['no such library'] });
		await go('/settings/companions');
		const row = page.locator('[data-companion="qbittorrent"]');
		await expect(row.getByRole('button', { name: 'Set up' })).toBeVisible();
		await expect(row.getByRole('button', { name: 'Logs' })).toHaveCount(0);
		await row.getByRole('button', { name: 'Set up' }).click();
		await dialogSettled(page);
		const dialog = page.getByRole('dialog');
		await dialog.getByLabel('Downloads folder').fill('/srv/downloads');
		await dialog.getByRole('button', { name: 'Install' }).click();
		await expect(dialog).toContainText('It started, then stopped by itself.');
		await dialog.getByRole('button', { name: 'Cancel' }).click();
		await expect(dialog).toHaveCount(0);
		await expect(row).toContainText("qBittorrent didn't start");
		await row.getByRole('button', { name: 'Logs' }).click();
		await expect(row).toContainText('no such library');
		await expect(page.getByText('raw text')).toHaveCount(0);
		await expectNoA11yViolations(page);
	});

	// X-checksum-wrap: the checksum wraps 32+32 or not at all, and copies as the 64 characters. Each
	// character's line comes from a one-character Range's box, so the check reads real line boxes.
	for (const [width, height] of [
		[1366, 900],
		[390, 844]
	] as const) {
		test(`the checksum wraps evenly and copies whole at ${width} px`, async ({
			page,
			context,
			go
		}) => {
			await page.setViewportSize({ width, height });
			await context.grantPermissions(['clipboard-read', 'clipboard-write']);
			await go('/settings/companions');
			await page.getByRole('button', { name: 'Update' }).click();
			await dialogSettled(page);
			const sha = page.locator('[data-offer-sha]');
			await expect(sha).toBeVisible();
			const lines = () =>
				sha.evaluate((dd) => {
					const tops: number[] = [];
					for (const node of Array.from(dd.childNodes)) {
						if (node.nodeType !== Node.TEXT_NODE) continue;
						const text = node.textContent ?? '';
						for (let i = 0; i < text.length; i++) {
							if (/\s/.test(text[i]!)) continue;
							const range = document.createRange();
							range.setStart(node, i);
							range.setEnd(node, i + 1);
							tops.push(Math.round(range.getBoundingClientRect().top));
						}
					}
					const counts = new Map<number, number>();
					for (const top of tops) counts.set(top, (counts.get(top) ?? 0) + 1);
					return [...counts.entries()].sort((a, b) => a[0] - b[0]).map(([, n]) => n);
				});
			await expect.poll(async () => JSON.stringify(await lines())).toMatch(/^\[(64|32,32)\]$/);
			test
				.info()
				.annotations.push({ type: 'checksum lines', description: JSON.stringify(await lines()) });
			// Nothing sticks out of the dialog sideways.
			expect(await sha.evaluate((dd) => dd.scrollWidth <= dd.clientWidth)).toBe(true);
			expect(await page.getByRole('dialog').evaluate((d) => d.scrollWidth <= d.clientWidth)).toBe(
				true
			);
			const selected = await sha.evaluate((dd) => {
				const range = document.createRange();
				range.selectNodeContents(dd);
				const selection = window.getSelection()!;
				selection.removeAllRanges();
				selection.addRange(range);
				return selection.toString();
			});
			expect(selected).toBe(SHA);
			// Headless Chromium shares one clipboard across a worker's contexts: clear it first, so an
			// earlier test's copy can't pass this read.
			await page.evaluate(() => navigator.clipboard.writeText(''));
			await page.keyboard.press('ControlOrMeta+c');
			await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe(SHA);
		});
	}

	test("whom Prowlarr's login is asked of: said plainly, and fewer only with a password", async ({
		page,
		mock,
		go
	}) => {
		const on = mock.on.bind(mock) as (id: string, f: unknown) => unknown;
		const prowlarr = (ask: 'always' | 'not_local'): Companion => ({
			...rows[1]!,
			health: 'healthy',
			installed: '1.28.2',
			login: { ask, changed: null, user: 'lodestar' },
			sign_in_as: 'lodestar',
			refusal: null,
			runs: 'lodestar'
		});
		let now = prowlarr('always');
		let saved: unknown;
		on('listCompanions', () => ({ status: 200, body: { companions: [rows[0], now] } }));
		on('getCompanion', () => ({ status: 200, body: now }));
		on('setCompanionLogin', (request: { postDataJSON(): unknown }) => {
			saved = request.postDataJSON();
			now = prowlarr('not_local');
			return { status: 200, body: { applied: true, ask: 'not_local', id: 'prowlarr' } };
		});
		await go('/settings/companions');
		const row = page.locator('[data-companion="prowlarr"]');
		await row.getByRole('button', { name: 'Login setting' }).click();
		await expect(row.getByRole('radio', { name: 'Always (recommended)' })).toBeChecked();
		await row.getByRole('radio', { name: 'Not for local addresses' }).check();
		await expect(row.getByText('keep Always')).toBeVisible();
		await expectNoA11yViolations(page);
		if (process.env.SHOT) await row.screenshot({ path: `${process.env.SHOT}/ask-1.png` });
		await row.getByRole('button', { name: 'Save' }).click();
		await expect(page.getByTestId('password-dialog-input')).toBeVisible();
		expect(saved).toBeUndefined();
		if (process.env.SHOT) await page.screenshot({ path: `${process.env.SHOT}/ask-2.png` });
		await page.getByTestId('password-dialog-input').fill('a password');
		await page.getByTestId('password-dialog-confirm').click();
		await expect(row.getByText('Saved. Prowlarr does so now.')).toBeVisible();
		expect(saved).toEqual({ ask: 'not_local', password: 'a password' });
		if (process.env.SHOT) await row.screenshot({ path: `${process.env.SHOT}/ask-3.png` });
	});
});
