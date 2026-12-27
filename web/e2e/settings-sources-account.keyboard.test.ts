// Settings → Sources (SRC-15c) by keyboard alone, with axe: the Account dialog (approved text,
// write-only credential fields, the server's refusal shown plainly while the gate is closed) and the
// purge dialog's counts before the password. Waits are conditions only. No secret is printed.
import { expectNoA11yViolations } from './a11y';
import { expect as baseExpect, test } from './support/test';
import {
	SettingsBackend,
	type MockLike
} from '../src/lib/features/settings/form/testing/e2e-backend';
import { dht, source } from '../src/lib/features/sources/fixtures';
import type { components } from '../src/lib/api/schema';

type Source = components['schemas']['Source'];
const expect = baseExpect.configure({ timeout: 10_000 });

const SECRET = 'e2e-secret-value-1234';
const PASSWORD = 'e2e-admin-password';
const tracker = source({
	id: 5,
	name: 'Private Tracker',
	kinds: ['importer'],
	consent: 'account',
	needs: 'credentials',
	endpoints: ['https://tracker.example/api'],
	credential_spec: [
		{ name: 'username', kind: 'username', label: 'Username', required: true },
		{ name: 'api_key', kind: 'secret', label: 'API key', required: true }
	]
});

test.describe('keyboard: Sources account and purge', () => {
	let sources: Source[];
	let creds: unknown[];
	let enables: unknown[];
	test.beforeEach(async ({ mock }) => {
		new SettingsBackend().attach(mock as unknown as MockLike);
		sources = [dht, tracker];
		creds = [];
		enables = [];
		const on = mock.on.bind(mock) as (id: string, f: unknown) => unknown;
		on('listSources', () => ({ status: 200, body: { sources } }));
		on(
			'patchSourceCredentials',
			(req: { postDataJSON(): { credentials: object; password?: string; enabled?: boolean } }) => {
				const body = req.postDataJSON();
				creds.push(body);
				// As the server answers: storing a value needs the admin password.
				if (body.password !== PASSWORD)
					return {
						status: body.password ? 401 : 428,
						body: {
							error: { code: body.password ? 'bad_password' : 'confirm_required', message: 'x' }
						}
					};
				sources = sources.map((s) =>
					s.id === 5 ? ({ ...s, credentials: Object.keys(body.credentials) } as Source) : s
				);
				// Stored; then the consent gate refuses to turn it on, saying the values stay stored.
				if (body.enabled)
					return {
						status: 400,
						body: {
							error: {
								code: 'invalid_setting',
								message:
									'this source asks for your consent before it is turned on, so it stays off.',
								reason: 'credentials_saved'
							}
						}
					};
				return { status: 200, body: sources.find((s) => s.id === 5) };
			}
		);
		on('patchSource', (req: { postDataJSON(): unknown }) => {
			enables.push(req.postDataJSON());
			return {
				status: 400,
				body: {
					error: {
						code: 'invalid_setting',
						message: 'this source asks for your consent before it is turned on, so it stays off.'
					}
				}
			};
		});
		on('previewPurge', () => ({
			status: 200,
			body: {
				claims_deleted: 96402,
				kept: 88120,
				plugin: 'x',
				queue_deleted: 0,
				settled: true,
				source_id: 5,
				state_deleted: 0,
				torrents_deleted: 1204331,
				unverified_deleted: 5210,
				unverified_kept: 0
			}
		}));
	});

	test('Account dialog: approved text, write-only fields, the refusal in plain words', async ({
		page,
		go,
		kbd
	}) => {
		await go('/settings/sources');
		const toggle = page.getByRole('switch', { name: 'Use this source: Private Tracker' });
		await kbd.tabTo(toggle, 60);
		await kbd.press('Space');
		const dialog = page.getByRole('dialog', {
			name: 'Private Tracker signs in with your account.'
		});
		await expect(dialog).toBeVisible();
		await expect(dialog).toContainText(
			'Results found only through your account stay on this server'
		);
		const key = dialog.getByLabel('API key');
		await expect(key).toHaveAttribute('type', 'password');
		await expect(key).toHaveValue('');
		await expectNoA11yViolations(page);
		await dialog.getByLabel('Username').focus();
		await page.keyboard.type('me');
		await key.focus();
		await page.keyboard.type(SECRET);
		const password = dialog.getByTestId('consent-password');
		await expect(password).toHaveAttribute('type', 'password');
		await password.focus();
		await page.keyboard.type(PASSWORD);
		await page.keyboard.press('Enter');
		await expect(dialog.getByTestId('consent-problem')).toContainText('stays off');
		await expect(key).toHaveValue('');
		await expect(dialog).not.toContainText(SECRET);
		// One request stores and turns on, under one password check.
		expect(creds).toHaveLength(1);
		expect(creds[0]).toMatchObject({ password: PASSWORD, enabled: true });
		expect(enables).toEqual([]);
		await expect(dialog).toContainText('Your details were saved.');
		await expect(toggle).not.toBeChecked();
		await page.keyboard.press('Escape');
		await expect(dialog).toBeHidden();
		await expect(toggle).toBeFocused();
	});

	test('Settings: another address removes the saved key, and the dialog says so', async ({
		page,
		go,
		kbd,
		mock
	}) => {
		const indexer = source({
			...tracker,
			id: 6,
			name: 'Indexer',
			enabled: true,
			needs: null,
			editable: ['config', 'enabled', 'priority'],
			credentials: ['api_key'],
			config: { url: 'http://old.example' },
			config_schema: {
				type: 'object',
				required: ['url'],
				properties: { url: { type: 'string', title: 'Address' } }
			}
		});
		sources = [dht, indexer];
		const sent: unknown[] = [];
		const on = mock.on.bind(mock) as (id: string, f: unknown) => unknown;
		on('patchSource', (req: { postDataJSON(): unknown }) => {
			sent.push(req.postDataJSON());
			const now = { ...indexer, enabled: false, credentials: [] };
			sources = [dht, now];
			return { status: 200, body: { ...now, credentials_removed: ['api_key'] } };
		});
		await go('/settings/sources');
		const expand = page.getByTestId('source-6-expand');
		await kbd.tabTo(expand, 60);
		await kbd.press('Enter');
		await kbd.tabTo(page.getByTestId('source-6-settings'), 20);
		await kbd.press('Enter');
		const dialog = page.getByRole('dialog', { name: 'Indexer settings' });
		await expect(dialog.getByTestId('cfg-key-note')).toContainText('turns the source off');
		await dialog.getByLabel('Address').fill('http://new.example');
		await dialog.getByTestId('cfg-password').fill(PASSWORD);
		await dialog.getByTestId('cfg-save').focus();
		await page.keyboard.press('Enter');
		await expect(dialog.getByTestId('cfg-removed')).toContainText('the source was turned off');
		await expect(dialog.getByTestId('cfg-password')).toBeHidden();
		await expect(dialog.getByTestId('cfg-cancel')).toBeFocused();
		expect(sent).toEqual([{ config: { url: 'http://new.example' }, password: PASSWORD }]);
		await expectNoA11yViolations(page);
		await page.keyboard.press('Enter');
		await expect(dialog).toBeHidden();
	});

	test('Without a saved address, the Account dialog leads to the settings', async ({
		page,
		go,
		kbd
	}) => {
		sources = [
			dht,
			source({
				...tracker,
				id: 6,
				name: 'Indexer',
				endpoints: [],
				editable: ['config', 'enabled', 'priority'],
				config_schema: {
					type: 'object',
					required: ['url'],
					properties: { url: { type: 'string', title: 'Address' } }
				}
			})
		];
		await go('/settings/sources');
		const toggle = page.getByRole('switch', { name: 'Use this source: Indexer' });
		await kbd.tabTo(toggle, 60);
		await kbd.press('Space');
		const consent = page.getByRole('dialog', { name: 'Indexer signs in with your account.' });
		await expect(consent.getByTestId('consent-no-address')).toBeVisible();
		await expect(consent.getByTestId('consent-confirm')).toBeDisabled();
		await expectNoA11yViolations(page);
		await consent.getByTestId('consent-set-address').focus();
		await page.keyboard.press('Enter');
		const settings = page.getByRole('dialog', { name: 'Indexer settings' });
		await expect(settings.getByLabel('Address')).toBeVisible();
		await expect(consent).toBeHidden();
		// Focus is in the new dialog, and goes back to the page when it closes.
		await expect
			.poll(() => settings.evaluate((d) => d.contains(document.activeElement)))
			.toBe(true);
		await page.keyboard.press('Escape');
		await expect(settings).toBeHidden();
		await expect.poll(() => page.evaluate(() => document.activeElement?.tagName)).not.toBe('BODY');
		expect(creds).toEqual([]);
	});

	test('Purge shows the counts before the password is asked', async ({ page, go, kbd }) => {
		await go('/settings/sources');
		// Purge sits in the row's detail: open it first (X-sources-restructure).
		const expand = page.getByTestId('source-5-expand');
		await kbd.tabTo(expand, 60);
		await kbd.press('Enter');
		await expect(expand).toHaveAttribute('aria-expanded', 'true');
		await kbd.tabTo(page.getByTestId('source-5-purge'), 20);
		await kbd.press('Enter');
		const dialog = page.getByRole('dialog', { name: 'Purge Private Tracker?' });
		await expect(dialog.getByTestId('preview-torrents')).toContainText('1,204,331');
		await expect(dialog.getByTestId('preview-kept')).toContainText('88,120');
		await expect(dialog.getByTestId('purge-password')).toHaveValue('');
		await expect(dialog.getByTestId('purge-cancel')).toBeFocused();
		await expectNoA11yViolations(page);
		await page.keyboard.press('Escape');
		await expect(dialog).toBeHidden();
	});
});
