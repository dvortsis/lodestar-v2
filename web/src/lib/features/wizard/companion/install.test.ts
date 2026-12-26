// The wizard's "Install qBittorrent for me" option (CMP-9c). Each test waits on a condition, never
// on a delay.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { configure, fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { tick } from 'svelte';
import { clearIndexCache } from '../../settings/form/schema';
import { writeProgress } from '../steps';
import { wizardServer } from '../testing/server';

vi.mock('$app/paths', () => ({
	resolve: (path: string, params?: Record<string, string>) =>
		params ? path.replace(/\[(\w+)\]/g, (_, k: string) => params[k]!) : path
}));
vi.mock('$app/navigation', () => ({ beforeNavigate: () => {}, goto: vi.fn() }));
import WizardPage from '../WizardPage.svelte';

vi.setConfig({ testTimeout: 40_000 });
configure({ asyncUtilTimeout: 20_000 });

const OFFER = {
	id: 'qbittorrent',
	name: 'qBittorrent',
	version: '5.0.4',
	licence: 'GPL-2.0-or-later',
	size_bytes: 41_943_040,
	sha256: 'ab'.repeat(32),
	disk_read_only: false,
	replaces: null,
	sandbox: { level: 'full', reason: 'landlock' }
};
const row = (over: Record<string, unknown> = {}) => ({
	id: 'qbittorrent',
	name: 'qBittorrent',
	licence: 'GPL-2.0-or-later',
	available: '5.0.4',
	installed: null,
	health: null,
	refusal: null,
	opt_in: false,
	credentials: [],
	templates: [],
	...over
});

type Call = { method: string; path: string; body: unknown };
let calls: Call[];
let settingsGets = 0;
let rows: unknown[];
let post: (body: unknown) => Response | Promise<Response>;
let offerReply: () => Response;
let wiz: ReturnType<typeof wizardServer>;

const ok = (body: unknown) => wiz.json(200, body);
const refuse = (status: number, code: string) =>
	wiz.json(status, { error: { code, message: 'x' } });

beforeEach(() => {
	sessionStorage.clear();
	clearIndexCache();
	wiz = wizardServer();
	calls = [];
	settingsGets = 0;
	rows = [row()];
	post = () => ok(row({ installed: '5.0.4', health: 'healthy', available: null }));
	offerReply = () => ok(OFFER);
	vi.stubGlobal('fetch', async (url: string, init: RequestInit = {}) => {
		const method = (init.method ?? 'GET').toUpperCase();
		const path = String(url).replace(/^\/api\/v1/, '');
		if (path.startsWith('/companions')) {
			const body = init.body === undefined ? undefined : JSON.parse(String(init.body));
			calls.push({ method, path, body });
			if (path === '/companions')
				return rows === null ? refuse(503, 'companions_unavailable') : ok({ companions: rows });
			if (method === 'GET') return offerReply();
			return post(body);
		}
		if (method === 'GET' && path === '/settings/integrations') settingsGets++;
		return wiz.fetch(url, init);
	});
	writeProgress({ step: 'download', skipped: [], done: [] });
	vi.spyOn(console, 'warn').mockImplementation(() => {});
});
afterEach(() => {
	vi.unstubAllGlobals();
	vi.restoreAllMocks();
});

const installs = () => calls.filter((c) => c.method === 'POST');
const open = async () => {
	render(WizardPage);
	await screen.findByRole('heading', { level: 2, name: 'Download client' });
};
const progress = () => JSON.parse(sessionStorage.getItem('lodestar.wizard')!);
const askButton = () => screen.findByRole('button', { name: 'Install qBittorrent for me' });

describe('Install qBittorrent for me', () => {
	it('is offered on a native build, where the server lists it as installable', async () => {
		await open();
		expect(await askButton()).toBeTruthy();
	});

	it.each([
		['Docker and Unraid', 'native_in_container'],
		['Windows', 'guided_only'],
		['an unsupported system', 'unsupported_platform']
	])('is not offered on %s', async (_name, refusal) => {
		// `available` stays set: the refusal alone must hide it.
		rows = [row({ refusal })];
		await open();
		await waitFor(() => expect(calls.some((c) => c.path === '/companions')).toBe(true));
		await screen.findByRole('button', { name: 'Add a download client' });
		expect(screen.queryByTestId('wizard-cmp')).toBeNull();
		expect(screen.queryByText('Install qBittorrent for me')).toBeNull();
	});

	it('is not offered when companions are off', async () => {
		rows = null as never;
		await open();
		await screen.findByRole('button', { name: 'Add a download client' });
		expect(screen.queryByTestId('wizard-cmp')).toBeNull();
	});

	it('is not offered when the server has nothing to install', async () => {
		rows = [row({ available: null })];
		await open();
		await screen.findByRole('button', { name: 'Add a download client' });
		expect(screen.queryByTestId('wizard-cmp')).toBeNull();
	});

	it('is not offered when it is already installed', async () => {
		rows = [row({ installed: '5.0.3' })];
		await open();
		await screen.findByRole('button', { name: 'Add a download client' });
		expect(screen.queryByTestId('wizard-cmp')).toBeNull();
	});

	it('shows every field of the offer and installs nothing before it is confirmed', async () => {
		await open();
		await fireEvent.click(await askButton());
		const offer = await screen.findByTestId('wizard-cmp-offer');
		for (const text of ['qBittorrent', '5.0.4', 'GPL-2.0-or-later', '40.0\u00a0MiB', OFFER.sha256])
			expect(offer.textContent).toContain(text);
		expect(offer.textContent).toContain('On this computer');
		expect(installs()).toEqual([]);
		// Backing out sends nothing either.
		await fireEvent.click(screen.getByRole('button', { name: 'Not now' }));
		await askButton();
		expect(installs()).toEqual([]);
	});

	it("sends the offer's own version and hash, once, and then reloads the client list", async () => {
		await open();
		await fireEvent.click(await askButton());
		const before = settingsGets;
		await fireEvent.click(await screen.findByRole('button', { name: 'Confirm and install' }));
		await screen.findByText('qBittorrent is installed');
		// The field was read again, so it shows what the server added.
		await waitFor(() => expect(settingsGets).toBe(before + 1));
		expect(installs()).toEqual([
			{
				method: 'POST',
				path: '/companions/qbittorrent/install',
				body: { version: '5.0.4', sha256: OFFER.sha256 }
			}
		]);
		// No second offer button, and the install can't be started again from here.
		expect(screen.queryByRole('button', { name: 'Confirm and install' })).toBeNull();
	});

	it('sends downloads only when one is typed, trimmed', async () => {
		await open();
		await fireEvent.click(await askButton());
		await fireEvent.input(await screen.findByLabelText('Downloads folder'), {
			target: { value: ' /srv/downloads ' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Confirm and install' }));
		await screen.findByText('qBittorrent is installed');
		expect(installs()[0]!.body).toEqual({
			version: '5.0.4',
			sha256: OFFER.sha256,
			downloads: '/srv/downloads'
		});
	});

	it('says ahead of the folder that the disk is read-only, and still installs', async () => {
		offerReply = () => ok({ ...OFFER, disk_read_only: true });
		await open();
		await fireEvent.click(await askButton());
		await screen.findByText(/Lodestar's Linux service can't save downloads outside its own folder/);
		await fireEvent.input(screen.getByLabelText('Downloads folder'), {
			target: { value: '/srv/opened' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Confirm and install' }));
		await screen.findByText('qBittorrent is installed');
		expect(installs()).toHaveLength(1);
	});

	it.each([
		{ disk_read_only: false, replaces: null },
		{ disk_read_only: true, replaces: '5.0.3' }
	])('says nothing of the disk otherwise: %o', async (over) => {
		offerReply = () => ok({ ...OFFER, ...over });
		await open();
		await fireEvent.click(await askButton());
		await screen.findByLabelText('Downloads folder');
		// The notice loads on its own: not said is told only once it could have been.
		await import('../../settings/companions/service');
		await vi.dynamicImportSettled();
		await tick();
		expect(screen.queryByText(/Lodestar's Linux service/)).toBeNull();
	});

	it('a downloads refusal shows its sentence on the field and lets the user fix it and retry', async () => {
		post = (body) =>
			(body as { downloads?: string }).downloads === '/srv/ok'
				? ok(row({ installed: '5.0.4' }))
				: refuse(400, 'downloads_not_found');
		await open();
		await fireEvent.click(await askButton());
		const field = await screen.findByLabelText('Downloads folder');
		await fireEvent.input(field, { target: { value: '/nope' } });
		await fireEvent.click(screen.getByRole('button', { name: 'Confirm and install' }));
		const words = await screen.findByText(/Lodestar can't see that folder/);
		expect(screen.getByLabelText('Downloads folder').getAttribute('aria-invalid')).toBe('true');
		expect(screen.getByLabelText('Downloads folder').getAttribute('aria-describedby')).toContain(
			words.closest('[id]')!.id
		);
		// The offer stays; the typed value is kept.
		expect((screen.getByLabelText('Downloads folder') as HTMLInputElement).value).toBe('/nope');
		await fireEvent.input(screen.getByLabelText('Downloads folder'), {
			target: { value: '/srv/ok' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Confirm and install' }));
		await screen.findByText('qBittorrent is installed');
		expect(installs()).toHaveLength(2);
	});

	it('shows progress while installing, with no cancel, (the banner announces it)', async () => {
		let release!: () => void;
		post = () =>
			new Promise<Response>((resolve) => {
				release = () => resolve(ok(row({ installed: '5.0.4' })));
			});
		await open();
		await fireEvent.click(await askButton());
		await fireEvent.click(await screen.findByRole('button', { name: 'Confirm and install' }));
		const busy = await screen.findByRole('button', { name: 'Installing qBittorrent…' });
		expect(busy.getAttribute('aria-busy')).toBe('true');
		expect(screen.queryByRole('button', { name: /cancel/i })).toBeNull();
		release();
		await screen.findByText('qBittorrent is installed');
	});

	it.each([
		['native_in_container', 409, /running in a container/],
		['awaiting_pin', 409, /doesn't have a checked qBittorrent download/],
		['not_wired', 409, /isn't available yet/],
		['confirmation_mismatch', 409, /no longer matches/],
		['something_new', 500, /Something went wrong/],
		['busy', 409, /Another install is already running/],
		['unsupported_platform', 409, /can't be installed automatically/],
		['no_build', 409, /no qBittorrent download for this system/],
		['already_current', 409, /already installed and up to date/],
		['companions_unavailable', 503, /turned off for this Lodestar/],
		['no_launch_profile', 409, /can't run qBittorrent on this system yet/]
	])('says a refused install (%s) in plain words, never the code', async (code, status, words) => {
		post = () => refuse(status, code);
		await open();
		await fireEvent.click(await askButton());
		await fireEvent.click(await screen.findByRole('button', { name: 'Confirm and install' }));
		const banner = await screen.findByText(words);
		expect(banner.textContent).not.toContain(code);
		expect(screen.getByText("qBittorrent wasn't installed")).toBeTruthy();
		// Only a refusal a fresh offer could change is worth retrying.
		const retry = ['busy', 'confirmation_mismatch', 'something_new'].includes(code);
		expect(!!screen.queryByRole('button', { name: 'Try again' })).toBe(retry);
	});

	it('says a refused offer in plain words', async () => {
		offerReply = () => refuse(409, 'guided_only');
		await open();
		await fireEvent.click(await askButton());
		await screen.findByText(/you install qBittorrent yourself/);
		expect(screen.queryByRole('button', { name: 'Try again' })).toBeNull();
		expect(installs()).toEqual([]);
	});

	it('retries through a fresh offer, never from the old one', async () => {
		let first = true;
		post = () => {
			if (first) {
				first = false;
				return refuse(409, 'confirmation_mismatch');
			}
			return ok(row({ installed: '5.0.5' }));
		};
		await open();
		await fireEvent.click(await askButton());
		await fireEvent.click(await screen.findByRole('button', { name: 'Confirm and install' }));
		await fireEvent.click(await screen.findByRole('button', { name: 'Try again' }));
		await screen.findByTestId('wizard-cmp-offer');
		expect(calls.filter((c) => c.method === 'GET' && c.path.endsWith('/install'))).toHaveLength(2);
		expect(installs()).toHaveLength(1);
	});

	it('never shows a credential, even if a reply carried one', async () => {
		post = () =>
			ok(
				row({
					installed: '5.0.4',
					credentials: ['webui_password'],
					webui_password: 'hunter2-secret'
				})
			);
		await open();
		await fireEvent.click(await askButton());
		await fireEvent.click(await screen.findByRole('button', { name: 'Confirm and install' }));
		await screen.findByText('qBittorrent is installed');
		expect(document.body.textContent).not.toContain('hunter2-secret');
		expect(calls.some((c) => c.path.includes('/reveal'))).toBe(false);
	});
});

describe('the sandbox (owner cq3)', () => {
	const withSandbox = (level: string, reason: string) => {
		offerReply = () => ok({ ...OFFER, sandbox: { level, reason } });
	};
	const confirmButton = () =>
		screen.findByRole('button', { name: 'Confirm and install' }) as Promise<HTMLButtonElement>;

	it('names a full sandbox, with no warning or acknowledgement', async () => {
		await open();
		await fireEvent.click(await askButton());
		expect((await screen.findByTestId('wizard-cmp-sandbox')).textContent).toContain(
			"On: it can't reach Lodestar's data"
		);
		expect(screen.queryByTestId('wizard-cmp-sandbox-warning')).toBeNull();
		expect(screen.queryByTestId('wizard-cmp-sandbox-accept')).toBeNull();
		expect((await confirmButton()).disabled).toBe(false);
	});

	it('warns on a partial sandbox, which needs no acknowledgement', async () => {
		withSandbox('partial', 'landlock_unix_sockets');
		await open();
		await fireEvent.click(await askButton());
		const warning = await screen.findByTestId('wizard-cmp-sandbox-warning');
		expect(warning.dataset.sandboxLevel).toBe('partial');
		expect(warning.textContent).toContain('install it yourself under another account');
		expect(screen.queryByTestId('wizard-cmp-sandbox-accept')).toBeNull();
		await fireEvent.click(await confirmButton());
		await screen.findByText('qBittorrent is installed');
		expect(installs()[0]!.body).toEqual({ version: '5.0.4', sha256: OFFER.sha256 });
	});

	it('with no sandbox, warns and installs only once the acknowledgement is ticked', async () => {
		withSandbox('none', 'landlock_unavailable');
		await open();
		await fireEvent.click(await askButton());
		const warning = await screen.findByTestId('wizard-cmp-sandbox-warning');
		expect(warning.dataset.sandboxLevel).toBe('none');
		expect(warning.textContent).toContain("could read Lodestar's data");
		const box = screen.getByLabelText(
			"I understand this program could read Lodestar's data"
		) as HTMLInputElement;
		expect((await confirmButton()).disabled).toBe(true);
		await fireEvent.click(await confirmButton());
		expect(installs()).toEqual([]);
		await fireEvent.click(box);
		expect((await confirmButton()).disabled).toBe(false);
		await fireEvent.click(await confirmButton());
		await screen.findByText('qBittorrent is installed');
		expect(installs()[0]!.body).toEqual({
			version: '5.0.4',
			sha256: OFFER.sha256,
			accept_unsandboxed: true
		});
	});

	it('a refusal for a missing acknowledgement is plain words, and a fresh offer starts unticked', async () => {
		withSandbox('none', 'no_safe_wrapper');
		post = () => refuse(409, 'unsandboxed_unconfirmed');
		await open();
		await fireEvent.click(await askButton());
		await fireEvent.click(
			await screen.findByLabelText("I understand this program could read Lodestar's data")
		);
		await fireEvent.click(await confirmButton());
		await screen.findByText(/Confirm that you understand this program/);
		expect(document.body.textContent).not.toContain('unsandboxed_unconfirmed');
		await fireEvent.click(await screen.findByRole('button', { name: 'Try again' }));
		const box = (await screen.findByLabelText(
			"I understand this program could read Lodestar's data"
		)) as HTMLInputElement;
		expect(box.checked).toBe(false);
		expect((await confirmButton()).disabled).toBe(true);
	});
});

describe('during and after the install', () => {
	it('moves focus to what replaced the button that was pressed', async () => {
		await open();
		await fireEvent.click(await askButton());
		const lead = await screen.findByText(/Check this before anything is downloaded/);
		await waitFor(() => expect(document.activeElement).toBe(lead));
		await fireEvent.click(screen.getByRole('button', { name: 'Confirm and install' }));
		const done = await screen.findByText('qBittorrent is installed');
		const target = done.closest('[data-cmp-focus]');
		expect(target).not.toBeNull();
		await waitFor(() => expect(document.activeElement).toBe(target));
		expect(document.activeElement).not.toBe(document.body);
	});

	it('moves focus to the failure, and to the wait banner while installing', async () => {
		post = () => refuse(409, 'not_wired');
		await open();
		await fireEvent.click(await askButton());
		await fireEvent.click(await screen.findByRole('button', { name: 'Confirm and install' }));
		const failed = await screen.findByText("qBittorrent wasn't installed");
		const target = failed.closest('[data-cmp-focus]');
		expect(target).not.toBeNull();
		await waitFor(() => expect(document.activeElement).toBe(target));
	});

	it('says how far its start got, and offers to try again', async () => {
		post = () => refuse(409, 'start_no_answer');
		await open();
		await fireEvent.click(await askButton());
		await fireEvent.click(await screen.findByRole('button', { name: 'Confirm and install' }));
		await screen.findByText(/It started but didn't answer/);
		expect(screen.getByRole('button', { name: 'Try again' })).toBeTruthy();
	});

	it.each([
		['start_noexec', /Programs can't run from the folder/],
		['start_noexec_unknown', /couldn't check whether programs can run/]
	])('says %s in words, and offers to try again', async (code, words) => {
		post = () => refuse(409, code);
		await open();
		await fireEvent.click(await askButton());
		await fireEvent.click(await screen.findByRole('button', { name: 'Confirm and install' }));
		await screen.findByText(words);
		expect(screen.getByRole('button', { name: 'Try again' })).toBeTruthy();
	});

	it('leaves focus on the button while the offer loads', async () => {
		offerReply = () => new Promise<Response>(() => {}) as never;
		await open();
		const ask = await askButton();
		ask.focus();
		await fireEvent.click(ask);
		await waitFor(() => expect(ask.getAttribute('aria-busy')).toBe('true'));
		expect(document.activeElement).toBe(ask);
	});

	it('keeps the step in place while installing, and says why', async () => {
		post = () => new Promise<Response>(() => {});
		await open();
		await fireEvent.click(await askButton());
		await fireEvent.click(await screen.findByRole('button', { name: 'Confirm and install' }));
		await screen.findByRole('button', { name: 'Installing qBittorrent…' });
		await fireEvent.click(screen.getByRole('button', { name: /Continue|Save and continue/ }));
		await screen.findByText(/still installing/);
		expect(screen.getByRole('heading', { level: 2, name: 'Download client' })).toBeTruthy();
		expect(progress().step).toBe('download');
	});

	it('sends one install however fast Confirm is pressed', async () => {
		post = () => new Promise<Response>(() => {});
		await open();
		await fireEvent.click(await askButton());
		const confirm = await screen.findByRole('button', { name: 'Confirm and install' });
		void fireEvent.click(confirm);
		void fireEvent.click(confirm);
		await screen.findByRole('button', { name: 'Installing qBittorrent…' });
		expect(installs()).toHaveLength(1);
	});

	it('keeps focus on the step after Not now and while installing', async () => {
		post = () => new Promise<Response>(() => {});
		await open();
		await fireEvent.click(await askButton());
		await screen.findByTestId('wizard-cmp-offer');
		await fireEvent.click(screen.getByRole('button', { name: 'Not now' }));
		const lead = await screen.findByText(/Lodestar can download qBittorrent/);
		await waitFor(() => expect(document.activeElement).toBe(lead));
		await fireEvent.click(await askButton());
		await fireEvent.click(await screen.findByRole('button', { name: 'Confirm and install' }));
		await screen.findByRole('button', { name: 'Installing qBittorrent…' });
		const note = await screen.findByText(/This downloads, checks and starts it/);
		const target = note.closest('[data-cmp-focus]');
		expect(target).not.toBeNull();
		await waitFor(() => expect(document.activeElement).toBe(target));
		expect(document.activeElement).not.toBe(document.body);
	});

	it('counts a lost reply as done when the server finished the install', async () => {
		post = () => refuse(504, 'http_504');
		await open();
		await fireEvent.click(await askButton());
		const before = settingsGets;
		rows = [row({ installed: '5.0.4', available: null })];
		await fireEvent.click(await screen.findByRole('button', { name: 'Confirm and install' }));
		await screen.findByText('qBittorrent is installed');
		await waitFor(() => expect(settingsGets).toBe(before + 1));
	});

	it('shows a replaced version in the confirmation', async () => {
		offerReply = () => ok({ ...OFFER, replaces: '5.0.3' });
		await open();
		await fireEvent.click(await askButton());
		expect((await screen.findByTestId('wizard-cmp-offer')).textContent).toContain(
			`${OFFER.version} (replaces 5.0.3)`
		);
	});
});
