// Integrations, Notifications and Insights & digest (S-settings-2b) on the form engine, against an
// in-memory `/settings` API: tests with the values on screen, secrets, the Privacy dialog and
// Clear usage data.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor, within } from '@testing-library/svelte';
import { initLocale } from '$lib/i18n/locale.svelte';
import { dismissAll } from '../form/dialogs';
import { fakeServer } from '../form/testing/fake-server';
import { spec, sv, values } from '../form/testing/values';
import type { FieldSpec } from '../form/types';
import { screens } from './screen';

const index = vi.hoisted(() => ({ specs: [] as unknown[] }));
vi.mock('../form/schema', async (actual) => ({
	...(await actual<typeof import('../form/schema')>()),
	loadSettingsIndex: () =>
		Promise.resolve({
			fieldsOf: (sections: string[]) =>
				(index.specs as FieldSpec[]).filter((s) => sections.includes(s.section))
		})
}));
vi.mock('$app/navigation', () => ({ beforeNavigate: () => {}, goto: vi.fn() }));

const until = (check: () => void) => waitFor(check, { timeout: 10_000 });
vi.setConfig({ testTimeout: 30_000 });

const SPECS: FieldSpec[] = [
	spec('integrations.clients', { kind: 'unknown', group: 'download_clients', order: 0 }),
	spec('integrations.default_client', { group: 'download_clients', order: 1 }),
	spec('integrations.torznab_url', { group: 'torznab', order: 2, format: 'url' }),
	spec('integrations.torznab_api_key', { group: 'torznab', order: 3, writeOnly: true }),
	spec('notifications.ntfy_url', { group: 'ntfy', order: 0, writeOnly: true }),
	spec('notifications.ntfy_priority', { kind: 'integer', group: 'ntfy', order: 2, advanced: true }),
	spec('notifications.discord_url', { group: 'discord', order: 4, writeOnly: true }),
	spec('notifications.webhook_url', { group: 'webhook', order: 13, writeOnly: true }),
	spec('notifications.webhook_secret', {
		group: 'webhook',
		order: 14,
		writeOnly: true,
		readOnly: true
	}),
	spec('notifications.email_host', { group: 'email', order: 5 }),
	spec('notifications.email_from', { group: 'email', order: 10 }),
	spec('notifications.email_to', { kind: 'string-list', group: 'email', order: 11 }),
	spec('notifications.route_alerts', { kind: 'unknown', group: 'routing', order: 15 }),
	spec('notifications.route_health', { kind: 'unknown', group: 'routing', order: 17 }),
	spec('insights.digest', { kind: 'enum', enum: ['off', 'daily', 'weekly'], group: 'digest' }),
	spec('insights.digest_channels', { kind: 'unknown', group: 'digest', order: 3 }),
	spec('insights.query_logging', { kind: 'boolean', group: 'usage', order: 4, danger: 'privacy' }),
	spec('insights.query_retention_days', {
		kind: 'integer',
		minimum: 1,
		maximum: 30,
		group: 'usage',
		order: 5
	})
];

const HOME = {
	id: 'home',
	name: 'Home',
	kind: 'qbittorrent',
	url: 'http://192.168.1.5:8080/',
	username: 'admin',
	category: '',
	save_path: '',
	paused: false
};
const OK = { status: 200, body: { ok: true, error: null, version: 'v4.6.3', api_version: null } };

let server: ReturnType<typeof fakeServer>;

const NOTIFY = {
	ntfy_url: sv(null),
	ntfy_priority: sv(0),
	discord_url: sv(null),
	webhook_url: sv(null),
	webhook_secret: sv(null),
	email_host: sv(''),
	email_from: sv(''),
	email_to: sv([]),
	route_alerts: sv([]),
	route_health: sv([])
};
const INSIGHTS = values('insights', 1, {
	digest: sv('off'),
	digest_channels: sv([]),
	query_logging: sv(false),
	query_retention_days: sv(30)
});

beforeEach(() => {
	sessionStorage.clear();
	vi.spyOn(console, 'warn').mockImplementation(() => {});
	index.specs = SPECS;
	server = fakeServer([
		values('integrations', 3, {
			clients: sv([HOME], 'db', { secrets_set: ['home.password'] }),
			default_client: sv(''),
			torznab_url: sv('http://prowlarr.lan/1/api', 'db'),
			torznab_api_key: sv(null)
		}),
		values('notifications', 1, NOTIFY),
		INSIGHTS
	]);
	vi.stubGlobal('fetch', server.fetch);
});
afterEach(() => {
	dismissAll();
	vi.unstubAllGlobals();
	initLocale('en');
});

async function open(id: string) {
	const Screen = (await screens.find((s) => s.id === id)!.load!()).default;
	render(Screen);
}
const type = (el: HTMLElement, value: string) => fireEvent.input(el, { target: { value } });
const posted = (path: string) => server.requests('POST', path).map((c) => c.body);
const patched = () => server.requests('PATCH', '/settings').map((c) => c.body);
/** The saved client on a public address over http, saved before Lodestar asked about it. */
function seedboxSavedBefore() {
	server = fakeServer([
		values('integrations', 3, {
			clients: sv([{ ...HOME, url: 'http://seedbox.example:8080/' }], 'db', {
				secrets_set: ['home.password']
			}),
			default_client: sv(''),
			torznab_url: sv('', 'db'),
			torznab_api_key: sv(null)
		})
	]);
	vi.stubGlobal('fetch', server.fetch);
}
/** The dialog `ask()` mounted on the page. */
const dialog = () => screen.findByRole('dialog', {}, { timeout: 10_000 });

describe('Integrations', () => {
	it('tests a client with the values on screen, and never sends its saved password', async () => {
		server.next('POST /settings/test', OK);
		await open('integrations');
		const entry = await screen.findByRole('group', { name: 'Home' });
		await type(within(entry).getByLabelText('Address'), 'http://10.0.0.2:8080/');
		await fireEvent.click(within(entry).getByRole('button', { name: 'Test connection to Home' }));
		await until(() =>
			expect(entry.querySelector('[data-testid="test-result"]')?.textContent?.trim()).toBe(
				'Connected. Version v4.6.3.'
			)
		);
		expect(posted('/settings/test')).toEqual([
			{
				kind: 'download_client',
				client: 'qbittorrent',
				url: 'http://10.0.0.2:8080/',
				username: 'admin',
				id: 'home',
				// Moved to another server: plain http starts refused there.
				allow_plain_http: false
			}
		]);
	});

	it('sends a password typed for the test, and says why a test failed as plain text', async () => {
		server.next('POST /settings/test', {
			status: 200,
			body: {
				ok: false,
				version: null,
				api_version: null,
				error: { code: 'bad_credentials', message: '<b>Refused</b>: wrong password' }
			}
		});
		await open('integrations');
		const entry = await screen.findByRole('group', { name: 'Home' });
		await type(within(entry).getByLabelText('New password'), 'hunter2');
		await fireEvent.click(within(entry).getByRole('button', { name: 'Test connection to Home' }));
		const result = () => entry.querySelector('[data-testid="test-result"]')!;
		await until(() => expect(result().textContent).toContain('wrong password'));
		// Text, not markup.
		expect(result().textContent).toBe('<b>Refused</b>: wrong password');
		expect(result().querySelector('b')).toBeNull();
		expect(posted('/settings/test')[0]).toMatchObject({ password: 'hunter2', id: 'home' });
	});

	it('shows a server error as text', async () => {
		server.next('POST /settings/test', server.err(502, 'bad_gateway'));
		await open('integrations');
		const entry = await screen.findByRole('group', { name: 'Home' });
		await fireEvent.click(within(entry).getByRole('button', { name: 'Test connection to Home' }));
		await until(() =>
			expect(entry.querySelector('[data-testid="test-result"]')?.textContent).toBe(
				'msg bad_gateway'
			)
		);
	});

	it('tests Torznab on the typed key, and without one uses the saved key', async () => {
		server.next('POST /settings/test', OK, OK);
		await open('integrations');
		const test = await screen.findByRole('button', { name: 'Test connection to Torznab' });
		await fireEvent.click(test);
		await until(() => expect(posted('/settings/test')).toHaveLength(1));
		expect(posted('/settings/test')[0]).toEqual({
			kind: 'torznab',
			url: 'http://prowlarr.lan/1/api'
		});
		const key = within(screen.getByRole('region', { name: 'Torznab' }));
		await fireEvent.click(await key.findByRole('button', { name: 'Add' }));
		await type(await key.findByLabelText('New value for Torznab API key'), 'k-123');
		await fireEvent.click(test);
		await until(() => expect(posted('/settings/test')).toHaveLength(2));
		expect(posted('/settings/test')[1]).toEqual({
			kind: 'torznab',
			url: 'http://prowlarr.lan/1/api',
			api_key: 'k-123'
		});
	});

	it('saves the list without the password of a client left alone', async () => {
		await open('integrations');
		const entry = await screen.findByRole('group', { name: 'Home' });
		await type(within(entry).getByLabelText('Category'), 'lodestar');
		await fireEvent.click(await screen.findByRole('button', { name: 'Save changes' }));
		await until(() => expect(patched()).toHaveLength(1));
		const sent = patched()[0] as { integrations: { clients: Record<string, unknown>[] } };
		expect(sent.integrations.clients).toEqual([{ ...HOME, category: 'lodestar' }]);
		expect(sent.integrations.clients[0]).not.toHaveProperty('password');
		// A password is never staged: no draft holds one either.
		expect(JSON.stringify({ ...sessionStorage })).not.toContain('password');
	});

	it('removes a password with its own confirmed request, apart from Save', async () => {
		await open('integrations');
		const entry = await screen.findByRole('group', { name: 'Home' });
		await type(within(entry).getByLabelText('Category'), 'staged');
		await until(() =>
			expect(within(entry).getByTestId('client-password-status').textContent).toContain('Set')
		);
		await fireEvent.click(within(entry).getByRole('button', { name: 'Remove password of Home' }));
		const confirm = await dialog();
		expect(patched()).toHaveLength(0);
		await fireEvent.click(within(confirm).getByRole('button', { name: 'Remove' }));
		await until(() => expect(patched()).toHaveLength(1));
		// The server's list as it is saved, not the staged edit; the password is "".
		expect(patched()[0]).toEqual({
			integrations: { if_revision: 3, clients: [{ ...HOME, password: '' }] }
		});
	});

	it('keeps the password when removing it is cancelled', async () => {
		await open('integrations');
		const entry = await screen.findByRole('group', { name: 'Home' });
		await fireEvent.click(
			await within(entry).findByRole('button', { name: 'Remove password of Home' })
		);
		const confirm = await dialog();
		await fireEvent.click(within(confirm).getByRole('button', { name: 'Cancel' }));
		await until(() => expect(screen.queryByRole('dialog')).toBeNull());
		expect(patched()).toHaveLength(0);
		expect(within(entry).getByTestId('client-password-status').textContent).toContain('Set');
	});

	it('saves a new password on its own, for a saved client only', async () => {
		await open('integrations');
		const entry = await screen.findByRole('group', { name: 'Home' });
		await type(within(entry).getByLabelText('New password'), 's3cret');
		await fireEvent.click(within(entry).getByRole('button', { name: 'Save password for Home' }));
		await until(() => expect(patched()).toHaveLength(1));
		expect(patched()[0]).toEqual({
			integrations: { if_revision: 3, clients: [{ ...HOME, password: 's3cret' }] }
		});
		await until(() =>
			expect((within(entry).getByLabelText('New password') as HTMLInputElement).value).toBe('')
		);
	});

	it('keeps the password for the saved address: editing the address waits for Save', async () => {
		await open('integrations');
		const entry = await screen.findByRole('group', { name: 'Home' });
		await type(within(entry).getByLabelText('New password'), 'pw-for-b');
		const save = within(entry).getByRole('button', { name: 'Save password for Home' });
		await until(() => expect(save).toHaveProperty('disabled', false));
		await type(within(entry).getByLabelText('Address'), 'http://other.lan:8080/');
		await until(() => expect(save).toHaveProperty('disabled', true));
		expect(within(entry).getByText(/Save your changes first/)).toBeTruthy();
		expect(patched()).toHaveLength(0);
	});

	it('says on the address that changing it clears a saved password', async () => {
		server.change('integrations', {
			clients: sv([HOME, { ...HOME, id: 'work', name: 'Work' }], 'db', {
				secrets_set: ['home.password']
			})
		});
		await open('integrations');
		const home = await screen.findByRole('group', { name: 'Home' });
		const work = screen.getByRole('group', { name: 'Work' });
		const clears = /Changing it clears the saved password/;
		await until(() => expect(within(home).getByText(clears)).toBeTruthy());
		expect(within(work).queryByText(clears)).toBeNull();
		expect(within(work).getByText(/Where the client’s web interface is/)).toBeTruthy();
	});

	it('keeps focus on a move button of the client that moved', async () => {
		server.change('integrations', {
			clients: sv([HOME, { ...HOME, id: 'work', name: 'Work' }], 'db', {
				secrets_set: ['home.password']
			})
		});
		await open('integrations');
		const home = await screen.findByRole('group', { name: 'Home' });
		const down = within(home).getByRole('button', { name: 'Move Home down' });
		down.focus();
		await fireEvent.click(down);
		// Home is last now, so Down is disabled and focus goes to its Up.
		await until(() =>
			expect(document.activeElement).toBe(
				within(screen.getByRole('group', { name: 'Home' })).getByRole('button', {
					name: 'Move Home up'
				})
			)
		);
	});

	it('says the password state is unknown when it could not be checked', async () => {
		// The form's own load comes first; the cards' check for set passwords is the second request.
		server.next(
			'GET /settings/integrations',
			() => ({
				status: 200,
				body: structuredClone(server.sections.get('integrations'))
			}),
			server.err(500, 'internal')
		);
		await open('integrations');
		const entry = await screen.findByRole('group', { name: 'Home' });
		await until(() =>
			expect(within(entry).getByTestId('client-password-status').textContent).toContain(
				'Couldn’t check'
			)
		);
		expect(within(entry).queryByRole('button', { name: 'Remove password of Home' })).toBeNull();
	});

	it('does not reuse the id of a removed client that is still saved', async () => {
		server.change('integrations', {
			clients: sv([{ ...HOME, id: 'client-1' }], 'db', { secrets_set: ['client-1.password'] })
		});
		await open('integrations');
		const entry = await screen.findByRole('group', { name: 'Home' });
		await fireEvent.click(within(entry).getByRole('button', { name: 'Remove client Home' }));
		await fireEvent.click(await screen.findByRole('button', { name: 'Add a download client' }));
		const added = await screen.findByTestId('client-entry');
		expect(added.getAttribute('data-client')).not.toBe('client-1');
	});

	it('needs no plain-http choice for a client saved on the local network', async () => {
		await open('integrations');
		const entry = await screen.findByRole('group', { name: 'Home' });
		expect(within(entry).getByTestId('client-plain-http')).toBeTruthy();
		expect(within(entry).queryByTestId('client-plain-http-warning')).toBeNull();
	});

	it('asks a client saved before about plain http, and saves the choice', async () => {
		seedboxSavedBefore();
		await open('integrations');
		const entry = await screen.findByRole('group', { name: 'Home' });
		expect(within(entry).getByTestId('client-plain-http-warning').textContent).toContain(
			'saved before Lodestar asked about plain http'
		);
		const box = within(entry).getByRole('checkbox', {
			name: 'Allow sending the password over plain http'
		});
		expect(box).toHaveProperty('checked', false);
		await fireEvent.click(box);
		await until(() => expect(within(entry).queryByTestId('client-plain-http-warning')).toBeNull());
		await fireEvent.click(await screen.findByRole('button', { name: 'Save changes' }));
		await until(() => expect(patched()).toHaveLength(1));
		const sent = patched()[0] as { integrations: { clients: Record<string, unknown>[] } };
		expect(sent.integrations.clients[0]).toMatchObject({ id: 'home', allow_plain_http: true });
	});

	it('keeps refusing plain http for a client saved before, and tests with that choice', async () => {
		seedboxSavedBefore();
		server.next('POST /settings/test', OK);
		await open('integrations');
		const entry = await screen.findByRole('group', { name: 'Home' });
		await fireEvent.click(
			await within(entry).findByRole('button', { name: 'Keep refusing plain http' })
		);
		await until(() => expect(within(entry).queryByTestId('client-plain-http-warning')).toBeNull());
		await fireEvent.click(within(entry).getByRole('button', { name: 'Test connection to Home' }));
		await until(() => expect(posted('/settings/test')).toHaveLength(1));
		expect(posted('/settings/test')[0]).toMatchObject({ allow_plain_http: false });
	});

	it('refuses plain http again when a client moves to another server', async () => {
		server.next('POST /settings/test', OK);
		await open('integrations');
		const entry = await screen.findByRole('group', { name: 'Home' });
		const box = () =>
			within(entry).getByRole('checkbox', { name: 'Allow sending the password over plain http' });
		await fireEvent.click(box());
		await until(() => expect(box()).toHaveProperty('checked', true));
		await type(within(entry).getByLabelText('Address'), 'http://seedbox.example:8080/');
		await until(() => expect(box()).toHaveProperty('checked', false));
		// The moved client is refused, with no warning left over from the saved one.
		expect(within(entry).queryByTestId('client-plain-http-warning')).toBeNull();
		await fireEvent.click(within(entry).getByRole('button', { name: 'Test connection to Home' }));
		await until(() => expect(posted('/settings/test')).toHaveLength(1));
		expect(posted('/settings/test')[0]).toMatchObject({ allow_plain_http: false });
		await fireEvent.click(await screen.findByRole('button', { name: 'Save changes' }));
		await until(() => expect(patched()).toHaveLength(1));
		const sent = patched()[0] as { integrations: { clients: Record<string, unknown>[] } };
		expect(sent.integrations.clients[0]).toMatchObject({ allow_plain_http: false });
	});

	it('offers the plain-http choice only for an http address', async () => {
		await open('integrations');
		const entry = await screen.findByRole('group', { name: 'Home' });
		await type(within(entry).getByLabelText('Address'), 'https://seedbox.example/');
		await until(() => expect(within(entry).queryByTestId('client-plain-http')).toBeNull());
	});

	it('starts a new client refusing plain http, with no warning', async () => {
		await open('integrations');
		await fireEvent.click(await screen.findByRole('button', { name: 'Add a download client' }));
		const entry = await screen.findByRole('group', { name: 'Client 2' });
		await type(within(entry).getByLabelText('Address'), 'http://seedbox.example:8080/');
		await until(() => expect(within(entry).getByTestId('client-plain-http')).toBeTruthy());
		expect(within(entry).queryByTestId('client-plain-http-warning')).toBeNull();
		expect(
			within(entry).getByRole('checkbox', { name: 'Allow sending the password over plain http' })
		).toHaveProperty('checked', false);
	});

	it('says when a test sent the password over plain http', async () => {
		server.next('POST /settings/test', {
			status: 200,
			body: { ...OK.body, warning: 'plain_http_public' }
		});
		await open('integrations');
		const entry = await screen.findByRole('group', { name: 'Home' });
		await fireEvent.click(within(entry).getByRole('button', { name: 'Test connection to Home' }));
		await until(() =>
			expect(entry.querySelector('[data-testid="test-result"]')?.textContent).toContain(
				'went over plain http to a public address'
			)
		);
	});

	it('adds a client whose password waits for it to be saved', async () => {
		await open('integrations');
		await fireEvent.click(await screen.findByRole('button', { name: 'Add a download client' }));
		const entry = await screen.findByRole('group', { name: 'Client 2' });
		expect(
			within(entry).getByRole('button', { name: 'Save password for Client 2' })
		).toHaveProperty('disabled', true);
		expect(within(entry).getByText(/Save the client first/)).toBeTruthy();
	});
});

describe('listener approval (S6-18b)', () => {
	const MEDIA = { port: 8080, kind: 'account', id: '1001', name: 'media' };
	const untrusted = (listener?: Record<string, unknown>) => ({
		status: 200,
		body: {
			ok: false,
			version: null,
			api_version: null,
			error: { code: 'listener_untrusted', message: 'Another account is listening.' },
			...(listener ? { listener } : {})
		}
	});

	beforeEach(async () => {
		const { approvals } = await import('./listeners.svelte');
		approvals.reset();
	});

	async function testHome() {
		await open('integrations');
		const entry = await screen.findByRole('group', { name: 'Home' });
		await fireEvent.click(within(entry).getByRole('button', { name: 'Test connection to Home' }));
		return entry;
	}

	it('names the listener, and approves it with the tick and the password', async () => {
		server.next('POST /settings/test', untrusted(MEDIA), OK);
		server.next('POST /settings/listener/approve', { status: 200, body: MEDIA });
		await testHome();
		const panel = await screen.findByTestId('listener-approval');
		expect(panel.textContent).toContain(
			'Another account on this computer, media, is listening on port 8080.'
		);
		const approve = within(panel).getByRole('button', { name: 'Approve and test again' });
		expect(approve).toHaveProperty('disabled', true);
		await fireEvent.click(
			within(panel).getByRole('checkbox', { name: 'I run this app under media' })
		);
		expect(approve).toHaveProperty('disabled', true);
		await type(within(panel).getByLabelText('Your Lodestar password'), 'correct horse');
		await until(() => expect(approve).toHaveProperty('disabled', false));
		await fireEvent.click(approve);
		await until(() => expect(posted('/settings/listener/approve')).toHaveLength(1));
		expect(posted('/settings/listener/approve')[0]).toEqual({
			port: 8080,
			listener_id: '1001',
			password: 'correct horse'
		});
		// Tested again, and the approval shows beside the test.
		await until(() => expect(posted('/settings/test')).toHaveLength(2));
		await until(() => expect(screen.queryByTestId('listener-approval')).toBeNull());
		const line = await screen.findByTestId('listener-approved');
		expect(line.textContent).toContain('Approved: media on port 8080');
		// The step went with its button: focus is on the approval it made, which is announced.
		const status = within(line).getByRole('status');
		await until(() => expect(document.activeElement).toBe(status));
	});

	it('starts the step clear for another listener', async () => {
		server.next(
			'POST /settings/test',
			untrusted(MEDIA),
			untrusted({ ...MEDIA, id: '1002', name: 'other' })
		);
		const entry = await testHome();
		const panel = await screen.findByTestId('listener-approval');
		await fireEvent.click(
			within(panel).getByRole('checkbox', { name: 'I run this app under media' })
		);
		await fireEvent.click(within(entry).getByRole('button', { name: 'Test connection to Home' }));
		const next = await screen.findByRole('checkbox', { name: 'I run this app under other' });
		expect(next).toHaveProperty('checked', false);
		expect(screen.queryByRole('checkbox', { name: 'I run this app under media' })).toBeNull();
	});

	it('offers the step for the Torznab endpoint too', async () => {
		server.next('POST /settings/test', untrusted({ ...MEDIA, port: 80 }));
		await open('integrations');
		const torznab = within(await screen.findByRole('region', { name: 'Torznab' }));
		await fireEvent.click(
			await torznab.findByRole('button', { name: 'Test connection to Torznab' })
		);
		const panel = await torznab.findByTestId('listener-approval');
		expect(panel.textContent).toContain('is listening on port 80.');
		expect(posted('/settings/test')[0]).toMatchObject({ kind: 'torznab' });
	});

	it('names a program with its process, start and session', async () => {
		server.next(
			'POST /settings/test',
			untrusted({
				port: 8080,
				kind: 'program',
				id: '40:7:1:C:\\ProgramData\\Prowlarr\\bin\\Prowlarr.exe',
				name: 'C:\\ProgramData\\Prowlarr\\bin\\Prowlarr.exe',
				pid: 40,
				started: '2026-12-16T09:45:38Z',
				session: 1
			})
		);
		await testHome();
		const panel = await screen.findByTestId('listener-approval');
		expect(panel.textContent).toContain(
			'Prowlarr.exe (process 40, started 2026-12-16 09:45:38 UTC, session 1)'
		);
		expect(panel.textContent).toContain('until that program restarts');
		expect(
			within(panel).getByRole('checkbox', { name: /I checked .*Prowlarr\.exe in Task Manager/ })
		).toBeTruthy();
	});

	it('says when the listener changed, and approves nothing', async () => {
		server.next('POST /settings/test', untrusted(MEDIA));
		server.next('POST /settings/listener/approve', {
			status: 409,
			body: { error: { code: 'listener_changed', message: 'msg' } }
		});
		await testHome();
		const panel = await screen.findByTestId('listener-approval');
		await fireEvent.click(
			within(panel).getByRole('checkbox', { name: 'I run this app under media' })
		);
		await type(within(panel).getByLabelText('Your Lodestar password'), 'pw');
		await fireEvent.click(within(panel).getByRole('button', { name: 'Approve and test again' }));
		await until(() =>
			expect(panel.textContent).toContain('The app listening on this port has changed.')
		);
		expect(posted('/settings/test')).toHaveLength(1);
		expect(screen.queryByTestId('listener-approved')).toBeNull();
	});

	it('offers no approval without a named listener, and guides an unverified one', async () => {
		server.next('POST /settings/test', untrusted(), {
			status: 200,
			body: {
				ok: false,
				version: null,
				api_version: null,
				error: { code: 'listener_unverified', message: 'msg listener_unverified' }
			}
		});
		const entry = await testHome();
		await until(() => expect(posted('/settings/test')).toHaveLength(1));
		await until(() =>
			expect(entry.querySelector('[data-testid="test-result"]')?.textContent).toContain(
				'Another account is listening.'
			)
		);
		expect(screen.queryByTestId('listener-approval')).toBeNull();
		await fireEvent.click(within(entry).getByRole('button', { name: 'Test connection to Home' }));
		await until(() =>
			expect(entry.querySelector('[data-testid="test-result"]')?.textContent).toContain(
				"enter the container's own address on its network"
			)
		);
		expect(screen.queryByTestId('listener-approval')).toBeNull();
	});

	it('shows the approval in force for the address, and takes it back', async () => {
		server.next('GET /settings/listeners', { status: 200, body: { approvals: [MEDIA] } });
		server.next('DELETE /settings/listener/8080', { status: 204, body: null });
		await open('integrations');
		const line = await screen.findByTestId('listener-approved');
		expect(line.textContent).toContain('Approved: media on port 8080');
		// Torznab's address is on another port: nothing there.
		const torznab = await screen.findByRole('region', { name: 'Torznab' });
		expect(within(torznab).queryByTestId('listener-approved')).toBeNull();
		await fireEvent.click(within(line).getByRole('button', { name: 'Remove approval' }));
		await until(() => expect(server.requests('DELETE', '/settings/listener/8080')).toHaveLength(1));
		await until(() => expect(screen.queryByTestId('listener-approved')).toBeNull());
	});
});

describe('Notifications', () => {
	it('sends a test with the values on screen, and says what failed', async () => {
		server.next(
			'POST /settings/test',
			{
				status: 200,
				body: {
					ok: false,
					version: null,
					api_version: null,
					error: { code: 'rejected', message: 'Discord refused it (404).' }
				}
			},
			OK
		);
		await open('notifications');
		const discord = within(await screen.findByRole('region', { name: 'Discord' }));
		await fireEvent.click(await discord.findByRole('button', { name: 'Add' }));
		await type(
			await discord.findByLabelText('New value for Discord webhook'),
			'https://discord.com/api/webhooks/1/x'
		);
		const send = await discord.findByRole('button', { name: 'Send test to Discord' });
		await fireEvent.click(send);
		await until(() => expect(discord.getByTestId('test-result').textContent).toContain('404'));
		await fireEvent.click(send);
		await until(() =>
			expect(discord.getByTestId('test-result').textContent).toBe('Test message sent.')
		);
		expect(posted('/settings/test')).toEqual([
			{ kind: 'discord', url: 'https://discord.com/api/webhooks/1/x' },
			{ kind: 'discord', url: 'https://discord.com/api/webhooks/1/x' }
		]);
		// Nothing was saved.
		expect(patched()).toHaveLength(0);
	});

	it('sends nothing for an email test that lacks a server, sender or recipient', async () => {
		await open('notifications');
		const email = within(await screen.findByRole('region', { name: 'Email' }));
		await fireEvent.click(await email.findByRole('button', { name: 'Send test to Email' }));
		await until(() =>
			expect(email.getByTestId('test-result').textContent).toContain('mail server')
		);
		expect(posted('/settings/test')).toHaveLength(0);
	});

	it.each([
		['listener_untrusted', "is listening on the mail server's port"],
		['listener_unverified', "can't tell which program is listening on the mail server's port"]
	])('says what to do when a mail test is refused as %s', async (code, words) => {
		server = fakeServer([
			values('notifications', 1, {
				...NOTIFY,
				email_host: sv('192.168.1.5'),
				email_from: sv('a@example.com'),
				email_to: sv(['b@example.com'])
			}),
			INSIGHTS
		]);
		vi.stubGlobal('fetch', server.fetch);
		server.next('POST /settings/test', {
			status: 200,
			body: {
				ok: false,
				version: null,
				api_version: null,
				error: { code, message: "The server's words." }
			}
		});
		await open('notifications');
		const email = within(await screen.findByRole('region', { name: 'Email' }));
		await fireEvent.click(await email.findByRole('button', { name: 'Send test to Email' }));
		await until(() => expect(email.getByTestId('test-result').textContent).toContain(words));
		expect(email.getByTestId('test-result').textContent).toContain('TLS or STARTTLS');
	});

	it('sends ntfy and webhook tests without the saved secrets, and with typed ones', async () => {
		server.next('POST /settings/test', OK, OK);
		await open('notifications');
		const ntfy = within(await screen.findByRole('region', { name: 'ntfy' }));
		await fireEvent.click(await ntfy.findByRole('button', { name: 'Send test to ntfy' }));
		await until(() => expect(posted('/settings/test')).toHaveLength(1));
		expect(posted('/settings/test')[0]).toEqual({
			kind: 'ntfy',
			priority: 0,
			allow_private: false
		});
		const webhook = within(await screen.findByRole('region', { name: 'Webhook' }));
		await fireEvent.click(await webhook.findByRole('button', { name: 'Add' }));
		await type(
			await webhook.findByLabelText('New value for Webhook address'),
			'https://hooks.example.com/x'
		);
		await fireEvent.click(webhook.getByRole('button', { name: 'Send test to Webhook' }));
		await until(() => expect(posted('/settings/test')).toHaveLength(2));
		expect(posted('/settings/test')[1]).toEqual({
			kind: 'webhook',
			url: 'https://hooks.example.com/x',
			allow_private: false
		});
	});

	it('opens Advanced and focuses a field from the error summary', async () => {
		server.next(
			'PATCH /settings',
			server.err(422, 'invalid_setting', { section: 'notifications', field: 'ntfy_priority' })
		);
		await open('notifications');
		const alerts = within(await screen.findByRole('group', { name: 'Alerts go to' }));
		await fireEvent.click(await alerts.findByRole('checkbox', { name: 'Discord' }));
		await fireEvent.click(await screen.findByRole('button', { name: 'Save changes' }));
		const summary = await screen.findByTestId('error-summary', {}, { timeout: 10_000 });
		// Advanced is closed, so the field isn't on screen until the link reveals it.
		await fireEvent.click(within(summary).getByRole('link'));
		await until(() => {
			const field = document.querySelector('[data-field="notifications.ntfy_priority"]');
			expect(field).not.toBeNull();
			expect(field!.contains(document.activeElement)).toBe(true);
		});
		expect(document.querySelector('details')!.open).toBe(true);
	});

	it('routes events to channels with checkboxes', async () => {
		await open('notifications');
		const alerts = within(await screen.findByRole('group', { name: 'Alerts go to' }));
		await fireEvent.click(alerts.getByRole('checkbox', { name: 'Discord' }));
		await fireEvent.click(await screen.findByRole('button', { name: 'Save changes' }));
		await until(() => expect(patched()).toHaveLength(1));
		expect(patched()[0]).toMatchObject({ notifications: { route_alerts: ['discord'] } });
	});

	it('routes health, and a webhook only once it has a signing secret', async () => {
		await open('notifications');
		// Alerts, update news and health are delivered; a webhook only once it signs
		// (X-notify-dispatch-b). Send test still sends to any channel.
		expect(await screen.findByRole('group', { name: 'Health goes to' })).toBeTruthy();
		const alerts = within(await screen.findByRole('group', { name: 'Alerts go to' }));
		expect(alerts.getByRole('checkbox', { name: 'Webhook' })).toHaveProperty('disabled', true);
		expect(alerts.getByRole('checkbox', { name: 'Discord' })).toHaveProperty('disabled', false);
		expect(screen.getAllByText(/need a signing secret first/).length).toBeGreaterThan(0);
		// Said once per route, by the notice: the routes' help doesn't repeat it (X-ui-copy-joins).
		for (const el of screen.getAllByText(/need a signing secret/))
			expect(el.textContent).toBe('Webhooks need a signing secret first.');
		expect(document.body.textContent).toContain('New results for your alerts.');
		expect(document.body.textContent).not.toContain('Webhooks need a signing secret.');
		expect(screen.queryByText(/not active yet/)).toBeNull();
		// No address saved yet: no secret to make for it.
		expect(await screen.findByRole('button', { name: 'Generate secret' })).toHaveProperty(
			'disabled',
			true
		);
		expect(screen.getByText(/Save the webhook.s address first/)).toBeTruthy();
		expect(await screen.findByRole('button', { name: 'Send test to Webhook' })).toBeTruthy();
	});

	it('with a signing secret, says nothing about needing one', async () => {
		server = fakeServer([
			values('notifications', 1, {
				ntfy_url: sv(null),
				ntfy_priority: sv(0),
				discord_url: sv(null),
				webhook_url: sv(null, 'db'),
				webhook_secret: sv(null, 'db'),
				email_host: sv(''),
				email_from: sv(''),
				email_to: sv([]),
				route_alerts: sv([]),
				route_health: sv([])
			})
		]);
		vi.stubGlobal('fetch', server.fetch);
		await open('notifications');
		const alerts = within(await screen.findByRole('group', { name: 'Alerts go to' }));
		expect(alerts.getByRole('checkbox', { name: 'Webhook' })).toHaveProperty('disabled', false);
		expect(document.body.textContent).toContain('New results for your alerts.');
		expect(screen.queryAllByText(/need a signing secret/)).toHaveLength(0);
	});

	/** The webhook's address saved, no secret yet: Generate is ready. */
	function addressSaved() {
		server = fakeServer([
			values('notifications', 1, {
				ntfy_url: sv(null),
				ntfy_priority: sv(0),
				discord_url: sv(null),
				webhook_url: sv(null, 'db'),
				webhook_secret: sv(null),
				email_host: sv(''),
				email_from: sv(''),
				email_to: sv([]),
				route_alerts: sv([]),
				route_health: sv([])
			})
		]);
		vi.stubGlobal('fetch', server.fetch);
	}
	/** Generate answers as the server does: the secret, and the section's new revision. */
	function generates() {
		server.next('POST /settings/notifications/webhook-secret', () => {
			server.change('notifications', { webhook_secret: { source: 'db' } });
			return { status: 200, body: { secret: `lsw_${'ab'.repeat(32)}` } };
		});
	}

	it("a generated secret clears the routes' notices at once, with no reload", async () => {
		addressSaved();
		generates();
		await open('notifications');
		const alerts = within(await screen.findByRole('group', { name: 'Alerts go to' }));
		expect(alerts.getByRole('checkbox', { name: 'Webhook' })).toHaveProperty('disabled', true);
		expect(screen.getAllByText(/need a signing secret first/).length).toBeGreaterThan(0);
		await fireEvent.click(await screen.findByRole('button', { name: 'Generate secret' }));
		await until(() => expect(screen.queryAllByText(/need a signing secret first/)).toHaveLength(0));
		expect(alerts.getByRole('checkbox', { name: 'Webhook' })).toHaveProperty('disabled', false);
		// The user's own change: nothing announces it as made elsewhere.
		expect(document.body.textContent).not.toContain('Updated elsewhere.');
	});

	it('a failed Generate leaves the notices, and re-reads nothing', async () => {
		addressSaved();
		server.next('POST /settings/notifications/webhook-secret', { status: 500, body: {} });
		await open('notifications');
		const alerts = within(await screen.findByRole('group', { name: 'Alerts go to' }));
		const reads = server.requests('GET', '/settings/notifications').length;
		await fireEvent.click(await screen.findByRole('button', { name: 'Generate secret' }));
		await until(() => expect(posted('/settings/notifications/webhook-secret')).toHaveLength(1));
		const webhook = within(screen.getByRole('region', { name: 'Webhook' }));
		await until(() =>
			expect(webhook.getAllByTestId('secret-status').at(-1)!.textContent).toContain('Not set')
		);
		expect(screen.getAllByText(/need a signing secret first/).length).toBeGreaterThan(0);
		expect(alerts.getByRole('checkbox', { name: 'Webhook' })).toHaveProperty('disabled', true);
		expect(server.requests('GET', '/settings/notifications')).toHaveLength(reads);
	});

	it('the re-read keeps an unsaved edit elsewhere on the screen', async () => {
		addressSaved();
		generates();
		await open('notifications');
		const host = await screen.findByLabelText('Mail server');
		await type(host, 'smtp.example.org');
		await fireEvent.click(await screen.findByRole('button', { name: 'Generate secret' }));
		await until(() => expect(screen.queryAllByText(/need a signing secret first/)).toHaveLength(0));
		expect((screen.getByLabelText('Mail server') as HTMLInputElement).value).toBe(
			'smtp.example.org'
		);
	});

	it("a failed re-read after Generate keeps the widget's own Set, and throws nothing", async () => {
		addressSaved();
		generates();
		await open('notifications');
		await screen.findByRole('group', { name: 'Alerts go to' });
		// The screen is up: the next read of the section, the one after Generate, fails.
		server.next('GET /settings/notifications', { status: 500, body: {} });
		const reads = server.requests('GET', '/settings/notifications').length;
		await fireEvent.click(await screen.findByRole('button', { name: 'Generate secret' }));
		await until(() =>
			expect(server.requests('GET', '/settings/notifications').length).toBeGreaterThan(reads)
		);
		const webhook = within(screen.getByRole('region', { name: 'Webhook' }));
		expect(webhook.getAllByTestId('secret-status').at(-1)!.textContent!.trim()).toBe('Set');
		expect(screen.getByLabelText('New signing secret')).toBeTruthy();
	});

	it('shows a new signing secret once, and asks before replacing it', async () => {
		// The address is saved: the secret belongs to it.
		server = fakeServer([
			values('notifications', 1, {
				ntfy_url: sv(null),
				ntfy_priority: sv(0),
				discord_url: sv(null),
				webhook_url: sv(null, 'db'),
				webhook_secret: sv(null),
				email_host: sv(''),
				email_from: sv(''),
				email_to: sv([]),
				route_alerts: sv([]),
				route_health: sv([])
			})
		]);
		vi.stubGlobal('fetch', server.fetch);
		const secret = `lsw_${'ab'.repeat(32)}`;
		server.next('POST /settings/notifications/webhook-secret', {
			status: 200,
			body: { secret }
		});
		await open('notifications');
		await fireEvent.click(await screen.findByRole('button', { name: 'Generate secret' }));
		const shown = await screen.findByLabelText('New signing secret', {}, { timeout: 10_000 });
		expect((shown as HTMLInputElement).value).toBe(secret);
		expect(posted('/settings/notifications/webhook-secret')).toEqual([{ replace: false }]);
		expect(screen.getByText(/won.t be shown again/)).toBeTruthy();
		// Now set: Regenerate asks first, and Cancel sends nothing.
		await fireEvent.click(screen.getByRole('button', { name: 'Regenerate' }));
		expect(screen.getByText(/stop verifying at once/)).toBeTruthy();
		await fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
		expect(posted('/settings/notifications/webhook-secret')).toHaveLength(1);
		// Confirmed, it replaces.
		server.next('POST /settings/notifications/webhook-secret', {
			status: 200,
			body: { secret: `lsw_${'cd'.repeat(32)}` }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Regenerate' }));
		await fireEvent.click(screen.getByRole('button', { name: 'Replace secret' }));
		await until(() =>
			expect(posted('/settings/notifications/webhook-secret')).toEqual([
				{ replace: false },
				{ replace: true }
			])
		);
		// A new address would clear it: said before the save.
		expect(screen.queryByTestId('webhook-secret-clears')).toBeNull();
		const webhook = within(await screen.findByRole('region', { name: 'Webhook' }));
		await fireEvent.click(await webhook.findByRole('button', { name: 'Replace' }));
		await type(
			await webhook.findByLabelText('New value for Webhook address'),
			'https://hooks.example/new'
		);
		expect(await screen.findByTestId('webhook-secret-clears')).toBeTruthy();
		// Nor is one made for an address that isn't saved yet.
		expect(screen.getByRole('button', { name: 'Regenerate' })).toHaveProperty('disabled', true);
	});
});

describe('Insights & digest', () => {
	async function turnOnLogging() {
		await open('insights');
		const logging = await screen.findByRole('switch', { name: 'Record searches (not active yet)' });
		await fireEvent.click(logging);
		await fireEvent.click(await screen.findByRole('button', { name: 'Save changes' }));
		return dialog();
	}

	it('says the search log and the digest’s RSS feed aren’t active yet', async () => {
		await open('insights');
		// Nothing records a search or fills the digest's feed yet: each says so, as Transport's
		// fields do. The digest itself is sent (X-notify-dispatch-c).
		for (const label of [
			'Record searches (not active yet)',
			'Keep searches for (not active yet)'
		]) {
			expect((await screen.findAllByText(label)).length).toBeGreaterThan(0);
		}
		expect((await screen.findAllByText('Digest goes to')).length).toBeGreaterThan(0);
		expect((await screen.findAllByText(/Not active yet: the RSS feed/)).length).toBeGreaterThan(0);
		expect(screen.queryByText('Digest (not active yet)')).toBeNull();
		// The RSS box can't be ticked while nothing sends the feed, and says why (X-aud-inactive-cta).
		const digest = within(await screen.findByRole('group', { name: 'Digest goes to' }));
		const rss = digest.getByRole('checkbox', { name: 'RSS feed (not active yet)' });
		expect(rss).toHaveProperty('disabled', true);
		expect(digest.getByRole('checkbox', { name: 'Email' })).toHaveProperty('disabled', false);
	});

	it('keeps a saved RSS choice clearable, and lets it be ticked again before saving', async () => {
		server.change('insights', { digest_channels: { value: ['rss'], source: 'db' } });
		await open('insights');
		const digest = within(await screen.findByRole('group', { name: 'Digest goes to' }));
		const rss = digest.getByRole('checkbox', { name: 'RSS feed (not active yet)' });
		expect(rss).toHaveProperty('disabled', false);
		expect(rss).toHaveProperty('checked', true);
		await fireEvent.click(rss);
		await until(() => expect(rss).toHaveProperty('checked', false));
		expect(rss).toHaveProperty('disabled', false);
		await fireEvent.click(rss);
		await until(() => expect(rss).toHaveProperty('checked', true));
	});

	it('asks before it records searches, and Cancel saves nothing', async () => {
		const privacy = await turnOnLogging();
		expect(within(privacy).getByText(/text of each search/)).toBeTruthy();
		expect(within(privacy).getByText(/before each search is deleted: 30\./)).toBeTruthy();
		await fireEvent.click(within(privacy).getByRole('button', { name: 'Cancel' }));
		await until(() => expect(screen.queryByRole('dialog')).toBeNull());
		expect(patched()).toHaveLength(0);
	});

	it('saves once the Privacy dialog is confirmed', async () => {
		const privacy = await turnOnLogging();
		await fireEvent.click(within(privacy).getByRole('button', { name: 'Record searches' }));
		await until(() => expect(patched()).toHaveLength(1));
		expect(patched()[0]).toMatchObject({ insights: { query_logging: true } });
	});

	it('turns logging off without a dialog', async () => {
		server.change('insights', { query_logging: sv(true, 'db') });
		await open('insights');
		await fireEvent.click(
			await screen.findByRole('switch', { name: 'Record searches (not active yet)' })
		);
		await fireEvent.click(await screen.findByRole('button', { name: 'Save changes' }));
		await until(() => expect(patched()).toHaveLength(1));
		expect(screen.queryByRole('dialog')).toBeNull();
	});

	it('clears usage data only after a dialog with the exact count', async () => {
		server.next('GET /usage', { status: 200, body: { queries: 1204 } });
		server.next('POST /usage/clear', { status: 200, body: { queries: 1204 } });
		await open('insights');
		await fireEvent.click(await screen.findByRole('button', { name: 'Clear usage data…' }));
		const confirm = await dialog();
		expect(within(confirm).getByText('This deletes every logged search: 1,204.')).toBeTruthy();
		expect(posted('/usage/clear')).toHaveLength(0);
		const cancel = within(confirm).getByRole('button', { name: 'Cancel' });
		await until(() => expect(document.activeElement).toBe(cancel));
		await fireEvent.click(within(confirm).getByRole('button', { name: 'Delete 1,204 searches' }));
		await until(() => expect(posted('/usage/clear')).toEqual([{ confirm: true }]));
		await until(() => expect(screen.getByText('Searches deleted: 1,204.')).toBeTruthy());
	});

	it('deletes nothing when the dialog is cancelled, or when there is nothing to delete', async () => {
		server.next('GET /usage', { status: 200, body: { queries: 5 } });
		await open('insights');
		await fireEvent.click(await screen.findByRole('button', { name: 'Clear usage data…' }));
		await fireEvent.click(within(await dialog()).getByRole('button', { name: 'Cancel' }));
		server.next('GET /usage', { status: 200, body: { queries: 0 } });
		await fireEvent.click(screen.getByRole('button', { name: 'Clear usage data…' }));
		await until(() => expect(screen.getByText('There is no usage data to clear.')).toBeTruthy());
		expect(posted('/usage/clear')).toHaveLength(0);
	});

	it('says one logged search as one', async () => {
		server.next('GET /usage', { status: 200, body: { queries: 1 } });
		server.next('POST /usage/clear', { status: 200, body: { queries: 1 } });
		await open('insights');
		await fireEvent.click(await screen.findByRole('button', { name: 'Clear usage data…' }));
		const confirm = within(await dialog());
		expect(confirm.getByText('This deletes every logged search: 1.')).toBeTruthy();
		await fireEvent.click(confirm.getByRole('button', { name: 'Delete 1 search' }));
		await until(() => expect(screen.getByText('Searches deleted: 1.')).toBeTruthy());
	});

	it('shows a failed clear as text', async () => {
		server.next('GET /usage', { status: 200, body: { queries: 5 } });
		server.next('POST /usage/clear', server.err(428, 'confirmation_required'));
		await open('insights');
		await fireEvent.click(await screen.findByRole('button', { name: 'Clear usage data…' }));
		await fireEvent.click(
			within(await dialog()).getByRole('button', { name: 'Delete 5 searches' })
		);
		await until(() => expect(screen.getByText('msg confirmation_required')).toBeTruthy());
	});

	it('leaves a place for the digest preview', async () => {
		await open('insights');
		await screen.findByRole('switch', { name: 'Record searches (not active yet)' });
		expect(document.querySelector('[data-slot="digest-preview"]')).not.toBeNull();
	});
});
