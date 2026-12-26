// Settings → Companions' blocking rules (CMP-9a): the install confirmation shows every field the
// server's offer carries and nothing installs before it; the request echoes only the offer; a
// revealed credential is dropped on Hide; a pasted secret is never rendered back; refusals are
// plain words; log text is text; the SOCKS5 and route notes show.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/svelte';
import { tick } from 'svelte';
import { initLocale } from '$lib/i18n/locale.svelte';
import CompanionsScreen from './CompanionsScreen.svelte';
import { interfaceWords, wordsFor } from './logic';
import { CompanionsStore } from './store.svelte';

const clip = vi.hoisted(() => ({
	result: 'copied' as 'copied' | 'manual',
	calls: [] as string[]
}));
vi.mock('$lib/util/clipboard', () => ({
	copyText: async (text: string) => {
		clip.calls.push(text);
		return clip.result;
	}
}));
vi.setConfig({ testTimeout: 30_000 });
const until = (check: () => void) => waitFor(check, { timeout: 10_000 });

const SHA = 'a'.repeat(63) + 'b';
const SERVICE = /Lodestar's Linux service can't save downloads outside its own folder yet/;
/** The notice loads on its own: that it isn't said can be told only once it could have been. */
const noticeLoaded = async () => {
	await import('./service');
	await vi.dynamicImportSettled();
	await tick();
};
const FULL = { level: 'full', reason: 'landlock' };
const PARTIAL = { level: 'partial', reason: 'landlock_no_scopes' };
const NONE = { level: 'none', reason: 'landlock_unavailable' };
/** The sandbox the offers carry. */
let sandbox: { level: string; reason: string };
const row = (o: Record<string, unknown>) => ({
	added: null as { address: string; confirmed: boolean; seen: string | null } | null,
	available: null,
	credentials: [],
	health: null,
	id: 'qbittorrent',
	installed: null,
	licence: 'GPL-2.0-or-later',
	name: 'qBittorrent',
	opt_in: false,
	refusal: null,
	runs: 'lodestar',
	egress: null,
	interface: null as string | null,
	templates: [],
	sandbox: FULL as { level: string; reason: string } | null,
	...o
});

let companions: ReturnType<typeof row>[];
let sent: string[];
let answers: Record<string, () => Response>;
let bodies: Record<string, unknown>;
const reply = (code: number, b: unknown) =>
	new Response(JSON.stringify(b), {
		status: code,
		headers: { 'Content-Type': 'application/json' }
	});
const fail = (code: number, c: string) =>
	reply(code, { error: { code: c, message: `raw ${c} text` } });

beforeEach(() => {
	initLocale('en');
	clip.result = 'copied';
	clip.calls = [];
	sent = [];
	answers = {};
	bodies = {};
	sandbox = FULL;
	companions = [
		row({
			available: '5.0.1',
			health: 'healthy',
			installed: '5.0.0',
			credentials: ['webui_password']
		}),
		row({
			id: 'prowlarr',
			name: 'Prowlarr',
			licence: 'GPL-3.0-only',
			refusal: 'native_in_container',
			runs: 'own_container'
		})
	];
	vi.stubGlobal(
		'fetch',
		vi.fn(async (url: string, init: RequestInit = {}) => {
			const path = new URL(url, 'http://x').pathname.replace('/api/v1', '');
			const method = init.method ?? 'GET';
			if (method !== 'GET') {
				sent.push(`${method} ${path} ${init.body ?? ''}`);
				bodies[`${method} ${path}`] = init.body ? JSON.parse(String(init.body)) : undefined;
			}
			const hit = answers[`${method} ${path}`];
			if (hit) return hit();
			if (path === '/companions') return reply(200, { companions });
			if (path === '/companions/qbittorrent/install' && method === 'GET')
				return reply(200, {
					id: 'qbittorrent',
					name: 'qBittorrent',
					licence: 'GPL-2.0-or-later',
					replaces: '5.0.0',
					sha256: SHA,
					sandbox,
					size_bytes: 12_582_912,
					version: '5.0.1'
				});
			if (path === '/companions/qbittorrent/install') return reply(200, companions[0]);
			if (path === '/companions/qbittorrent') return reply(200, companions[0]);
			return fail(404, 'unknown_companion');
		})
	);
});
afterEach(() => {
	cleanup();
	vi.unstubAllGlobals();
	document.body.innerHTML = '';
});

const posts = () => sent.filter((s) => s.startsWith('POST'));
const open = async () => {
	render(CompanionsScreen);
	await until(() => expect(screen.getByRole('heading', { name: 'Prowlarr' })).toBeTruthy());
};

describe('the list', () => {
	it('shows health, version, the update notice and a refusal in words', async () => {
		await open();
		expect(screen.getByText('Running')).toBeTruthy();
		expect(screen.getByText(/Installed: 5\.0\.0/)).toBeTruthy();
		expect(screen.getByText('Update available: 5.0.1')).toBeTruthy();
		expect(document.body.textContent).not.toContain('native_in_container');
		expect(screen.getByText(/can't install this program itself/)).toBeTruthy();
	});
	it.each([
		['own_container', null, 'runs as its own container'],
		['lodestar', null, 'started and stopped by Lodestar'],
		// An install puts a companion you ran yourself under Lodestar.
		['yours', null, 'started and stopped by Lodestar'],
		['not_here', 'unsupported_platform', "can't run it here. This program isn't available"]
	])(
		'says where it runs from runs (%s) in the install confirmation',
		async (runs, refusal, words) => {
			companions[0] = { ...companions[0]!, runs, refusal: refusal as null };
			await open();
			await fireEvent.click(screen.getByRole('button', { name: 'Update' }));
			const dialog = await screen.findByRole('dialog', {}, { timeout: 10_000 });
			expect(dialog.textContent).toContain(words);
			expect(dialog.textContent).not.toContain(runs);
			if (refusal) expect(dialog.textContent).not.toContain(refusal);
		}
	);
	it('says on each row whether it follows the VPN interface, never by its code', async () => {
		companions[0] = { ...companions[0]!, interface: 'follows' };
		companions[1] = { ...companions[1]!, interface: 'not_run_by_lodestar' };
		await open();
		const say = (id: string) =>
			document.querySelector(`[data-companion="${id}"] [data-interface]`)?.textContent;
		expect(say('qbittorrent')).toMatch(/Follows your VPN interface/);
		expect(say('prowlarr')).toBe("Doesn't follow your VPN interface: Lodestar doesn't run it.");
		expect(document.body.textContent).not.toContain('not_run_by_lodestar');
		expect(interfaceWords('cant_follow')).toMatch(/isn't started/);
	});
	it("says nothing about the interface with none set, or for a code it doesn't know", async () => {
		companions[1] = { ...companions[1]!, interface: 'some_new_code_9' };
		await open();
		expect(document.querySelector('[data-interface]')).toBeNull();
		expect(document.body.textContent).not.toContain('some_new_code_9');
		expect(interfaceWords('__proto__')).toBeNull();
	});
	it('shows no route and no SOCKS5 warnings while no companion has a route', async () => {
		await open();
		expect(document.querySelector('[data-route]')).toBeNull();
		expect(document.querySelector('[data-socks-warnings]')).toBeNull();
		expect(screen.queryByRole('button', { name: 'Change route' })).toBeNull();
	});
});

describe('the install confirmation', () => {
	it('shows every field and installs nothing until confirmed, then echoes only the offer', async () => {
		await open();
		await fireEvent.click(screen.getByRole('button', { name: 'Update' }));
		const dialog = await screen.findByRole('dialog', {}, { timeout: 10_000 });
		const text = dialog.textContent ?? '';
		for (const want of [
			'qBittorrent',
			'5.0.0 to 5.0.1',
			'GPL-2.0-or-later',
			'12.0',
			SHA,
			'this computer'
		])
			expect(text).toContain(want);
		expect(posts()).toEqual([]);
		await fireEvent.click(
			within(screen.getByRole('dialog')).getByRole('button', { name: 'Update' })
		);
		await until(() => expect(posts()).toHaveLength(1));
		expect(JSON.parse(posts()[0]!.split(' ').slice(2).join(' '))).toEqual({
			version: '5.0.1',
			sha256: SHA
		});
	});
	it('Cancel sends nothing', async () => {
		await open();
		await fireEvent.click(screen.getByRole('button', { name: 'Update' }));
		await screen.findByRole('dialog', {}, { timeout: 10_000 });
		await fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
		await until(() => expect(screen.queryByRole('dialog')).toBeNull());
		expect(posts()).toEqual([]);
	});
	it('a refused install shows plain words, never the code or the server text', async () => {
		answers['POST /companions/qbittorrent/install'] = () => fail(409, 'confirmation_mismatch');
		await open();
		await fireEvent.click(screen.getByRole('button', { name: 'Update' }));
		await screen.findByRole('dialog', {}, { timeout: 10_000 });
		await fireEvent.click(
			within(screen.getByRole('dialog')).getByRole('button', { name: 'Update' })
		);
		await until(() => expect(screen.getByText(/no longer matches/)).toBeTruthy());
		expect(document.body.textContent).not.toContain('confirmation_mismatch');
		expect(document.body.textContent).not.toContain('raw ');
	});
	it('sends downloads only when one is typed (trimmed); an update leaves it out otherwise', async () => {
		await open();
		await fireEvent.click(screen.getByRole('button', { name: 'Update' }));
		await screen.findByRole('dialog', {}, { timeout: 10_000 });
		const field = screen.getByLabelText('Downloads folder') as HTMLInputElement;
		expect(screen.getByText(/Leave it empty to keep the current folder/)).toBeTruthy();
		expect(screen.getByText(/move your files from the old folder first/)).toBeTruthy();
		await fireEvent.input(field, { target: { value: '  /srv/downloads  ' } });
		await fireEvent.click(
			within(screen.getByRole('dialog')).getByRole('button', { name: 'Update' })
		);
		await until(() => expect(posts()).toHaveLength(1));
		expect(bodies['POST /companions/qbittorrent/install']).toEqual({
			version: '5.0.1',
			sha256: SHA,
			downloads: '/srv/downloads'
		});
	});
	it('has no downloads field for a companion that takes none, nor when it runs elsewhere', async () => {
		companions = [row({ id: 'prowlarr', name: 'Prowlarr', available: '1.0.0', runs: 'lodestar' })];
		answers['GET /companions/prowlarr/install'] = () =>
			reply(200, {
				id: 'prowlarr',
				name: 'Prowlarr',
				licence: 'GPL-3.0-only',
				disk_read_only: true,
				replaces: null,
				sha256: SHA,
				sandbox,
				size_bytes: 1024,
				version: '1.0.0'
			});
		render(CompanionsScreen);
		await fireEvent.click(
			await screen.findByRole('button', { name: 'Set up' }, { timeout: 10_000 })
		);
		await screen.findByRole('dialog', {}, { timeout: 10_000 });
		expect(screen.queryByLabelText('Downloads folder')).toBeNull();
		// It saves nothing outside its own folder, so a read-only disk isn't mentioned.
		await noticeLoaded();
		expect(screen.queryByText(SERVICE)).toBeNull();
	});
	it.each([
		{ disk_read_only: true, replaces: null, said: true },
		{ disk_read_only: false, replaces: null, said: false },
		// An update keeps the folder it has.
		{ disk_read_only: true, replaces: '5.0.0', said: false }
	])(
		'a first install says ahead of the folder that the disk is read-only: %o',
		async ({ disk_read_only, replaces, said }) => {
			answers['GET /companions/qbittorrent/install'] = () =>
				reply(200, {
					id: 'qbittorrent',
					name: 'qBittorrent',
					licence: 'GPL-2.0-or-later',
					disk_read_only,
					replaces,
					sha256: SHA,
					sandbox,
					size_bytes: 12_582_912,
					version: '5.0.1'
				});
			await open();
			await fireEvent.click(screen.getByRole('button', { name: 'Update' }));
			const dialog = await screen.findByRole('dialog', {}, { timeout: 10_000 });
			if (said) await within(dialog).findByText(SERVICE, {}, { timeout: 10_000 });
			else {
				await noticeLoaded();
				expect(within(dialog).queryByText(SERVICE)).toBeNull();
			}
			// It informs only: the folder is asked for and the install can go on.
			expect(within(dialog).getByLabelText('Downloads folder')).toBeTruthy();
			const go = within(dialog).getByRole('button', { name: replaces ? 'Update' : 'Install' });
			expect(go).toHaveProperty('disabled', false);
		}
	);
	it.each([
		['downloads_required', /Enter a downloads folder/],
		['bad_downloads', /Enter a full path like \/srv\/downloads, using only letters/],
		['downloads_not_found', /Lodestar can't see that folder/],
		['downloads_overlap_data', /inside Lodestar's data folder or contains it/],
		['downloads_inside_companion', /inside qBittorrent's own folder/],
		['takes_no_downloads', /Only qBittorrent takes a downloads folder/],
		['downloads_not_writable', /Lodestar can't write to that folder/]
	])('a %s refusal shows its sentence on the field and marks it invalid', async (code, words) => {
		answers['POST /companions/qbittorrent/install'] = () => fail(400, code);
		await open();
		await fireEvent.click(screen.getByRole('button', { name: 'Update' }));
		await screen.findByRole('dialog', {}, { timeout: 10_000 });
		await fireEvent.input(screen.getByLabelText('Downloads folder'), {
			target: { value: '/x' }
		});
		await fireEvent.click(
			within(screen.getByRole('dialog')).getByRole('button', { name: 'Update' })
		);
		await until(() => expect(screen.getByText(words)).toBeTruthy());
		const field = screen.getByLabelText('Downloads folder');
		expect(field.getAttribute('aria-invalid')).toBe('true');
		expect(field.getAttribute('aria-describedby')).toContain(
			screen.getByText(words).closest('[id]')!.id
		);
		expect(document.body.textContent).not.toContain(code);
		expect(document.body.textContent).not.toContain('raw ');
	});
	it('an unknown code gets a generic sentence that does not print it', () => {
		const words = wordsFor('some_new_code_9');
		expect(words).toBeTruthy();
		expect(words).not.toContain('some_new_code_9');
		expect(wordsFor('__proto__')).toBe(words);
	});
});

describe('the sandbox (owner cq3)', () => {
	const openOffer = async () => {
		await open();
		await fireEvent.click(screen.getByRole('button', { name: 'Update' }));
		return screen.findByRole('dialog', {}, { timeout: 10_000 });
	};
	const install = () => within(screen.getByRole('dialog')).getByRole('button', { name: 'Update' });

	it('names a full sandbox and shows no warning or acknowledgement', async () => {
		const dialog = await openOffer();
		expect(dialog.textContent).toContain("On: it can't reach Lodestar's data");
		expect(screen.queryByTestId('offer-sandbox-warning')).toBeNull();
		expect(screen.queryByTestId('offer-sandbox-accept')).toBeNull();
		expect((install() as HTMLButtonElement).disabled).toBe(false);
	});
	it('warns on a partial sandbox, which needs no acknowledgement', async () => {
		sandbox = PARTIAL;
		const dialog = await openOffer();
		expect(dialog.textContent).toContain('Partly on');
		const warning = screen.getByTestId('offer-sandbox-warning');
		expect(warning.dataset.sandboxLevel).toBe('partial');
		expect(warning.textContent).toContain('might reach');
		expect(warning.textContent).toContain('install it yourself under another account');
		expect(screen.queryByTestId('offer-sandbox-accept')).toBeNull();
		await fireEvent.click(install());
		await until(() => expect(posts()).toHaveLength(1));
		expect(bodies['POST /companions/qbittorrent/install']).toEqual({
			version: '5.0.1',
			sha256: SHA
		});
	});
	it('with no sandbox, warns and installs only once the acknowledgement is ticked', async () => {
		sandbox = NONE;
		const dialog = await openOffer();
		expect(dialog.textContent).toContain("Off: this computer can't sandbox it");
		const warning = screen.getByTestId('offer-sandbox-warning');
		expect(warning.dataset.sandboxLevel).toBe('none');
		expect(warning.textContent).toContain("could read Lodestar's data");
		expect(warning.textContent).toContain('install it yourself under another account');
		const box = screen.getByLabelText(
			"I understand this program could read Lodestar's data"
		) as HTMLInputElement;
		expect(box.checked).toBe(false);
		expect((install() as HTMLButtonElement).disabled).toBe(true);
		await fireEvent.click(install());
		expect(posts()).toEqual([]);
		await fireEvent.click(box);
		expect((install() as HTMLButtonElement).disabled).toBe(false);
		await fireEvent.click(install());
		await until(() => expect(posts()).toHaveLength(1));
		expect(bodies['POST /companions/qbittorrent/install']).toEqual({
			version: '5.0.1',
			sha256: SHA,
			accept_unsandboxed: true
		});
	});
	it('a refusal for a missing acknowledgement is plain words', async () => {
		answers['POST /companions/qbittorrent/install'] = () => fail(409, 'unsandboxed_unconfirmed');
		await openOffer();
		await fireEvent.click(install());
		await until(() =>
			expect(screen.getByText(/Confirm that you understand this program/)).toBeTruthy()
		);
		expect(document.body.textContent).not.toContain('unsandboxed_unconfirmed');
	});
	it('reads the offer again when the install asks for the acknowledgement', async () => {
		let reads = 0;
		answers['GET /companions/qbittorrent/install'] = () =>
			reply(200, {
				id: 'qbittorrent',
				name: 'qBittorrent',
				licence: 'GPL-2.0-or-later',
				replaces: '5.0.0',
				sha256: SHA,
				sandbox: ++reads === 1 ? FULL : NONE,
				size_bytes: 12_582_912,
				version: '5.0.1'
			});
		answers['POST /companions/qbittorrent/install'] = () => fail(409, 'unsandboxed_unconfirmed');
		await openOffer();
		expect(screen.queryByTestId('offer-sandbox-accept')).toBeNull();
		await fireEvent.click(install());
		const box = (await screen.findByLabelText(
			"I understand this program could read Lodestar's data",
			{},
			{ timeout: 10_000 }
		)) as HTMLInputElement;
		expect(box.checked).toBe(false);
		expect(reads).toBe(2);
		expect(screen.getByText(/Confirm that you understand this program/)).toBeTruthy();
		expect(posts()).toHaveLength(1);
	});
	it('shows the sandbox from the offer whatever the row says runs it', async () => {
		companions[0] = { ...companions[0]!, runs: 'yours' };
		sandbox = NONE;
		const dialog = await openOffer();
		expect(dialog.textContent).toContain("Off: this computer can't sandbox it");
		expect(screen.getByTestId('offer-sandbox-accept')).toBeTruthy();
	});
	it("an installed companion's row names a sandbox that isn't full", async () => {
		companions[0] = { ...companions[0]!, sandbox: NONE };
		companions.push(
			row({ id: 'flaresolverr', name: 'FlareSolverr', installed: '3.0.0', sandbox: PARTIAL })
		);
		await open();
		const lines = screen.getAllByTestId('row-sandbox');
		expect(lines.map((l) => l.dataset.sandboxLevel)).toEqual(['none', 'partial']);
		expect(lines[0]!.textContent).toContain("Sandbox: Off: this computer can't sandbox it");
	});
	it('says nothing on the row for a full sandbox, or one Lodestar does not run', async () => {
		companions[1] = row({
			id: 'prowlarr',
			name: 'Prowlarr',
			installed: '1.0.0',
			runs: 'yours',
			sandbox: null
		});
		await open();
		expect(screen.queryByTestId('row-sandbox')).toBeNull();
	});
});

describe('a start that failed', () => {
	const failed = (failure: unknown) =>
		row({ id: 'prowlarr', name: 'Prowlarr', installed: '1.28.2', health: 'unhealthy', failure });
	const text = () => document.body.textContent ?? '';

	it('names the file and the line to delete', async () => {
		companions[1] = failed({
			code: 'host_settings_refused',
			file: '/data/companions/prowlarr/home/config.xml',
			setting: 'LogSizeLimit'
		});
		await open();
		await until(() => expect(text()).toContain("Prowlarr didn't start"));
		expect(text()).toContain('/data/companions/prowlarr/home/config.xml');
		expect(text()).toContain('<LogSizeLimit>');
		expect(text()).toContain('choose Restart');
	});
	it('says how to open the file on Windows', async () => {
		const file = 'C:\\ProgramData\\Lodestar\\companions\\prowlarr\\home\\config.xml';
		companions[1] = failed({ code: 'host_settings_refused', file, setting: 'Branch' });
		await open();
		await until(() => expect(text()).toContain('Run as administrator'));
		expect(text()).toContain(file);
	});
	it('says how far a first start got, and shows the log of an install that was undone', async () => {
		companions[0] = row({ installed: null, health: null, available: '5.1.0' });
		answers['POST /companions/qbittorrent/install'] = () => {
			const why = { code: 'start_ended', file: null, setting: null };
			companions[0] = row({ installed: null, health: null, available: '5.1.0', failure: why });
			return fail(409, 'start_ended');
		};
		answers['GET /companions/qbittorrent/logs'] = () => reply(200, { lines: ['no such library'] });
		await open();
		const mine = () =>
			within(document.querySelector<HTMLElement>('[data-companion="qbittorrent"]')!);
		expect(mine().queryByRole('button', { name: 'Logs' })).toBeNull();
		await fireEvent.click(mine().getByRole('button', { name: 'Set up' }));
		const dialog = await screen.findByRole('dialog', {}, { timeout: 10_000 });
		await fireEvent.click(within(dialog).getByRole('button', { name: /^(Install|Update)$/ }));
		await until(() => expect(dialog.textContent).toContain('then stopped by itself'));
		await fireEvent.keyDown(dialog, { key: 'Escape' });
		await until(() => expect(screen.queryByRole('dialog')).toBeNull());
		await until(() => expect(text()).toContain("qBittorrent didn't start"));
		await fireEvent.click(mine().getByRole('button', { name: 'Logs' }));
		await until(() => expect(text()).toContain('no such library'));
	});
	it.each([
		['start_no_answer', "started but didn't answer"],
		['start_ended', 'then stopped by itself'],
		['start_not_made', "Lodestar couldn't start it"],
		['start_port_taken', 'Another program uses its port']
	])('says what %s means', async (code, words) => {
		companions[1] = failed({ code, file: null, setting: null });
		await open();
		await until(() => expect(text()).toContain(words));
		expect(text()).not.toContain('refused its own settings');
	});
	it.each([
		['start_noexec', "Programs can't run from the folder"],
		['start_noexec_unknown', "couldn't check whether programs can run"]
	])('an install refused with %s says so', async (code, words) => {
		companions[0] = row({ installed: null, health: null, available: '5.1.0' });
		answers['POST /companions/qbittorrent/install'] = () => fail(409, code);
		await open();
		const mine = document.querySelector<HTMLElement>('[data-companion="qbittorrent"]')!;
		await fireEvent.click(within(mine).getByRole('button', { name: 'Set up' }));
		const dialog = await screen.findByRole('dialog', {}, { timeout: 10_000 });
		await fireEvent.click(within(dialog).getByRole('button', { name: /^(Install|Update)$/ }));
		await until(() => expect(dialog.textContent).toContain(words));
	});
	it.each([
		// Undone, and its row says why: once is enough.
		['the same reason', 'start_ended', 'start_ended', null],
		// The reason on the row is an earlier try's.
		['an earlier reason', 'start_ended', 'busy', /Something else is changing/],
		// The earlier version runs again, so its row says nothing.
		['a rolled-back update', null, 'start_no_answer', /started but didn't answer/]
	])('a dialog closed meanwhile, with %s on the row', async (_, onRow, code, said) => {
		const failure = onRow && { code: onRow, file: null, setting: null };
		companions[0] = row({ installed: '5.0.0', available: '5.0.1', failure });
		let release = () => {};
		const gate = new Promise<void>((r) => (release = r));
		answers['POST /companions/qbittorrent/install'] = (() =>
			gate.then(() => fail(409, code))) as never;
		await open();
		await fireEvent.click(screen.getByRole('button', { name: 'Update' }));
		const dialog = await screen.findByRole('dialog', {}, { timeout: 10_000 });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Update' }));
		await until(() => expect(posts()).toHaveLength(1));
		await fireEvent.keyDown(dialog, { key: 'Escape' });
		await until(() => expect(screen.queryByRole('dialog')).toBeNull());
		release();
		const mine = document.querySelector<HTMLElement>('[data-companion="qbittorrent"]')!;
		if (said) await within(mine).findByText(said, {}, { timeout: 10_000 });
		// The button stops loading once the answer is dealt with.
		await until(() =>
			expect(within(mine).getByRole('button', { name: 'Update' })).toHaveProperty('disabled', false)
		);
		const times = (text() ?? '').split('then stopped by itself').length - 1;
		expect(times).toBe(onRow ? 1 : 0);
	});
	it('says to make a new key when there is none', async () => {
		companions[1] = failed({ code: 'api_key_missing', file: null, setting: null });
		await open();
		await until(() => expect(text()).toContain('has no API key for Prowlarr'));
	});
	it('says to check the disk when its login could not be saved', async () => {
		companions[1] = failed({ code: 'login_not_saved', file: null, setting: null });
		await open();
		await until(() => expect(text()).toContain("couldn't save its login setting"));
		expect(text()).toContain("isn't full. Then set its login setting again, and choose Restart.");
	});
	it('says to choose another downloads folder when it is a home folder', async () => {
		companions[1] = failed({ code: 'downloads_home', file: null, setting: null });
		await open();
		await until(() => expect(text()).toContain('downloads folder is your home folder'));
		expect(text()).toContain('Your downloads stay');
	});
	it('says what to try when its settings could not be confirmed', async () => {
		companions[1] = failed({ code: 'not_confirmed', file: null, setting: null });
		await open();
		await until(() => expect(text()).toContain("couldn't confirm its settings"));
		expect(text()).toContain('Choose Restart');
	});
	it('names a damaged settings file', async () => {
		companions[1] = failed({ code: 'settings_damaged', file: '/data/config.xml', setting: null });
		await open();
		await until(() => expect(text()).toContain('settings file is damaged'));
		expect(text()).toContain('/data/config.xml');
		expect(text()).toContain('Rename this file');
		expect(text()).not.toContain('PowerShell');
		expect(text()).toContain('If it uses Postgres');
	});
	it('gives a command to rename a damaged file on Windows', async () => {
		const file = "C:\\ProgramData\\Ann's ‘Lodestar’ $(x)\\config.xml";
		companions[1] = failed({ code: 'settings_damaged', file, setting: null });
		await open();
		await until(() => expect(text()).toContain('PowerShell with Run as administrator'));
		expect(text()).toContain(
			"Rename-Item -LiteralPath 'C:\\ProgramData\\Ann''s ‘‘Lodestar’’ $(x)\\config.xml' " +
				'-NewName "config-$(Get-Date -Format yyyyMMdd-HHmmss).xml"'
		);
		expect(text()).toContain("Don't open the folder in File Explorer");
		expect(text()).not.toContain('Rename this file');
	});
	it('points to the log when no setting is known', async () => {
		companions[1] = failed({ code: 'host_settings_refused', file: null, setting: null });
		await open();
		await until(() => expect(text()).toContain("Prowlarr's log names the setting"));
	});
	it('says it was stopped when its page asked for no login', async () => {
		companions[1] = failed({ code: 'login_not_asked', file: null, setting: null });
		await open();
		await until(() => expect(text()).toContain('its web page opened without a login'));
	});
});

describe('the web login', () => {
	const prowlarr = (login: unknown) =>
		row({ id: 'prowlarr', name: 'Prowlarr', installed: '1.28.2', health: 'healthy', login });
	const text = () => document.body.textContent ?? '';

	it('says who signs in and where the password is', async () => {
		companions[1] = prowlarr({ user: 'lodestar', changed: null });
		await open();
		await until(() => expect(text()).toContain("Sign in to Prowlarr's web page as lodestar."));
		expect(text()).toContain('Passwords and keys');
		expect(text()).not.toContain('Lodestar turned on');
	});
	it('names your own login when you made it', async () => {
		companions[1] = prowlarr({ user: null, changed: null });
		await open();
		await until(() => expect(text()).toContain('with the login you made there'));
	});
	it.each([
		['none', 'had no login set'],
		['external', 'left its login to another program'],
		['local', "login didn't cover local addresses"]
	])('says what changed from %s, and that Lodestar looks after it', async (changed, words) => {
		companions[1] = prowlarr({ user: 'lodestar', changed });
		await open();
		await until(() => expect(text()).toContain("Lodestar turned on Prowlarr's login"));
		expect(text()).toContain(words);
		expect(text()).toContain('it goes back within a few minutes');
		expect(text()).toContain('as lodestar');
	});
	it.each([
		['login_yours', "Lodestar can't change its password"],
		['login_not_set', "didn't confirm the new password"]
	])('says why a new password was not set: %s', async (code, words) => {
		companions[1] = row({
			id: 'prowlarr',
			name: 'Prowlarr',
			installed: '1.28.2',
			health: 'healthy',
			credentials: ['webui_password']
		});
		answers['POST /companions/prowlarr/credentials/webui_password/regenerate'] = () =>
			fail(409, code);
		await open();
		const its = within(document.querySelector<HTMLElement>('[data-companion="prowlarr"]')!);
		await fireEvent.click(its.getByRole('button', { name: 'Passwords and keys' }));
		await fireEvent.click(
			await its.findByRole('button', { name: 'Make a new one' }, { timeout: 10_000 })
		);
		const dialog = await screen.findByRole('dialog', {}, { timeout: 10_000 });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Make a new one' }));
		await until(() => expect(text()).toContain(words));
	});
	it('drops the notice once the password is shown', async () => {
		companions[1] = prowlarr({ user: 'lodestar', changed: 'none' });
		answers['POST /companions/prowlarr/credentials/webui_password/reveal'] = () => {
			companions[1] = prowlarr({ user: 'lodestar', changed: null });
			return reply(200, { field: 'webui_password', id: 'prowlarr', value: 'made-up' });
		};
		answers['GET /companions/prowlarr'] = () => reply(200, companions[1]);
		const store = new CompanionsStore();
		await store.load();
		expect(store.items[1]?.login?.changed).toBe('none');
		expect(await store.reveal('prowlarr', 'webui_password', 'x')).toBe('made-up');
		await until(() => expect(store.items[1]?.login?.changed).toBeNull());
	});
	const ask = async (login: unknown) => {
		companions[1] = prowlarr(login);
		answers['GET /companions/prowlarr'] = () => reply(200, companions[1]);
		await open();
		const its = within(document.querySelector<HTMLElement>('[data-companion="prowlarr"]')!);
		await fireEvent.click(its.getByRole('button', { name: 'Login setting' }));
		await until(() => expect(document.querySelector('[data-login-ask]')).toBeTruthy());
		return within(document.querySelector<HTMLElement>('[data-login-ask]')!);
	};
	const PUT = 'PUT /companions/prowlarr/login';
	const saved = (applied: boolean, ask: string) => () => {
		companions[1] = prowlarr({ user: 'lodestar', changed: null, ask });
		return reply(200, { applied, ask, id: 'prowlarr' });
	};
	it('asks fewer people only with the password, and says what that lets in', async () => {
		answers[PUT] = saved(true, 'not_local');
		const form = await ask({ user: 'lodestar', changed: null, ask: 'always' });
		const chosen = (name: string) => form.getByRole<HTMLInputElement>('radio', { name });
		expect(chosen('Always (recommended)').checked).toBe(true);
		expect(form.getAllByRole('radio')).toHaveLength(2);
		expect(text()).not.toContain('reverse proxy');
		await fireEvent.click(chosen('Not for local addresses'));
		expect(text()).toContain('If a reverse proxy on this computer opens Prowlarr to others');
		await fireEvent.click(form.getByRole('button', { name: 'Save' }));
		const dialog = await screen.findByRole('dialog', {}, { timeout: 10_000 });
		expect(dialog.textContent).toContain('Any program or person on it can then control Prowlarr');
		expect(dialog.textContent).toContain('any Docker container on this computer');
		expect(dialog.textContent).toContain('a website you open in a browser');
		expect(dialog.textContent).toContain('possibly people from the internet too');
		expect(dialog.textContent).toContain('passes visitors on to Prowlarr');
		expect(sent).toEqual([]);
		const password = dialog.querySelector<HTMLInputElement>('input[type="password"]')!;
		await fireEvent.input(password, { target: { value: 'secret-pw' } });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Save' }));
		await until(() => expect(bodies[PUT]).toEqual({ ask: 'not_local', password: 'secret-pw' }));
		await until(() => expect(text()).toContain('Saved. Prowlarr does so now.'));
		expect(text()).toContain('Login setting: not for local addresses.');
		expect(text()).not.toMatch(/doesn't ask|can reach/);
		expect(document.querySelector('[data-login-ask]')).toBeNull();
	});
	it('goes back to everyone without a password', async () => {
		answers[PUT] = saved(false, 'always');
		const form = await ask({ user: 'lodestar', changed: null, ask: 'not_local' });
		await fireEvent.click(form.getByRole('radio', { name: 'Always (recommended)' }));
		await fireEvent.click(form.getByRole('button', { name: 'Save' }));
		await until(() => expect(bodies[PUT]).toEqual({ ask: 'always' }));
		expect(screen.queryByRole('dialog')).toBeNull();
		await until(() => expect(text()).toContain('It takes effect when Prowlarr next starts'));
	});
	it('says that everyone still signs in when it did not start again', async () => {
		answers[PUT] = () => fail(409, 'login_restart_failed');
		const form = await ask({ user: 'lodestar', changed: null, ask: 'not_local' });
		await fireEvent.click(form.getByRole('radio', { name: 'Always (recommended)' }));
		await fireEvent.click(form.getByRole('button', { name: 'Save' }));
		await until(() => expect(text()).toContain('so everyone still has to sign in'));
		expect(text()).not.toContain('raw login_restart_failed text');
	});
	it('says that it was stopped when the setting could not be saved', async () => {
		answers[PUT] = () => fail(409, 'login_not_saved');
		const form = await ask({ user: 'lodestar', changed: null, ask: 'not_local' });
		await fireEvent.click(form.getByRole('radio', { name: 'Always (recommended)' }));
		await fireEvent.click(form.getByRole('button', { name: 'Save' }));
		await until(() => expect(text()).toContain("couldn't save the setting, so it stopped"));
		expect(text()).not.toContain('raw login_not_saved text');
	});
	it('says why it was not saved', async () => {
		answers[PUT] = () => fail(409, 'busy');
		const form = await ask({ user: 'lodestar', changed: null, ask: 'not_local' });
		expect(form.queryByRole('button', { name: "Use Lodestar's login instead" })).toBeNull();
		await fireEvent.click(form.getByRole('radio', { name: 'Always (recommended)' }));
		await fireEvent.click(form.getByRole('button', { name: 'Save' }));
		await until(() => expect(text()).toContain('Something else is changing this companion'));
		expect(text()).not.toContain('raw busy text');
	});
	it("puts Lodestar's login in place of yours once you confirm", async () => {
		const POST = 'POST /companions/prowlarr/login/lodestar';
		answers[POST] = () => {
			companions[1] = prowlarr({ user: 'lodestar', changed: null, ask: 'always' });
			return reply(202, { id: 'prowlarr' });
		};
		const form = await ask({ user: null, changed: null, ask: 'always' });
		const action = { name: "Use Lodestar's login instead" };
		await fireEvent.click(form.getByRole('button', action));
		const dialog = await screen.findByRole('dialog', {}, { timeout: 10_000 });
		expect(dialog.textContent).toContain('The login you made in Prowlarr stops working');
		expect(sent).toEqual([]);
		await fireEvent.click(within(dialog).getByRole('button', action));
		await until(() => expect(posts()).toHaveLength(1));
		await until(() => expect(text()).toContain('Sign in to Prowlarr as lodestar'));
	});
	it("says Lodestar's login wasn't confirmed, in this panel's words", async () => {
		answers['POST /companions/prowlarr/login/lodestar'] = () => fail(409, 'login_not_set');
		const form = await ask({ user: null, changed: null, ask: 'always' });
		const action = { name: "Use Lodestar's login instead" };
		await fireEvent.click(form.getByRole('button', action));
		const dialog = await screen.findByRole('dialog', {}, { timeout: 10_000 });
		await fireEvent.click(within(dialog).getByRole('button', action));
		await until(() => expect(text()).toContain("Prowlarr didn't confirm the new login"));
		expect(text()).not.toContain('make a new one');
	});
	it("says whom to sign in as where it's always asked, as in qBittorrent", async () => {
		companions[0] = row({ installed: '5.0.0', login: null, sign_in_as: 'lodestar' });
		await open();
		await until(() => expect(text()).toContain("Sign in to qBittorrent's web page as lodestar."));
		expect(text()).toContain('The password is under Passwords and keys.');
		expect(screen.queryByRole('button', { name: 'Login setting' })).toBeNull();
	});
	it('shows nothing without one', async () => {
		companions[0] = row({ installed: '5.0.0', login: null });
		await open();
		expect(text()).not.toContain('Sign in to');
	});
});

describe('a companion held below its confirmed sandbox level (X-companion-sandbox-start)', () => {
	const held = (o: Record<string, unknown> = {}) =>
		row({
			installed: '5.0.0',
			health: 'unhealthy',
			sandbox: PARTIAL,
			sandbox_confirmed: 'full',
			held: 'sandbox_level_dropped',
			...o
		});
	const panel = () => screen.findByTestId('row-held', {}, { timeout: 10_000 });
	const start = () => screen.getByRole('button', { name: 'Start at this level' });

	it('shows both levels and the warning, and starts only once the box is ticked', async () => {
		companions[0] = held();
		await open();
		const p = await panel();
		expect(p.dataset.sandboxLevel).toBe('partial');
		expect(document.body.textContent).toContain('Not started: its sandbox level dropped');
		expect(screen.getByTestId('held-confirmed').textContent).toContain('On:');
		expect(screen.getByTestId('held-now').textContent).toContain('Partly on');
		expect(p.textContent).toContain('install it yourself under another account');
		const box = screen.getByLabelText(
			"I understand this program could read Lodestar's data"
		) as HTMLInputElement;
		expect(box.checked).toBe(false);
		expect((start() as HTMLButtonElement).disabled).toBe(true);
		await fireEvent.click(start());
		expect(posts()).toEqual([]);
		answers['POST /companions/qbittorrent/restart'] = () => reply(202, { id: 'qbittorrent' });
		await fireEvent.click(box);
		await fireEvent.click(start());
		await until(() => expect(posts()).toHaveLength(1));
		// The level the row showed, with the acknowledgement.
		expect(bodies['POST /companions/qbittorrent/restart']).toEqual({
			accept_unsandboxed: true,
			level: 'partial'
		});
		await until(() => expect(document.body.textContent).toContain('Restarting'));
	});
	it('a refusal reads the row again, in plain words, and starts unticked', async () => {
		companions[0] = held();
		answers['POST /companions/qbittorrent/restart'] = () => {
			// This computer went lower meanwhile.
			companions[0] = held({ sandbox: NONE });
			return fail(409, 'sandbox_level_dropped');
		};
		await open();
		await panel();
		await fireEvent.click(
			screen.getByLabelText("I understand this program could read Lodestar's data")
		);
		await fireEvent.click(start());
		await until(() => expect(screen.getByTestId('row-held').dataset.sandboxLevel).toBe('none'));
		expect(screen.getByTestId('held-now').textContent).toContain('Off');
		expect(document.body.textContent).toContain('could read Lodestar');
		const box = screen.getByLabelText(
			"I understand this program could read Lodestar's data"
		) as HTMLInputElement;
		expect(box.checked).toBe(false);
		// The row is read again before the refusal's words show.
		await until(() =>
			expect(screen.getByRole('alert').textContent).toContain('lower than the level')
		);
		expect(screen.getByRole('alert').textContent).not.toContain('sandbox_level_dropped');
		// Held, the row offers no plain Restart: only Start at this level.
		expect(
			within(screen.getByTestId('row-held').closest('li')!).queryByRole('button', {
				name: 'Restart'
			})
		).toBeNull();
	});
	it('a record that cannot be read says so', async () => {
		companions[0] = held({ sandbox: FULL, sandbox_confirmed: null });
		await open();
		await panel();
		expect(screen.getByTestId('held-confirmed').textContent).toContain("can't be read");
		// At full, nothing could read Lodestar's data: the box only confirms the level.
		expect(screen.getByLabelText("I confirm this companion's sandbox level")).toBeTruthy();
	});
	it('a row that is not held shows no panel, and Restart sends no body', async () => {
		companions[0] = row({
			installed: '5.0.0',
			health: 'healthy',
			sandbox_confirmed: 'full',
			held: null
		});
		answers['POST /companions/qbittorrent/restart'] = () => reply(202, { id: 'qbittorrent' });
		await open();
		expect(screen.queryByTestId('row-held')).toBeNull();
		await fireEvent.click(screen.getAllByRole('button', { name: 'Restart' })[0]!);
		await until(() => expect(posts()).toHaveLength(1));
		expect(bodies['POST /companions/qbittorrent/restart']).toBeUndefined();
	});
});

describe('credentials', () => {
	const openCreds = async () => {
		await open();
		await fireEvent.click(screen.getAllByRole('button', { name: 'Passwords and keys' })[0]!);
		await fireEvent.click(await screen.findByRole('button', { name: 'Show' }, { timeout: 10_000 }));
	};
	it('shows a revealed value once and drops it on Hide; the password is never kept', async () => {
		answers['POST /companions/qbittorrent/credentials/webui_password/reveal'] = () =>
			reply(200, { field: 'webui_password', id: 'qbittorrent', value: 'S3cret-value' });
		await openCreds();
		const pw = screen.getByLabelText(/Your Lodestar password/) as HTMLInputElement;
		expect(pw.type).toBe('password');
		await fireEvent.input(pw, { target: { value: 'admin-pass' } });
		await fireEvent.click(screen.getByRole('button', { name: 'Show it' }));
		await until(() =>
			expect(document.querySelector('[data-revealed]')?.textContent).toBe('S3cret-value')
		);
		expect(document.body.textContent).not.toContain('admin-pass');
		await fireEvent.click(screen.getByRole('button', { name: 'Hide' }));
		expect(document.body.textContent).not.toContain('S3cret-value');
		// Showing again asks for the password again; the value is not there until it's sent.
		await fireEvent.click(screen.getByRole('button', { name: 'Show' }));
		expect(document.body.textContent).not.toContain('S3cret-value');
		expect((screen.getByLabelText(/Your Lodestar password/) as HTMLInputElement).value).toBe('');
	});
	it('a wrong password shows words only', async () => {
		answers['POST /companions/qbittorrent/credentials/webui_password/reveal'] = () =>
			fail(401, 'bad_password');
		await openCreds();
		await fireEvent.input(screen.getByLabelText(/Your Lodestar password/), {
			target: { value: 'nope-pass' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Show it' }));
		await until(() => expect(screen.getByText("That password isn't right.")).toBeTruthy());
		expect(document.body.textContent).not.toContain('nope-pass');
	});
	it('a pasted secret goes in a password field, is sent once and is never echoed', async () => {
		companions[0] = row({ refusal: 'guided_only' });
		answers['POST /companions/qbittorrent/paste'] = () => fail(409, 'generated_pending');
		await open();
		await fireEvent.click(screen.getAllByRole('button', { name: 'Passwords and keys' })[0]!);
		const input = (await screen.findByLabelText(
			/Temporary password for qBittorrent/
		)) as HTMLInputElement;
		expect(input.type).toBe('password');
		await fireEvent.input(input, { target: { value: 'tmp-Pass-123' } });
		await fireEvent.click(screen.getByRole('button', { name: 'Save' }));
		await until(() => expect(posts()).toHaveLength(1));
		await until(() => expect(screen.getByText(/new password may already be in use/)).toBeTruthy());
		expect(input.value).toBe('');
		expect(document.body.innerHTML).not.toContain('tmp-Pass-123');
	});
});

describe('logs', () => {
	it('shows a log line as text, never as HTML', async () => {
		answers['GET /companions/qbittorrent/logs'] = () =>
			reply(200, { id: 'qbittorrent', lines: ['<img src=x onerror=alert(1)>', 'ok'] });
		await open();
		await fireEvent.click(screen.getAllByRole('button', { name: 'Logs' })[0]!);
		await until(() => expect(document.querySelector('[data-logs]')).toBeTruthy());
		const pre = document.querySelector('[data-logs]')!;
		expect(pre.textContent).toContain('<img src=x onerror=alert(1)>');
		expect(document.querySelector('img')).toBeNull();
	});
});

describe('remove, regenerate, restart', () => {
	beforeEach(() => {
		answers['GET /companions/qbittorrent/remove'] = () =>
			reply(200, {
				id: 'qbittorrent',
				removed: false,
				deletes: [
					{ kind: 'folder', name: 'companions/qbittorrent' },
					{ kind: 'setting', name: 'companions.qbittorrent.password' }
				]
			});
	});
	it('lists what removal deletes; Cancel sends nothing; Remove echoes only the id', async () => {
		answers['POST /companions/qbittorrent/remove'] = () =>
			reply(200, { id: 'qbittorrent', removed: true, deletes: [] });
		await open();
		await fireEvent.click(screen.getAllByRole('button', { name: 'Remove' })[0]!);
		const dialog = await screen.findByRole('dialog', {}, { timeout: 10_000 });
		expect(dialog.textContent).toContain('companions/qbittorrent');
		expect(dialog.textContent).toContain('companions.qbittorrent.password');
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
		await until(() => expect(screen.queryByRole('dialog')).toBeNull());
		expect(posts()).toEqual([]);
		await fireEvent.click(screen.getAllByRole('button', { name: 'Remove' })[0]!);
		const again = await screen.findByRole('dialog', {}, { timeout: 10_000 });
		await fireEvent.click(within(again).getByRole('button', { name: 'Remove' }));
		await until(() => expect(posts()).toHaveLength(1));
		expect(bodies['POST /companions/qbittorrent/remove']).toEqual({ confirm: 'qbittorrent' });
	});
	it('lists a kept folder as kept, apart from what is deleted', async () => {
		answers['GET /companions/qbittorrent/remove'] = () =>
			reply(200, {
				id: 'qbittorrent',
				removed: false,
				deletes: [
					{ kind: 'folder', name: 'companions/qbittorrent' },
					{ kind: 'kept', name: '/srv/downloads' }
				]
			});
		await open();
		await fireEvent.click(screen.getAllByRole('button', { name: 'Remove' })[0]!);
		const dialog = await screen.findByRole('dialog', {}, { timeout: 10_000 });
		const kept = within(dialog).getByTestId('remove-kept');
		expect(kept.textContent).toBe(
			'Kept: the downloads folder /srv/downloads and everything in it.'
		);
		expect(dialog.textContent).toContain('Folder: companions/qbittorrent');
		expect(dialog.textContent).not.toContain('Saved setting: /srv/downloads');
		expect(dialog.textContent).not.toContain('Folder: /srv/downloads');
	});
	it('Cancel on regenerate sends nothing and an open reveal is dropped when it proceeds', async () => {
		answers['POST /companions/qbittorrent/credentials/webui_password/reveal'] = () =>
			reply(200, { field: 'webui_password', id: 'qbittorrent', value: 'S3cret-value' });
		answers['POST /companions/qbittorrent/credentials/webui_password/regenerate'] = () =>
			reply(202, { id: 'qbittorrent' });
		await open();
		await fireEvent.click(screen.getAllByRole('button', { name: 'Passwords and keys' })[0]!);
		await fireEvent.click(await screen.findByRole('button', { name: 'Show' }, { timeout: 10_000 }));
		await fireEvent.input(screen.getByLabelText(/Your Lodestar password/), {
			target: { value: 'pw' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Show it' }));
		await until(() => expect(document.querySelector('[data-revealed]')).toBeTruthy());
		await fireEvent.click(screen.getByRole('button', { name: 'Make a new one' }));
		const dialog = await screen.findByRole('dialog', {}, { timeout: 10_000 });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
		await until(() => expect(screen.queryByRole('dialog')).toBeNull());
		expect(posts().filter((p) => p.includes('regenerate'))).toEqual([]);
		await fireEvent.click(screen.getByRole('button', { name: 'Make a new one' }));
		const again = await screen.findByRole('dialog', {}, { timeout: 10_000 });
		await fireEvent.click(within(again).getByRole('button', { name: 'Make a new one' }));
		await until(() => expect(posts().filter((p) => p.includes('regenerate'))).toHaveLength(1));
		expect(document.body.textContent).not.toContain('S3cret-value');
	});
	it('Restart posts and says it is restarting', async () => {
		answers['POST /companions/qbittorrent/restart'] = () => reply(202, { id: 'qbittorrent' });
		await open();
		await fireEvent.click(screen.getByRole('button', { name: 'Restart' }));
		await until(() => expect(screen.getByText(/Restarting/)).toBeTruthy());
		expect(posts()).toHaveLength(1);
	});
});

describe('detect, add and templates', () => {
	const added = (seen: string | null, confirmed = false) =>
		row({ runs: 'yours', added: { address: 'http://192.168.1.5:8080', confirmed, seen } });
	it.each([
		['answers', 'Something there answers as qBittorrent would.'],
		['answers_otherwise', 'Something answers there, but not as qBittorrent does.'],
		['no_answer', "Lodestar can't reach it there."],
		[null, 'Not checked yet.'],
		['a_newer_state', 'Not checked yet.']
	])('says what the checks see at the address you added: %s', async (seen, words) => {
		companions[0] = added(seen);
		await open();
		await until(() => expect(document.querySelector('[data-added]')).toBeTruthy());
		const at = document.querySelector('[data-added]')!;
		expect(at.textContent).toContain('http://192.168.1.5:8080');
		expect(at.textContent).toContain(words);
		expect(document.body.textContent).not.toContain('a_newer_state');
	});
	it('says it when an added address answers later, with the screen left open', async () => {
		vi.useFakeTimers({ shouldAdvanceTime: true });
		try {
			companions[0] = added('no_answer');
			await open();
			await until(() => expect(document.querySelector('[data-added="no_answer"]')).toBeTruthy());
			companions[0] = added('answers');
			await vi.advanceTimersByTimeAsync(30_000);
			await until(() => expect(document.querySelector('[data-added="answers"]')).toBeTruthy());
		} finally {
			vi.useRealTimers();
		}
	});
	it('reads an unchecked row often at first, then every 30 seconds, and not in a hidden tab', async () => {
		let count = 0;
		const reads = () => count;
		answers['GET /companions/qbittorrent'] = () => {
			count += 1;
			return reply(200, companions[0]);
		};
		let state: DocumentVisibilityState = 'visible';
		const visible = vi.spyOn(document, 'visibilityState', 'get').mockImplementation(() => state);
		const show = (to: DocumentVisibilityState) => {
			state = to;
			document.dispatchEvent(new Event('visibilitychange'));
		};
		vi.useFakeTimers();
		try {
			companions[0] = added(null);
			render(CompanionsScreen);
			await vi.waitFor(() => expect(document.querySelector('[data-added]')).toBeTruthy());
			await vi.advanceTimersByTimeAsync(30_000);
			expect(reads()).toBe(10);
			await vi.advanceTimersByTimeAsync(60_000);
			expect(reads()).toBe(12);
			show('hidden');
			await vi.advanceTimersByTimeAsync(300_000);
			expect(reads()).toBe(12);
			show('visible');
			expect(reads()).toBe(13);
		} finally {
			vi.useRealTimers();
			visible.mockRestore();
		}
	});
	it('removes an added address once you confirm, and says nothing was removed when it fails', async () => {
		companions[0] = added('no_answer');
		answers['POST /companions/qbittorrent/guided/forget'] = () => fail(409, 'busy');
		await open();
		const press = async (choice: string) => {
			await fireEvent.click(await screen.findByRole('button', { name: 'Remove address' }));
			const dialog = await screen.findByRole('dialog');
			await fireEvent.click(within(dialog).getByRole('button', { name: choice }));
			await until(() => expect(screen.queryByRole('dialog')).toBeNull());
		};
		await press('Cancel');
		expect(posts()).toEqual([]);
		await press('Remove address');
		await until(() => expect(document.body.textContent).toContain('Something else is changing'));
		expect(document.querySelector('[data-added]')).toBeTruthy();
		answers['POST /companions/qbittorrent/guided/forget'] = () => {
			companions[0] = row({});
			return reply(200, { credential_in_use: false, deleted: [], id: 'qbittorrent' });
		};
		await press('Remove address');
		await until(() => expect(document.body.textContent).toContain('Address removed.'));
		expect(bodies['POST /companions/qbittorrent/guided/forget']).toEqual({
			confirm: 'qbittorrent'
		});
		expect(document.querySelector('[data-added]')).toBeNull();
	});
	it('adds a detected companion with the server target, not a guess', async () => {
		answers['POST /companions/detect'] = () =>
			reply(200, {
				found: [{ id: 'qbittorrent', version: '5.0.0', target: { kind: 'container', port: 8080 } }],
				starting: []
			});
		answers['POST /companions/qbittorrent/target'] = () =>
			reply(200, {
				id: 'qbittorrent',
				version: '5.0.0',
				target: { kind: 'container', port: 8080 }
			});
		await open();
		await fireEvent.click(screen.getByRole('button', { name: 'Look for companions' }));
		await fireEvent.click(await screen.findByRole('button', { name: 'Add qBittorrent' }));
		await until(() => expect(bodies['POST /companions/qbittorrent/target']).toBeTruthy());
		expect(bodies['POST /companions/qbittorrent/target']).toEqual({
			kind: 'container',
			port: 8080
		});
	});
	it('a companion still starting is said, not "none found", and can be looked for again', async () => {
		let calls = 0;
		answers['POST /companions/detect'] = () => {
			calls += 1;
			return reply(200, { found: [], starting: ['qbittorrent'] });
		};
		await open();
		await fireEvent.click(screen.getByRole('button', { name: 'Look for companions' }));
		await until(() => expect(document.querySelector('[data-starting]')).toBeTruthy());
		expect(document.querySelector('[data-starting]')?.textContent).toContain(
			'qBittorrent is still starting'
		);
		expect(document.body.textContent).not.toContain('None found.');
		await fireEvent.click(screen.getByRole('button', { name: 'Try again' }));
		await until(() => expect(calls).toBe(2));
	});
	it('a refusal while the companion is still starting offers Try again, which asks again', async () => {
		// As in use: a target detection found, refused while Lodestar's copy is starting.
		const target = { kind: 'loopback', port: 8080 };
		answers['POST /companions/detect'] = () =>
			reply(200, { found: [{ id: 'qbittorrent', version: '5.0.0', target }], starting: [] });
		let calls = 0;
		answers['POST /companions/qbittorrent/target'] = () => {
			calls += 1;
			return calls === 1
				? fail(409, 'companion_starting')
				: reply(200, { id: 'qbittorrent', version: '5.0.0', target });
		};
		await open();
		await fireEvent.click(screen.getByRole('button', { name: 'Look for companions' }));
		await fireEvent.click(await screen.findByRole('button', { name: 'Add qBittorrent' }));
		await until(() => expect(screen.getByText(/still starting/)).toBeTruthy());
		expect(document.body.textContent).not.toContain("didn't answer");
		expect(document.body.textContent).not.toContain('companion_starting');
		await fireEvent.click(screen.getByRole('button', { name: 'Try again' }));
		await until(() => expect(calls).toBe(2));
		expect(bodies['POST /companions/qbittorrent/target']).toEqual(target);
		await until(() => expect(screen.queryByText(/still starting/)).toBeNull());
	});
	it('words a starting companion apart from one that did not answer', () => {
		expect(wordsFor('companion_starting')).toMatch(/still starting/);
		expect(wordsFor('companion_starting')).not.toBe(wordsFor('companion_unreachable'));
	});
	it('a refused address shows words, and an empty form says what is missing', async () => {
		answers['POST /companions/qbittorrent/target'] = () => fail(409, 'address_refused');
		await open();
		await fireEvent.click(screen.getByRole('button', { name: 'Add' }));
		await until(() => expect(screen.getByText('Choose a companion first.')).toBeTruthy());
		expect(posts()).toEqual([]);
		await fireEvent.change(screen.getByLabelText('Companion'), {
			target: { value: 'qbittorrent' }
		});
		await fireEvent.input(screen.getByLabelText(/Address/), {
			target: { value: 'http://10.0.0.5:8080' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Add' }));
		await until(() => expect(screen.getByText("That address can't be used.")).toBeTruthy());
		expect(document.body.textContent).not.toContain('address_refused');
	});
	it('sends the chosen route, warns on direct, and shows the template as text', async () => {
		companions[0] = row({ installed: '5.0.0', templates: ['compose'] });
		answers['POST /companions/qbittorrent/template'] = () =>
			reply(200, { id: 'qbittorrent', kind: 'compose', compose: 'x: <b>y</b>', unraid: [] });
		await open();
		await fireEvent.click(screen.getAllByRole('button', { name: 'Run as its own container' })[0]!);
		await until(() => expect(document.querySelector('[data-direct-warning]')).toBeTruthy());
		await fireEvent.change(screen.getByLabelText('How its traffic leaves'), {
			target: { value: 'gluetun' }
		});
		await until(() => expect(document.querySelector('[data-direct-warning]')).toBeNull());
		await fireEvent.click(screen.getByRole('button', { name: 'Compose service' }));
		await until(() => expect(document.querySelector('pre')?.textContent).toBe('x: <b>y</b>'));
		expect(document.querySelector('pre b')).toBeNull();
		expect(bodies['POST /companions/qbittorrent/template']).toEqual({
			kind: 'compose',
			route: 'gluetun'
		});
	});
	it('says in words that the two folders overlap', async () => {
		companions[0] = row({ installed: '5.0.0', templates: ['compose'] });
		answers['POST /companions/qbittorrent/template'] = () => fail(400, 'folders_overlap');
		await open();
		await fireEvent.click(screen.getAllByRole('button', { name: 'Run as its own container' })[0]!);
		await fireEvent.click(await screen.findByRole('button', { name: 'Compose service' }));
		await until(() =>
			expect(document.body.textContent).toContain(
				'The settings folder and the downloads folder overlap.'
			)
		);
		expect(document.body.textContent).not.toContain('folders_overlap');
	});
	it("sends Lodestar's host data folder, and says in words when it's missing", async () => {
		companions[0] = row({ installed: '5.0.0', templates: ['compose'] });
		let n = 0;
		answers['POST /companions/qbittorrent/template'] = () =>
			n++ === 0
				? reply(400, {
						error: { code: 'data_dir_required', message: 'raw', field: 'data_dir' }
					})
				: reply(200, { id: 'qbittorrent', kind: 'compose', compose: 'x: y', unraid: [] });
		await open();
		await fireEvent.click(screen.getAllByRole('button', { name: 'Run as its own container' })[0]!);
		await fireEvent.click(await screen.findByRole('button', { name: 'Compose service' }));
		await until(() =>
			expect(document.body.textContent).toContain("Enter Lodestar's data folder on the host")
		);
		expect(document.body.textContent).not.toContain('data_dir_required');
		await fireEvent.input(screen.getByLabelText("Lodestar's data folder on the host"), {
			target: { value: '/mnt/cache/appdata/lodestar' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Compose service' }));
		await until(() => expect(document.querySelector('pre')?.textContent).toBe('x: y'));
		expect(bodies['POST /companions/qbittorrent/template']).toEqual({
			kind: 'compose',
			route: 'direct',
			data_dir: '/mnt/cache/appdata/lodestar'
		});
	});
});

describe('states', () => {
	it('says companions are off when the server says so', async () => {
		answers['GET /companions'] = () => fail(503, 'companions_unavailable');
		render(CompanionsScreen);
		await until(() => expect(screen.getByText(/switched off in this copy/)).toBeTruthy());
	});
	it('a failed load offers Try again; a later answer shows the list', async () => {
		let n = 0;
		answers['GET /companions'] = () =>
			n++ === 0 ? fail(500, 'internal') : reply(200, { companions });
		render(CompanionsScreen);
		await until(() => expect(screen.getByText(/couldn't be loaded/)).toBeTruthy());
		await fireEvent.click(screen.getByRole('button', { name: 'Try again' }));
		await until(() => expect(screen.getByRole('heading', { name: 'Prowlarr' })).toBeTruthy());
	});
	it('shows the size in the shared format, with a test id', async () => {
		await open();
		await fireEvent.click(screen.getByRole('button', { name: 'Update' }));
		await screen.findByRole('dialog', {}, { timeout: 10_000 });
		expect(screen.getByTestId('offer-field-3').textContent).toContain('12.0');
	});
});

describe('busy guards, focus and a late error', () => {
	const hold = () => {
		let release: () => void = () => {};
		const gate = new Promise<void>((r) => (release = r));
		return { gate, release };
	};
	it('a second press of Update while the install runs sends nothing more', async () => {
		const { gate, release } = hold();
		answers['POST /companions/qbittorrent/install'] = (() =>
			gate.then(() => reply(200, companions[0]))) as never;
		await open();
		await fireEvent.click(screen.getByRole('button', { name: 'Update' }));
		const dialog = await screen.findByRole('dialog', {}, { timeout: 10_000 });
		const go = within(dialog).getByRole('button', { name: 'Update' });
		await fireEvent.click(go);
		await until(() => expect(posts()).toHaveLength(1));
		await fireEvent.click(go);
		await fireEvent.click(go);
		expect(posts()).toHaveLength(1);
		release();
		await until(() => expect(screen.queryByRole('dialog')).toBeNull());
	});
	it('a second press of Remove while the removal runs sends nothing more', async () => {
		const { gate, release } = hold();
		answers['GET /companions/qbittorrent/remove'] = () =>
			reply(200, {
				id: 'qbittorrent',
				removed: false,
				deletes: [{ kind: 'folder', name: 'companions/qbittorrent' }]
			});
		answers['POST /companions/qbittorrent/remove'] = (() =>
			gate.then(() => reply(200, { id: 'qbittorrent', removed: true, deletes: [] }))) as never;
		await open();
		await fireEvent.click(screen.getAllByRole('button', { name: 'Remove' })[0]!);
		const dialog = await screen.findByRole('dialog', {}, { timeout: 10_000 });
		const go = within(dialog).getByRole('button', { name: 'Remove' });
		await fireEvent.click(go);
		await until(() => expect(posts()).toHaveLength(1));
		await fireEvent.click(go);
		await fireEvent.click(go);
		expect(posts()).toHaveLength(1);
		release();
		await until(() => expect(screen.queryByRole('dialog')).toBeNull());
	});
	it('after an install the row name has focus', async () => {
		await open();
		await fireEvent.click(screen.getByRole('button', { name: 'Update' }));
		const dialog = await screen.findByRole('dialog', {}, { timeout: 10_000 });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Update' }));
		await until(() =>
			expect(document.activeElement).toBe(screen.getByRole('heading', { name: 'qBittorrent' }))
		);
	});
	it('after a removal the row name has focus', async () => {
		answers['GET /companions/qbittorrent/remove'] = () =>
			reply(200, {
				id: 'qbittorrent',
				removed: false,
				deletes: [{ kind: 'folder', name: 'companions/qbittorrent' }]
			});
		answers['POST /companions/qbittorrent/remove'] = () =>
			reply(200, { id: 'qbittorrent', removed: true, deletes: [] });
		await open();
		await fireEvent.click(screen.getAllByRole('button', { name: 'Remove' })[0]!);
		const dialog = await screen.findByRole('dialog', {}, { timeout: 10_000 });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Remove' }));
		await until(() =>
			expect(document.activeElement).toBe(screen.getByRole('heading', { name: 'qBittorrent' }))
		);
	});
	it('an error that arrives after the dialog was closed shows in the row', async () => {
		const { gate, release } = hold();
		answers['POST /companions/qbittorrent/install'] = (() =>
			gate.then(() => fail(409, 'busy'))) as never;
		await open();
		await fireEvent.click(screen.getByRole('button', { name: 'Update' }));
		const dialog = await screen.findByRole('dialog', {}, { timeout: 10_000 });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Update' }));
		await until(() => expect(posts()).toHaveLength(1));
		await fireEvent.keyDown(dialog, { key: 'Escape' });
		await until(() => expect(screen.queryByRole('dialog')).toBeNull());
		release();
		await until(() => expect(screen.getByText(/Something else is changing/)).toBeTruthy());
	});
});

describe('words and copy', () => {
	it('tells the user to remove their own download client first', () => {
		expect(wordsFor('managed_client_in_use')).toMatch(/Remove it in Integrations first/);
		// CMP-05: Prowlarr's own refusal says to keep using your own.
		expect(wordsFor('managed_source_in_use')).toMatch(/uses your own Prowlarr\. Keep using it/);
		expect(wordsFor('sink_refused')).toMatch(/in Integrations or Sources/);
		expect(wordsFor('timed_out')).toMatch(/too long/);
	});
	it('a companion that is not ready has its own words, not unreachable', () => {
		expect(wordsFor('companion_not_ready')).toMatch(/isn't ready yet/);
		expect(wordsFor('companion_not_ready')).not.toBe(wordsFor('companion_unreachable'));
	});
	it('an unexpected failure does not claim nothing changed', () => {
		expect(wordsFor('internal')).not.toMatch(/Nothing was changed/);
	});
	it('a revealed value has a Copy button (old test)', async () => {
		answers['POST /companions/qbittorrent/credentials/webui_password/reveal'] = () =>
			reply(200, { field: 'webui_password', id: 'qbittorrent', value: 'S3cret-value' });
		await open();
		await fireEvent.click(screen.getAllByRole('button', { name: 'Passwords and keys' })[0]!);
		await fireEvent.click(await screen.findByRole('button', { name: 'Show' }, { timeout: 10_000 }));
		await fireEvent.input(screen.getByLabelText(/Your Lodestar password/), {
			target: { value: 'pw' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Show it' }));
		await until(() => expect(screen.getByRole('button', { name: 'Copy' })).toBeTruthy());
	});
	it('a detected companion with no version has no trailing space', async () => {
		answers['POST /companions/detect'] = () =>
			reply(200, {
				found: [{ id: 'qbittorrent', version: null, target: { kind: 'loopback', port: 8080 } }],
				starting: []
			});
		await open();
		await fireEvent.click(screen.getByRole('button', { name: 'Look for companions' }));
		await until(() => expect(document.querySelector('[data-detected] li span')).toBeTruthy());
		expect(document.querySelector('[data-detected] li span')?.textContent?.trim()).toBe(
			'Found qBittorrent'
		);
		expect(document.querySelector('[data-detected] li span')?.textContent).toBe(
			'Found qBittorrent'
		);
	});
});

describe('the Copy button', () => {
	const reveal = async (value = 'S3cret-value') => {
		answers['POST /companions/qbittorrent/credentials/webui_password/reveal'] = () =>
			reply(200, { field: 'webui_password', id: 'qbittorrent', value });
		await fireEvent.click(await screen.findByRole('button', { name: 'Show' }, { timeout: 10_000 }));
		await fireEvent.input(screen.getByLabelText(/Your Lodestar password/), {
			target: { value: 'pw' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Show it' }));
		await until(() => expect(document.querySelector('[data-revealed]')).toBeTruthy());
	};
	const openPanel = async () => {
		await open();
		await fireEvent.click(screen.getAllByRole('button', { name: 'Passwords and keys' })[0]!);
	};
	it('copies the revealed value once, says Copied, and says Copy again after Hide and a new reveal', async () => {
		await openPanel();
		await reveal();
		await fireEvent.click(screen.getByRole('button', { name: 'Copy' }));
		await until(() => expect(screen.getByRole('button', { name: 'Copied' })).toBeTruthy());
		expect(clip.calls).toEqual(['S3cret-value']);
		await fireEvent.click(screen.getByRole('button', { name: 'Hide' }));
		await reveal('Another-value');
		expect(screen.getByRole('button', { name: 'Copy' })).toBeTruthy();
		expect(screen.queryByRole('button', { name: 'Copied' })).toBeNull();
		expect(clip.calls).toEqual(['S3cret-value']);
	});
	it('after a regenerate the label is back to Copy', async () => {
		answers['POST /companions/qbittorrent/credentials/webui_password/regenerate'] = () =>
			reply(202, { id: 'qbittorrent' });
		await openPanel();
		await reveal();
		await fireEvent.click(screen.getByRole('button', { name: 'Copy' }));
		await until(() => expect(screen.getByRole('button', { name: 'Copied' })).toBeTruthy());
		await fireEvent.click(screen.getByRole('button', { name: 'Make a new one' }));
		const dialog = await screen.findByRole('dialog', {}, { timeout: 10_000 });
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Make a new one' }));
		await until(() => expect(document.querySelector('[data-revealed]')).toBeNull());
		await reveal('Fresh-value');
		expect(screen.getByRole('button', { name: 'Copy' })).toBeTruthy();
	});
	it('when nothing could copy it, says so and selects the text', async () => {
		clip.result = 'manual';
		await openPanel();
		await reveal();
		await fireEvent.click(screen.getByRole('button', { name: 'Copy' }));
		await until(() => expect(screen.getByText(/press Ctrl\+C/)).toBeTruthy());
		expect(screen.getByRole('button', { name: 'Copy' })).toBeTruthy();
		expect(getSelection()?.toString()).toBe('S3cret-value');
	});
});
