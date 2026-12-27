// Settings → Updates' blocking rules (S-updates): the screen shows only what the server says, a
// failed request keeps the last server state, Cancel sends nothing, a locked value can't change,
// the security toggle follows the server per mode, and the notices appear.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { initLocale } from '$lib/i18n/locale.svelte';
import UpdatesScreen from './UpdatesScreen.svelte';
import { UpdatesStore } from './store.svelte';
import type { Release, Status } from './logic';
import { cannotAuto, noticesOf, safeHttps, securityDefault, securityVisible } from './logic';

const asked = vi.hoisted(() => ({
	answer: 'cancel' as string | null,
	count: 0,
	release: undefined as ((id: string | null) => void) | undefined,
	last: undefined as { title: string; body: string[] } | undefined
}));
vi.mock('../form/dialogs', () => ({
	ask: async (q: { title: string; body: string[] }, signal?: AbortSignal) => {
		asked.count++;
		asked.last = q;
		if (asked.answer !== 'hold') return asked.answer;
		// An open question: it ends only when the screen closes it.
		return new Promise((resolve) => {
			asked.release = resolve;
			signal?.addEventListener('abort', () => resolve(null));
		});
	}
}));
/** The password dialog (security/confirm.ts): a stand-in, or the real one when `real` is set. */
const pw = vi.hoisted(() => ({
	/** The password typed and confirmed; null is Cancel; 'hold' keeps the question open. */
	answer: null as string | null,
	real: false,
	/** Real dialogs opened. */
	realCount: 0,
	count: 0,
	release: undefined as ((password: string) => void) | undefined,
	last: undefined as { title: string; body: string[]; action: string } | undefined,
	/** What `send` threw back to the dialog. */
	refused: [] as unknown[]
}));
vi.mock('../security/confirm', async (original) => {
	const real = await original<typeof import('../security/confirm')>();
	let dismiss: (() => void) | undefined;
	return {
		...real,
		dismissPasswordDialogs: () => {
			dismiss?.();
			real.dismissPasswordDialogs();
		},
		confirmWithPassword: async <T>(q: {
			title: string;
			body: string[];
			action: string;
			send: (password: string) => Promise<T>;
		}): Promise<T | null> => {
			if (pw.real) {
				pw.realCount++;
				return real.confirmWithPassword(q);
			}
			pw.count++;
			pw.last = q;
			const send = (password: string) =>
				q.send(password).catch((e: unknown) => {
					pw.refused.push(e);
					return null;
				});
			if (pw.answer === null) return null;
			if (pw.answer !== 'hold') return send(pw.answer);
			// An open question: it ends when it's confirmed or the screen dismisses it.
			return new Promise<T | null>((resolve) => {
				dismiss = () => resolve(null);
				pw.release = (password) => void send(password).then(resolve);
			});
		}
	};
});
const PW = 'correct horse battery';
const events = vi.hoisted(() => ({
	on: vi.fn<(t: string, h: (e: unknown) => void, on?: { onResync: () => void }) => () => void>(
		() => () => {}
	)
}));
vi.mock('$lib/state/events.svelte', () => ({ events }));
vi.setConfig({ testTimeout: 30_000 });
const until = (check: () => void) => waitFor(check, { timeout: 10_000 });

const release: Release = {
	version: '0.6.0',
	date: 1_700_000_000,
	level: 'fix',
	security: true,
	manual_steps: false,
	migrates: false,
	reindex: false,
	reindex_bytes: 0,
	eligible: false,
	installs_at: null,
	blocked_by: [],
	notes: 'Fixes a crash.',
	notes_url: 'https://github.com/o/r/releases/tag/v0.6.0'
};
const base = (): Status => ({
	capability: { can_install: true, reason: null },
	history: [],
	notices: [],
	pending: null,
	policy: {
		allow_reindex: false,
		held_in_process: false,
		level: 'fixes',
		mode: 'notify',
		next_window_at: null,
		paused_until: null,
		security_fixes: false,
		wait_days: 3,
		window: '02:00-05:00',
		window_zone: 'UTC'
	},
	releases: [],
	rollback: { available: false, lost_torrents: null, to_version: null },
	running: {
		channel: 'stable',
		image_version: null,
		overlay: false,
		revoked_key: false,
		version: '0.5.2',
		withdrawn: false
	},
	status: { checked_at: 1_699_990_000, error: null, next_check_at: null, state: 'ok' },
	unavailable: null
});

let status: Status;
let fields: Record<string, { value: unknown; env: string | null; read_only: boolean }>;
let sent: string[];
let failNext: string | null;
let failStatus = false;
let rollbackAnswer: Response | null = null;
/** Holds the rollback's answer until it resolves. */
let rollbackGate: Promise<void> | null = null;

const reply = (code: number, b: unknown) =>
	new Response(JSON.stringify(b), {
		status: code,
		headers: { 'Content-Type': 'application/json' }
	});

beforeEach(() => {
	initLocale('en');
	status = base();
	fields = {
		mode: { value: 'notify', env: null, read_only: false },
		level: { value: 'fixes', env: null, read_only: false },
		security_fixes: { value: 'auto', env: null, read_only: false }
	};
	sent = [];
	failNext = null;
	failStatus = false;
	rollbackAnswer = null;
	rollbackGate = null;
	asked.answer = 'cancel';
	asked.count = 0;
	pw.answer = null;
	pw.real = false;
	pw.realCount = 0;
	pw.count = 0;
	pw.last = undefined;
	pw.release = undefined;
	pw.refused = [];
	vi.stubGlobal(
		'fetch',
		vi.fn(async (url: string, init: RequestInit = {}) => {
			const path = new URL(url, 'http://x').pathname.replace('/api/v1', '');
			const method = init.method ?? 'GET';
			if (method !== 'GET') sent.push(`${method} ${path} ${init.body ?? ''}`);
			if (method !== 'GET' && failNext === path) {
				failNext = null;
				return reply(500, { error: { code: 'updates_not_saved', message: 'nope' } });
			}
			if (path === '/updates' && method === 'GET' && failStatus)
				return reply(500, { error: { code: 'internal', message: 'down' } });
			if (path === '/updates/rollback' && rollbackGate) await rollbackGate;
			if (path === '/updates/rollback' && rollbackAnswer) return rollbackAnswer.clone();
			if (path === '/system') return reply(200, { deployment: { kind: 'docker' } });
			if (path === '/settings/updates' && method === 'GET')
				return reply(200, { section: 'updates', revision: 1, restart_required: [], fields });
			if (path === '/settings/updates') {
				const patch = JSON.parse(String(init.body));
				for (const [k, v] of Object.entries(patch)) if (fields[k]) fields[k].value = v;
				if (patch.mode) status.policy.mode = patch.mode;
				return reply(200, { section: 'updates', revision: 2, restart_required: [], fields });
			}
			if (path === '/updates/pause') {
				status.policy.paused_until = JSON.parse(String(init.body)).days ? 1_800_000_000 : null;
				return reply(200, status);
			}
			if (path === '/updates/check' || path === '/updates/skip') return reply(200, status);
			return reply(200, status);
		})
	);
});
afterEach(() => {
	vi.unstubAllGlobals();
	document.body.innerHTML = '';
});

const mutations = () => sent.filter((s) => !s.startsWith('GET'));

describe('logic', () => {
	it('security fixes default on under automatic, off under notify, hidden otherwise', () => {
		expect(securityDefault('auto')).toBe(true);
		expect(securityDefault('notify')).toBe(false);
		expect(securityVisible('auto') && securityVisible('notify')).toBe(true);
		expect(securityVisible('off') || securityVisible('image')).toBe(false);
	});
	it('only https links are used', () => {
		expect(safeHttps('https://github.com/o/r')).toBe('https://github.com/o/r');
		for (const bad of ['http://x.test', 'javascript:alert(1)', 'https://u:p@x.test', '', null])
			expect(safeHttps(bad)).toBeNull();
	});
	it('names the reason automatic installs are off', () => {
		const s = base();
		expect(cannotAuto(s as never)).toBeNull();
		s.capability = { can_install: false, reason: 'noexec' };
		expect(cannotAuto(s as never)).toBe('noexec');
	});
	it('lists the three F-updater notices', () => {
		const s = base();
		s.notices = ['check_not_saved', 'updater_unreadable', 'rolled_back'];
		s.policy.held_in_process = true;
		expect(noticesOf(s as never)).toEqual(['updater_unreadable', 'check_not_saved']);
		s.notices = [];
		expect(noticesOf(s as never)).toEqual(['held_in_process']);
	});
	it('lists the refusal for unconfirmed owners as a notice it words, in its place', () => {
		const s = base();
		s.notices = ['something_new', 'rollback_unavailable', 'install_refused_owners'];
		expect(noticesOf(s as never)).toEqual([
			'install_refused_owners',
			'rollback_unavailable',
			'something_new'
		]);
	});
	it('lists the channel-moved notice in its place', () => {
		const s = base();
		s.notices = ['rollback_unavailable', 'channel_moved', 'channel_unavailable'];
		expect(noticesOf(s as never)).toEqual([
			'channel_unavailable',
			'channel_moved',
			'rollback_unavailable'
		]);
	});
	it('lists the no-way-back notice', () => {
		const s = base();
		s.notices = ['something_new', 'rollback_unavailable'];
		expect(noticesOf(s as never)).toEqual(['rollback_unavailable', 'something_new']);
	});
});

describe('the Updates screen', () => {
	it('says up to date only with a response saying so', async () => {
		render(UpdatesScreen);
		expect((await screen.findByTestId('updates-state')).textContent).toContain('up to date');
		document.body.innerHTML = '';
		status.status = { checked_at: null, error: null, next_check_at: null, state: 'idle' };
		render(UpdatesScreen);
		await until(() =>
			expect(screen.getByTestId('updates-state').textContent).toContain('not checked yet')
		);
		expect(screen.getByTestId('updates-state').textContent).not.toContain('up to date');
	});

	it('keeps Off off until the user picks, and says checking contacts GitHub', async () => {
		fields.mode!.value = 'off';
		status.policy.mode = 'off';
		render(UpdatesScreen);
		expect(((await screen.findByTestId('updates-mode-off')) as HTMLInputElement).checked).toBe(
			true
		);
		expect(screen.getByTestId('updates-contacts').textContent).toContain('contacts GitHub');
		expect(screen.queryByTestId('updates-security-toggle')).toBeNull();
		expect(mutations()).toEqual([]);
	});

	it('a failed change leaves the server’s choice on screen with an error', async () => {
		render(UpdatesScreen);
		const off = (await screen.findByTestId('updates-mode-off')) as HTMLInputElement;
		failNext = '/settings/updates';
		await fireEvent.click(off);
		await until(() => expect(screen.getByTestId('updates-error')).toBeTruthy());
		await until(() =>
			expect((screen.getByTestId('updates-mode-notify') as HTMLInputElement).checked).toBe(true)
		);
		expect(off.checked).toBe(false);
	});

	it('a locked value shows its reason and no control changes it', async () => {
		fields.mode!.env = 'LODESTAR_UPDATES';
		render(UpdatesScreen);
		expect((await screen.findByTestId('updates-locked-mode')).textContent).toContain(
			'LODESTAR_UPDATES'
		);
		for (const id of ['off', 'notify', 'auto'])
			expect((screen.getByTestId(`updates-mode-${id}`) as HTMLInputElement).disabled).toBe(true);
		expect(mutations()).toEqual([]);
	});

	it('the security toggle shows the server’s effective value and saves a change', async () => {
		status.policy.security_fixes = true;
		render(UpdatesScreen);
		const t = (await screen.findByTestId('updates-security-toggle')) as HTMLInputElement;
		expect(t.checked).toBe(true);
		await fireEvent.click(t);
		await until(() => expect(mutations().join()).toContain('"security_fixes":"off"'));
	});

	it('Skip asks first: Cancel sends nothing, Skip sends the version', async () => {
		status.releases = [release];
		render(UpdatesScreen);
		const skip = await screen.findByTestId('updates-skip');
		await fireEvent.click(skip);
		await until(() => expect(asked.count).toBe(1));
		expect(mutations()).toEqual([]);
		asked.answer = 'skip';
		await fireEvent.click(skip);
		await until(() => expect(mutations().join()).toContain('/updates/skip'));
		expect(mutations().join()).toContain('0.6.0');
	});

	// Install now is never offered with damaged trust data (the server would refuse it anyway).
	it('offers no Install now with damaged trust data', async () => {
		status.releases = [release];
		status.notices = ['trust_damaged'];
		status.capability = { can_install: false, reason: 'trust_damaged' };
		render(UpdatesScreen);
		expect((await screen.findByTestId('updates-notice-trust_damaged')).textContent).toContain(
			'blocked'
		);
		expect(screen.queryByTestId('updates-install')).toBeNull();
		expect(screen.queryByRole('button', { name: /install now/i })).toBeNull();
		expect(screen.getByTestId('updates-cannot-auto').textContent).toContain('trust data');
	});

	describe('Install now', () => {
		const install = () => fireEvent.click(screen.getByTestId('updates-install'));
		const posts = () => mutations().filter((x) => x.includes('/updates/install'));
		let answer: [number, unknown] | null = null;
		beforeEach(() => {
			answer = null;
			status.releases = [release];
			const inner = globalThis.fetch as unknown as (
				u: string,
				i?: RequestInit
			) => Promise<Response>;
			vi.stubGlobal('fetch', async (u: string, i: RequestInit = {}) => {
				if (new URL(u, 'http://x').pathname.endsWith('/updates/install') && i.method === 'POST') {
					sent.push(`POST /updates/install ${i.body}`);
					return answer ? reply(answer[0], answer[1]) : reply(202, status);
				}
				return inner(u, i);
			});
		});

		it('posts the version, now, and no manual confirmation', async () => {
			render(UpdatesScreen);
			await screen.findByTestId('updates-install');
			await install();
			await until(() => expect(posts()).toHaveLength(1));
			expect(JSON.parse(posts()[0]!.split('/updates/install ')[1]!)).toEqual({
				version: '0.6.0',
				when: 'now',
				confirm_manual: false
			});
			expect(asked.count).toBe(0);
		});

		it('is hidden while an install is under way', async () => {
			status.installing = { version: '0.6.0', when: 'now' };
			render(UpdatesScreen);
			await screen.findByTestId('updates-available');
			expect(screen.queryByTestId('updates-install')).toBeNull();
		});

		it('asks about manual steps: Cancel sends nothing, Install sends the confirmation', async () => {
			status.releases = [{ ...release, manual_steps: true }];
			render(UpdatesScreen);
			await screen.findByTestId('updates-install');
			await install();
			await until(() => expect(asked.count).toBe(1));
			expect(posts()).toHaveLength(0);
			asked.answer = 'install';
			await install();
			await until(() => expect(posts()).toHaveLength(1));
			expect(posts()[0]).toContain('"confirm_manual":true');
		});

		it('is offered in the revoked-key notice, and hidden while a step shows', async () => {
			status.notices = ['revoked_key'];
			render(UpdatesScreen);
			await fireEvent.click(await screen.findByTestId('updates-install-revoked'));
			await until(() => expect(posts()).toHaveLength(1));
			document.body.innerHTML = '';
			// Windows' own code: the same button, and what to do by hand.
			status.notices = ['revoked_key_windows'];
			render(UpdatesScreen);
			expect(
				(await screen.findByTestId('updates-notice-revoked_key_windows')).textContent
			).toContain('run the installer (.msi)');
			expect(screen.getByTestId('updates-install-revoked')).toBeTruthy();
			document.body.innerHTML = '';
			status.notices = [];
			render(UpdatesScreen);
			await screen.findByTestId('updates-install');
			const handler = events.on.mock.calls.findLast((c) => c[0] === 'updates')![1];
			handler({
				state: 'downloading',
				version: '0.6.0',
				bytes_done: 1,
				bytes_total: 2,
				error: null
			});
			await until(() => expect(screen.getByTestId('updates-progress')).toBeTruthy());
			expect(screen.queryByTestId('updates-install')).toBeNull();
			handler({
				state: 'failed',
				version: '0.6.0',
				bytes_done: null,
				bytes_total: null,
				error: 'download_io'
			});
			await until(() =>
				expect(screen.getByTestId('updates-error').textContent).toContain('free disk space')
			);
			expect(screen.getByTestId('updates-install')).toBeTruthy();
		});

		it('keeps Skip while an install is queued, and words an unmapped code generally', async () => {
			status.installing = { version: '0.6.0', when: 'window' };
			render(UpdatesScreen);
			expect(await screen.findByTestId('updates-skip')).toBeTruthy();
			expect(screen.queryByTestId('updates-install')).toBeNull();
			document.body.innerHTML = '';
			status.installing = null;
			answer = [503, { error: { code: 'bin_unavailable', message: 'x' } }];
			render(UpdatesScreen);
			await fireEvent.click(await screen.findByTestId('updates-install'));
			await until(() =>
				expect(screen.getByTestId('updates-error').textContent).toContain("install didn't start")
			);
		});

		it.each([
			[404, 'unknown_version', 'no longer offered'],
			[409, 'version_skipped', 'skipped that version'],
			[409, 'install_unavailable', 'Another update is already running', 'busy'],
			[409, 'install_unavailable', 'trust data is damaged', 'trust_damaged'],
			[409, 'install_unavailable', "couldn't save its update trust data", 'trust_not_saved'],
			[422, 'manual_confirmation_required', 'manual steps'],
			[500, 'updates_not_saved', "wasn't saved"]
		])('shows the %i %s answer and stays usable', async (code, name, text, reason?: string) => {
			const tail = reason ? ` (${reason})` : '';
			answer = [code, { error: { code: name, message: `refused${tail}`, reason } }];
			render(UpdatesScreen);
			await screen.findByTestId('updates-install');
			await install();
			await until(() => expect(screen.getByTestId('updates-error').textContent).toContain(text));
			expect((screen.getByTestId('updates-install') as HTMLButtonElement).disabled).toBe(false);
			expect(screen.getByTestId('updates-skip')).toBeTruthy();
		});

		it("reads install_unavailable's reason from error.reason, never the message", async () => {
			answer = [
				409,
				{
					error: { code: 'install_unavailable', message: 'refused (trust_damaged)', reason: 'busy' }
				}
			];
			render(UpdatesScreen);
			await screen.findByTestId('updates-install');
			await install();
			await until(() =>
				expect(screen.getByTestId('updates-error').textContent).toContain(
					'Another update is already running'
				)
			);
			expect(screen.getByTestId('updates-error').textContent).not.toContain(
				'trust data is damaged'
			);
		});
	});

	it('says when an update has no way back', async () => {
		status.notices = ['rollback_unavailable'];
		render(UpdatesScreen);
		const t = (await screen.findByTestId('updates-notice-rollback_unavailable')).textContent ?? '';
		expect(t).toContain("the installer for it isn't available");
		expect(t).toContain('Take a backup');
	});

	it('says when a Nightly channel now follows Beta', async () => {
		// 1.0 offers no Nightly (owner-decisions §2.113, item 3); the server moved it to Beta.
		status.notices = ['channel_moved'];
		render(UpdatesScreen);
		const n = await screen.findByTestId('updates-notice-channel_moved');
		expect(n.textContent).toContain("doesn't offer");
		expect(n.textContent).toContain('Lodestar follows Beta');
		expect(n.textContent).toContain('LODESTAR_UPDATES_CHANNEL');
		expect(screen.getByText('Now following Beta')).toBeTruthy();
	});

	it('shows the three F-updater notices', async () => {
		status.notices = ['updater_unreadable', 'check_not_saved'];
		render(UpdatesScreen);
		expect(await screen.findByTestId('updates-notice-updater_unreadable')).toBeTruthy();
		expect(screen.getByTestId('updates-notice-check_not_saved')).toBeTruthy();
		document.body.innerHTML = '';
		status.notices = [];
		status.policy.held_in_process = true;
		render(UpdatesScreen);
		expect(await screen.findByTestId('updates-notice-held_in_process')).toBeTruthy();
	});

	it.each([
		['package_managed', 'Update it with the package manager.'],
		['image_mode', 'the image does the updating'],
		['noexec_unknown', 'Update it the way you installed it.']
	])('says what to do with a new version it cannot install (%s)', async (reason, words) => {
		status.releases = [release];
		status.capability = { can_install: false, reason };
		render(UpdatesScreen);
		expect((await screen.findByTestId('updates-when')).textContent).toContain(words);
		expect(screen.queryByTestId('updates-install')).toBeNull();
	});

	it('disables Install automatically with the reason beside it', async () => {
		status.capability = { can_install: false, reason: 'noexec' };
		render(UpdatesScreen);
		expect(((await screen.findByTestId('updates-mode-auto')) as HTMLInputElement).disabled).toBe(
			true
		);
		expect(screen.getByTestId('updates-cannot-auto').textContent).toContain('noexec');
	});

	it('pauses and resumes, and a failed pause keeps the last state', async () => {
		render(UpdatesScreen);
		failNext = '/updates/pause';
		await fireEvent.click(await screen.findByTestId('updates-pause-7'));
		await until(() => expect(screen.getByTestId('updates-error')).toBeTruthy());
		expect(screen.queryByTestId('updates-paused')).toBeNull();
		await fireEvent.click(screen.getByTestId('updates-pause-7'));
		await until(() => expect(screen.getByTestId('updates-paused')).toBeTruthy());
		await fireEvent.click(screen.getByTestId('updates-resume'));
		await until(() => expect(screen.queryByTestId('updates-paused')).toBeNull());
	});

	it('release notes link only to https, in a new tab', async () => {
		status.releases = [release, { ...release, version: '0.5.9', notes_url: 'http://bad.test' }];
		render(UpdatesScreen);
		const a = (await screen.findByRole('link', { name: 'Read on GitHub' })) as HTMLAnchorElement;
		expect(a.getAttribute('rel')).toBe('noopener noreferrer');
		expect(a.target).toBe('_blank');
		expect(screen.getAllByRole('link', { name: 'Read on GitHub' })).toHaveLength(1);
	});

	it('explains the newest rollback, not the oldest', async () => {
		status.notices = ['rolled_back'];
		status.history = [
			{
				at: 1,
				from: '0.4.0',
				level: 'fix',
				lost_torrents: null,
				reason: 'failed',
				result: 'rolled_back',
				version: '0.5.0'
			},
			{
				at: 2,
				from: '0.5.2',
				level: 'fix',
				lost_torrents: null,
				reason: 'selftest',
				result: 'rolled_back',
				version: '0.6.0'
			}
		];
		render(UpdatesScreen);
		const text = (await screen.findByTestId('updates-rolled-back')).textContent ?? '';
		expect(text).toContain('0.6.0');
		expect(text).toContain('failed its health check');
		expect(text).not.toContain("didn't install");
		expect(text).not.toContain('selftest');
		// Never asks for the build that failed again.
		expect(text).toContain('newer than the failed one');
		expect(text).not.toMatch(/try again|reinstall/i);
	});

	it('asks to wait for a newer version after an automatic rollback, not a manual one', async () => {
		status.notices = ['rolled_back'];
		const entry = {
			at: 2,
			from: '0.5.2',
			level: 'fix',
			lost_torrents: null,
			reason: 'selftest',
			result: 'rolled_back',
			version: '0.6.0'
		};
		status.history = [entry];
		const { unmount } = render(UpdatesScreen);
		let text = (await screen.findByTestId('updates-rolled-back')).textContent ?? '';
		expect(text).toContain('newer than the failed one');
		unmount();
		status.history = [{ ...entry, reason: 'manual' }];
		render(UpdatesScreen);
		text = (await screen.findByTestId('updates-rolled-back')).textContent ?? '';
		expect(text).toContain('You rolled Lodestar back');
		expect(text).not.toContain('newer than the failed one');
	});

	it('shows the saved security choice when the status can’t load', async () => {
		fields.mode!.value = 'auto';
		fields.security_fixes!.value = 'off';
		failStatus = true;
		render(UpdatesScreen);
		const t = (await screen.findByTestId('updates-security-toggle')) as HTMLInputElement;
		expect(t.checked).toBe(false);
	});

	it('a failed Check now keeps what was shown, with an error', async () => {
		render(UpdatesScreen);
		const before = (await screen.findByTestId('updates-state')).textContent;
		failNext = '/updates/check';
		await fireEvent.click(screen.getByTestId('updates-check'));
		await until(() => expect(screen.getByTestId('updates-error')).toBeTruthy());
		expect(screen.getByTestId('updates-state').textContent).toBe(before);
	});

	it('a locked level and a locked security choice can’t be changed', async () => {
		fields.mode!.value = 'auto';
		fields.level!.env = 'LODESTAR_UPDATES_LEVEL';
		fields.security_fixes!.env = 'LODESTAR_UPDATES_SECURITY_FIXES';
		render(UpdatesScreen);
		expect(((await screen.findByTestId('updates-level-fixes')) as HTMLInputElement).disabled).toBe(
			true
		);
		expect((screen.getByTestId('updates-security-toggle') as HTMLInputElement).disabled).toBe(true);
		expect(mutations()).toEqual([]);
	});

	it('Clear history: Cancel sends nothing', async () => {
		status.history = [
			{
				at: 1,
				from: '0.5.1',
				level: 'fix',
				lost_torrents: null,
				reason: null,
				result: 'installed',
				version: '0.5.2'
			}
		];
		render(UpdatesScreen);
		await fireEvent.click(await screen.findByTestId('updates-history-clear'));
		await until(() => expect(asked.count).toBe(1));
		expect(mutations()).toEqual([]);
	});

	it('names no version for an install step the server gave none for', async () => {
		let push: (e: unknown) => void = () => {};
		events.on.mockImplementation((_t: string, h: (e: unknown) => void) => {
			push = h;
			return () => {};
		});
		render(UpdatesScreen);
		await screen.findByTestId('updates-state');
		push({ state: 'installing', version: null, bytes_done: null, bytes_total: null, error: null });
		const text = (await screen.findByTestId('updates-progress')).textContent ?? '';
		expect(text).not.toContain('0.5.2');
		expect(text).toContain('Installing an update');
		push({
			state: 'installing',
			version: '0.6.0',
			bytes_done: null,
			bytes_total: null,
			error: null
		});
		await until(() =>
			expect(screen.getByTestId('updates-progress').textContent).toContain('0.6.0')
		);
	});

	it("words a notice code it doesn't know without showing it", async () => {
		status.notices = ['brand_new_code'];
		render(UpdatesScreen);
		expect((await screen.findByTestId('updates-notice-brand_new_code')).textContent).toContain(
			'no explanation'
		);
		expect((await screen.findByTestId('updates-notices')).textContent).not.toContain(
			'brand_new_code'
		);
	});

	it.each([
		['install_kind_unknown', "couldn't tell how it was installed"],
		['data_folder_unchecked', 'default data folder under ProgramData'],
		['brand_new_reason', "This installation can't update itself."]
	])('words the capability reason %s and never shows the code', async (reason, words) => {
		status.capability = { can_install: false, reason };
		render(UpdatesScreen);
		const t = (await screen.findByTestId('updates-cannot-auto')).textContent ?? '';
		expect(t).toContain(words);
		expect(t).not.toContain(reason);
	});

	it('words the install_failed notice and never shows its code', async () => {
		status.notices = ['install_failed'];
		render(UpdatesScreen);
		await until(() => expect(screen.getByTestId('updates-notice-install_failed')).toBeTruthy());
		const banner = screen.getByTestId('updates-notices');
		expect(banner.textContent).toContain("The last update didn't install");
		expect(banner.textContent).toContain('still on the old version');
		expect(banner.textContent).toContain('msiexec.log');
		expect(banner.textContent).not.toContain('install_failed');
	});

	it('words the install_blocked notice as its own, not as install_failed', async () => {
		status.notices = ['install_blocked'];
		render(UpdatesScreen);
		await until(() => expect(screen.getByTestId('updates-notice-install_blocked')).toBeTruthy());
		const banner = screen.getByTestId('updates-notices');
		expect(banner.textContent).toContain('The update is waiting');
		expect(banner.textContent).toContain("wouldn't start the Lodestar service");
		expect(banner.textContent).toContain('Nothing changed');
		expect(banner.textContent).toContain('unless you switch updates off or pause them first');
		expect(banner.textContent).not.toContain("The last update didn't install");
		expect(banner.textContent).not.toContain('msiexec.log');
		expect(banner.textContent).not.toContain('install_blocked');
		expect(screen.queryByTestId('updates-notice-install_failed')).toBeNull();
	});

	it('words install_blocked_off for updates already Off, with the way to cancel', async () => {
		status.notices = ['install_blocked_off'];
		render(UpdatesScreen);
		await until(() =>
			expect(screen.getByTestId('updates-notice-install_blocked_off')).toBeTruthy()
		);
		const banner = screen.getByTestId('updates-notices');
		expect(banner.textContent).toContain('The update is waiting');
		expect(banner.textContent).toContain('even with updates Off');
		expect(banner.textContent).toContain('set updates to Check and notify, then back to Off');
		expect(banner.textContent).not.toContain('switch updates off or pause them');
		expect(banner.textContent).not.toContain('install_blocked_off');
	});

	it('words install_refused_owners as its own notice, with the next step, as status text', async () => {
		status.notices = ['install_refused_owners'];
		render(UpdatesScreen);
		const words = await screen.findByTestId('updates-notice-install_refused_owners');
		const banner = words.closest('[role="status"]');
		expect(banner).not.toBeNull();
		const t = banner?.textContent ?? '';
		expect(t).toContain('Warning');
		expect(t).toContain("Lodestar didn't install the update");
		expect(t).toContain('Nothing was installed or changed');
		expect(t).toContain("couldn't confirm which account owns some running programs");
		expect(t).toContain('Select Install now to try again');
		expect(t).toContain('Windows Logs → Application');
		expect(t).toContain('Lodestar update helper, event ID 900');
		expect(t).not.toContain('install_refused_owners');
		expect(t).not.toContain('owners_unconfirmed');
		expect(t).not.toContain('no explanation');
		expect(t).not.toContain('msiexec.log');
		expect(screen.queryByTestId('updates-notice-install_failed')).toBeNull();
	});

	it('words install_refused_owners in Chinese', async () => {
		initLocale('zh');
		status.notices = ['install_refused_owners'];
		render(UpdatesScreen);
		const words = await screen.findByTestId('updates-notice-install_refused_owners');
		const t = words.closest('[role="status"]')?.textContent ?? '';
		expect(t).toContain('警告');
		expect(t).toContain('Lodestar 没有安装此更新');
		expect(t).toContain('没有安装或更改任何内容');
		expect(t).toContain('请选择“立即安装”再试一次');
		expect(t).toContain('事件 ID 为 900');
		expect(t).not.toContain('install_refused_owners');
		expect(t).not.toContain("Lodestar didn't install the update");
	});

	it('still shows a notice code it has no words for, in general words', async () => {
		status.notices = ['some_future_notice'];
		render(UpdatesScreen);
		await until(() => expect(screen.getByTestId('updates-notice-some_future_notice')).toBeTruthy());
		const banner = screen.getByTestId('updates-notices');
		expect(banner.textContent).toContain('Update notice');
		expect(banner.textContent).toContain('has no explanation for it');
	});

	it.each([
		['fixture', 'sample data'],
		['network', "couldn't start its updater"],
		['windows_helper', "isn't available on this platform"],
		['brand_new', 'no update engine']
	])('words the no-engine banner for %s without the code', async (why, words) => {
		status.unavailable = why as never;
		render(UpdatesScreen);
		const t = (await screen.findByTestId('updates-unavailable')).textContent ?? '';
		expect(t).toContain(words);
		expect(t).not.toContain(why);
	});

	it.each([
		['network', "couldn't reach the update server"],
		['bad_signature', "signature didn't check out"],
		['revoked_key', "signature didn't check out"],
		['redirect_refused', "somewhere it doesn't trust"],
		['bin_unavailable', "can't write update files"],
		['newer_format', 'needs a newer version of Lodestar'],
		['brand_new_code', "check didn't complete"]
	])('words a failed check (%s) without the code', async (code, words) => {
		status.status = { ...status.status, state: 'failed', error: code };
		render(UpdatesScreen);
		const t = (await screen.findByTestId('updates-state')).textContent ?? '';
		expect(t).toContain(words);
		expect(t).not.toContain(code);
	});

	it.each([
		['selftest', 'failed its health check'],
		['failed', 'kept failing to start'],
		['no_space', 'free disk space'],
		['brand_new_code', null]
	])('words a history reason (%s) and never shows the code', async (reason, words) => {
		status.history = [
			{
				version: '0.5.1',
				from: '0.5.0',
				level: null,
				at: 1_700_000_000,
				result: 'rolled_back',
				reason,
				lost_torrents: null
			},
			{
				version: '0.5.2',
				from: '0.5.0',
				level: null,
				at: 1_700_000_100,
				result: 'odd_result',
				reason: null,
				lost_torrents: null
			}
		];
		render(UpdatesScreen);
		const rows = await screen.findAllByTestId('updates-history-row');
		const t = rows.map((r) => r.textContent ?? '').join('|');
		if (words) expect(t).toContain(words);
		else expect(rows[0]?.textContent).not.toContain(':');
		expect(t).not.toContain(reason);
		expect(t).not.toContain('odd_result');
	});

	it.each([
		['the older', 0, 1],
		['the newer', 1, 0]
	])('of two refreshes at once the newer answer wins, %s one first', async (_, first, second) => {
		const answers: ((version: string) => void)[] = [];
		vi.mocked(fetch).mockImplementation(
			() =>
				new Promise((resolve) =>
					answers.push((version) =>
						resolve(reply(200, { ...status, running: { ...status.running, version } }))
					)
				)
		);
		const store = new UpdatesStore();
		const asked = [store.refresh(), store.refresh()];
		await until(() => expect(answers).toHaveLength(2));
		const versions = ['1.0.0', '2.0.0'];
		answers[first]!(versions[first]!);
		await asked[first];
		expect(store.status!.running.version).toBe(versions[first]);
		answers[second]!(versions[second]!);
		await asked[second];
		expect(store.status!.running.version).toBe('2.0.0');
	});

	describe('Roll back', () => {
		const offer = () => {
			status.rollback = { available: true, lost_torrents: 3, reason: null, to_version: '0.5.0' };
		};
		const refuse = (code: string, reason?: string) =>
			(rollbackAnswer = reply(409, { error: { code, message: 'x', reason } }));

		it('is hidden when unavailable', async () => {
			status.rollback = {
				available: false,
				lost_torrents: null,
				reason: 'busy',
				to_version: null
			};
			render(UpdatesScreen);
			await screen.findByTestId('updates-state');
			expect(screen.queryByTestId('updates-rollback')).toBeNull();
		});

		it('names the previous version; Cancel sends nothing', async () => {
			offer();
			render(UpdatesScreen);
			const b = await screen.findByTestId('updates-rollback');
			expect(b.textContent).toContain('0.5.0');
			await fireEvent.click(b);
			await until(() => expect(pw.count).toBe(1));
			expect(mutations()).toEqual([]);
		});

		it('Confirm sends confirm: true and the password', async () => {
			offer();
			pw.answer = PW;
			render(UpdatesScreen);
			await fireEvent.click(await screen.findByTestId('updates-rollback'));
			await until(() =>
				expect(mutations()).toEqual([`POST /updates/rollback {"confirm":true,"password":"${PW}"}`])
			);
		});

		/** What `updates` says once the helper refused, or never answered. */
		const failed = (error: string, version = '0.5.2') =>
			events.on.mock.calls.findLast((c) => c[0] === 'updates')![1]({
				state: 'failed',
				version,
				bytes_done: null,
				bytes_total: null,
				error
			});

		it.each([
			['busy', 'another rollback is still under way', '另一次回滚'],
			['no_previous_version', 'No earlier version is kept', '早期版本'],
			['snapshot_missing', 'The snapshot of your data', '数据快照'],
			['io', "couldn't read or write its update files", '无法读写'],
			['a_newer_code', "a reason this version of Lodestar doesn't describe", '未说明的原因'],
			['request_stale', "a reason this version of Lodestar doesn't describe", '未说明的原因'],
			['helper_unanswered', 'never answered', '没有回应'],
			['rollback_halted', 'The reason is in updates\\result.json', 'updates\\result.json']
		])(
			'an accepted rollback that ends as %s says it did not happen, and why',
			async (code, en, zh) => {
				offer();
				render(UpdatesScreen);
				await screen.findByTestId('updates-rollback');
				failed(code);
				const text = () => screen.getByTestId('updates-error').textContent ?? '';
				await until(() => expect(text()).toContain(en));
				expect(text()).toMatch(/^The rollback didn't happen, and nothing was changed\. /);
				expect(text()).not.toContain(code);
				expect(text()).not.toContain('install failed');
				document.body.innerHTML = '';
				initLocale('zh');
				render(UpdatesScreen);
				await screen.findByTestId('updates-rollback');
				failed(code);
				await until(() => expect(text()).toContain(zh));
				expect(text()).toMatch(/^回滚没有进行，也没有任何更改。/);
			}
		);

		const words = () => screen.getByTestId('updates-error').textContent ?? '';

		const step = (state: string, version = '0.6.0') =>
			events.on.mock.calls.findLast((c) => c[0] === 'updates')![1]({
				state,
				version,
				bytes_done: null,
				bytes_total: null,
				error: null
			});

		it('a rollback that waits for Windows has a notice, no error, and ends Restarting', async () => {
			offer();
			render(UpdatesScreen);
			await screen.findByTestId('updates-rollback');
			step('restarting', '0.5.0');
			await until(() => expect(screen.getByTestId('updates-progress')).toBeTruthy());
			status.notices = ['rollback_pending'];
			failed('rollback_pending');
			const notice = await screen.findByTestId('updates-notice-rollback_pending');
			expect(notice.textContent).toBe('Restart Windows, and it finishes by itself.');
			expect(screen.queryByTestId('updates-progress')).toBeNull();
			expect(screen.queryByTestId('updates-error')).toBeNull();
		});

		it('an install Windows wouldn’t start has its notice alone; one nobody answers says so', async () => {
			offer();
			render(UpdatesScreen);
			await screen.findByTestId('updates-rollback');
			step('installing');
			await until(() => expect(screen.getByTestId('updates-progress')).toBeTruthy());
			status.notices = ['install_blocked'];
			failed('install_blocked', '0.6.0');
			await screen.findByTestId('updates-notice-install_blocked');
			expect(screen.queryByTestId('updates-progress')).toBeNull();
			expect(screen.queryByTestId('updates-error')).toBeNull();
			failed('helper_unanswered', '0.6.0');
			await until(() => expect(words()).toContain('may still install the update'));
		});

		it('an install that Windows has to finish says so, and is no failure', async () => {
			offer();
			render(UpdatesScreen);
			await screen.findByTestId('updates-rollback');
			step('installing');
			await until(() => expect(screen.getByTestId('updates-progress')).toBeTruthy());
			status.notices = ['install_restart'];
			status.releases = [
				{ ...release, blocked_by: [{ code: 'capability', reason: 'helper_busy' }] }
			];
			failed('install_restart', '0.6.0');
			const notice = await screen.findByTestId('updates-notice-install_restart');
			expect(screen.queryByTestId('updates-install')).toBeNull();
			expect(screen.getByTestId('updates-skip')).toBeTruthy();
			// A newer version can be on offer by then, so this line doesn't call it "it".
			expect(screen.getByTestId('updates-when').textContent?.trim()).toBe(
				"Restart Windows first, to finish the update that's already installed."
			);
			expect(notice.textContent).toBe('Restart Windows to finish it.');
			expect(screen.queryByTestId('updates-progress')).toBeNull();
			expect(screen.queryByTestId('updates-error')).toBeNull();
		});

		it.each([
			[['install_restart'], []],
			[[], [{ code: 'capability', reason: 'helper_busy' }]]
		])('Install now stays with only one of notice and reason (%j, %j)', async (notices, by) => {
			status.notices = notices;
			status.releases = [{ ...release, blocked_by: by }];
			render(UpdatesScreen);
			expect(await screen.findByTestId('updates-install')).toBeTruthy();
			expect(screen.getByTestId('updates-when').textContent).toContain('Waits for you');
		});

		it('a new try ends what the last one said', async () => {
			offer();
			render(UpdatesScreen);
			await screen.findByTestId('updates-rollback');
			step('installing');
			await until(() => expect(screen.getByTestId('updates-progress')).toBeTruthy());
			failed('refused', '0.6.0');
			await until(() => expect(words()).toMatch(/^The install failed\. /));
			expect(screen.queryByTestId('updates-progress')).toBeNull();
			step('downloading');
			await until(() => expect(screen.queryByTestId('updates-error')).toBeNull());
		});

		it.each(['restarting', 'done', 'rolled_back'])(
			'a refusal goes when a rollback started elsewhere goes on (%s)',
			async (state) => {
				offer();
				render(UpdatesScreen);
				await screen.findByTestId('updates-rollback');
				failed('busy');
				await until(() => expect(words()).toMatch(/^The rollback didn't happen/));
				events.on.mock.calls.findLast((c) => c[0] === 'updates')![1]({
					state,
					version: '0.5.2',
					bytes_done: null,
					bytes_total: null,
					error: null
				});
				await until(() => expect(screen.queryByTestId('updates-error')).toBeNull());
			}
		);

		it('a failed check is no failed install, and leaves the refusal', async () => {
			offer();
			render(UpdatesScreen);
			await screen.findByTestId('updates-rollback');
			const check = (notice: string) => {
				status.notices = [notice];
				events.on.mock.calls.findLast((c) => c[0] === 'updates')![1]({
					state: 'failed',
					version: null,
					bytes_done: null,
					bytes_total: null,
					error: 'unreachable'
				});
				return screen.findByTestId(`updates-notice-${notice}`);
			};
			await check('clock_behind');
			expect(screen.queryByTestId('updates-error')).toBeNull();
			failed('busy');
			await until(() => expect(words()).toMatch(/^The rollback didn't happen/));
			await check('clock_ahead');
			expect(words()).toMatch(/^The rollback didn't happen.*another rollback/);
		});

		const opened = async () => {
			offer();
			const store = new UpdatesStore();
			store.start();
			await until(() => expect(store.loading).toBe(false));
			return store;
		};

		it('a refresh that fails leaves the refusal', async () => {
			const store = await opened();
			vi.mocked(fetch).mockImplementation(async () => new Response('{}', { status: 500 }));
			failed('busy');
			await store.refresh();
			expect([store.error, store.reason]).toEqual(['rollback_refused', 'busy']);
			// Without a refusal, it says so.
			step('downloading');
			await store.refresh();
			expect(store.error).toBe('load');
		});

		it('an older refresh that fails says nothing over a newer answer', async () => {
			const store = await opened();
			const real = vi.mocked(fetch).getMockImplementation()!;
			let fail = () => {};
			vi.mocked(fetch).mockImplementationOnce(async () => {
				await new Promise<void>((go) => (fail = go));
				return new Response('{}', { status: 500 });
			});
			const older = store.refresh();
			vi.mocked(fetch).mockImplementation(real);
			await store.refresh();
			fail();
			await older;
			expect(store.error).toBeNull();
		});

		it.each(['install_restart', 'install_blocked'])(
			'what the helper says later ends "never answered" (%s)',
			async (code) => {
				const store = await opened();
				failed('helper_unanswered', '0.6.0');
				expect(store.error).toBe('install_failed');
				failed(code, '0.6.0');
				expect(store.error).toBeNull();
			}
		);

		it('a refusal goes when another version runs', async () => {
			offer();
			render(UpdatesScreen);
			await screen.findByTestId('updates-rollback');
			status.notices = ['clock_behind'];
			failed('busy');
			// The refresh the event asked for has landed: the notice came with it.
			await screen.findByTestId('updates-notice-clock_behind');
			await until(() => expect(words()).toMatch(/^The rollback didn't happen/));
			// The stream was lost over the restart: only the status says so.
			status.running.version = '0.5.0';
			events.on.mock.calls.findLast((c) => c[0] === 'updates')![2]!.onResync();
			await until(() => expect(screen.queryByTestId('updates-error')).toBeNull());
		});

		it('a refusal that comes before the first status is no failed install', async () => {
			offer();
			let answer = () => {};
			const real = vi.mocked(fetch).getMockImplementation()!;
			vi.mocked(fetch).mockImplementation(async (url, init) => {
				if (String(url).endsWith('/updates') && (init?.method ?? 'GET') === 'GET')
					await new Promise<void>((go) => (answer = go));
				return real(url, init);
			});
			render(UpdatesScreen);
			await until(() => expect(events.on).toHaveBeenCalled());
			failed('snapshot_missing');
			vi.mocked(fetch).mockImplementation(real);
			answer();
			await until(() => expect(words()).toMatch(/^The rollback didn't happen/));
		});

		it('a failed install goes once that version runs, with no event to say so', async () => {
			offer();
			render(UpdatesScreen);
			await screen.findByTestId('updates-rollback');
			failed('io', '0.6.0');
			await until(() => expect(words()).toMatch(/^The install failed\. /));
			// Tried again elsewhere, it worked; the stream was lost over the restart.
			status.running.version = '0.6.0';
			events.on.mock.calls.findLast((c) => c[0] === 'updates')![2]!.onResync();
			await until(() => expect(screen.queryByTestId('updates-error')).toBeNull());
		});

		it.each(['not_candidate', 'unknown_version', 'version_skipped'])(
			'an install of the running version refused as %s is no rollback',
			async (code) => {
				offer();
				render(UpdatesScreen);
				await screen.findByTestId('updates-rollback');
				failed(code);
				await until(() => expect(words()).toMatch(/^The install failed\. /));
			}
		);

		it('the password dialog says what happens and the call carries the password', async () => {
			offer();
			pw.real = true;
			render(UpdatesScreen);
			await fireEvent.click(await screen.findByTestId('updates-rollback'));
			const input = (await screen.findByTestId('password-dialog-input', undefined, {
				timeout: 10_000
			})) as HTMLInputElement;
			expect(screen.getByTestId('password-dialog-body-0').textContent).toContain(
				'restart on the previous version (0.5.0)'
			);
			expect(screen.getByTestId('password-dialog-confirm').textContent).toContain(
				'Roll back to 0.5.0'
			);
			expect(screen.getByTestId('password-dialog-body-1').textContent).toBe(
				"Version 0.5.0 can't limit crawling to a VPN interface: it uses any route. If you use a VPN, turn on its kill switch first. It also doesn't know some newer settings; they apply again when you update."
			);
			expect(mutations()).toEqual([]);
			await fireEvent.input(input, { target: { value: PW } });
			await fireEvent.click(screen.getByTestId('password-dialog-confirm'));
			await until(() =>
				expect(mutations()).toEqual([`POST /updates/rollback {"confirm":true,"password":"${PW}"}`])
			);
		});

		it('says the key was replaced first, then what the version lacks', async () => {
			offer();
			status.rollback = { ...status.rollback, revoked_key: true, restores_store: true };
			pw.real = true;
			render(UpdatesScreen);
			await fireEvent.click(await screen.findByTestId('updates-rollback'));
			await screen.findByTestId('password-dialog-body-0');
			const body = screen.getAllByTestId(/^password-dialog-body-/).map((p) => p.textContent);
			expect(body).toHaveLength(4);
			expect(body[1]).toContain('The key that signed 0.5.0 has been replaced.');
			expect(body[2]).toContain("Version 0.5.0 can't limit crawling to a VPN interface");
			expect(body[3]).toBe('This removes 3 torrents added since then.');
			await fireEvent.click(screen.getByTestId('password-dialog-cancel'));
			await until(() => expect(screen.queryByTestId('password-dialog-input')).toBeNull());
		});

		it.each([
			['0.6.0', null],
			['0.10.2', null],
			['image', null],
			[
				'0.5.1',
				"Version 0.5.1 can't limit crawling to a VPN interface: it uses any route. If you use a VPN, turn on its kill switch first. It also doesn't know some newer settings; they apply again when you update."
			]
		])('to %s, the dialog says what stays and what that version lacks', async (to, lacks) => {
			offer();
			status.rollback = { ...status.rollback, restores_store: true, to_version: to };
			pw.real = true;
			render(UpdatesScreen);
			await fireEvent.click(await screen.findByTestId('updates-rollback'));
			const first = await screen.findByTestId('password-dialog-body-0');
			expect(first.textContent).toContain(
				'Your settings, sources, connected apps, companions, workers and filter rules stay as they are now. Child-safety rules you switched off since come back on.'
			);
			const body = screen.getAllByTestId(/^password-dialog-body-/).map((p) => p.textContent);
			expect(body.slice(1)).toEqual([
				...(lacks ? [lacks] : []),
				'This removes 3 torrents added since then.'
			]);
			await fireEvent.click(screen.getByTestId('password-dialog-cancel'));
			await until(() => expect(screen.queryByTestId('password-dialog-input')).toBeNull());
			expect(mutations()).toEqual([]);
		});

		// The container image's version does the restore: 0.6.1 keeps some settings, 1.0 every choice.
		it.each<[image: string | null, to: string, restores: boolean | undefined, says: string[]]>([
			['0.6.0', '0.6.1', true, ['all', 'check']],
			['0.6.0', '0.6.1', undefined, ['all', 'check']],
			['0.6.0', '0.6.1', false, []],
			['0.6.0', 'image', true, ['all', 'check']],
			['0.5.1', 'image', true, ['all', 'lacks']],
			['0.5.1', '0.6.1', true, ['all', 'check']],
			['0.6.1', '0.6.2', true, ['most']],
			['0.6.1', 'image', undefined, ['most']],
			['0.6.10', '0.6.11', true, ['most']],
			['0.10.0', '0.10.1', true, ['most']],
			['1.0.0', '1.0.1', true, ['library']],
			['1.0.0', 'image', undefined, ['library']],
			[null, '0.6.1', true, ['library']],
			[null, '0.6.1', undefined, ['library']],
			[null, '0.5.1', true, ['library', 'lacks']]
		])('image %s, back to %s, restoring %s: it says %j', async (image, to, restores, says) => {
			offer();
			status.running = { ...status.running, image_version: image };
			status.rollback = {
				...status.rollback,
				to_version: to,
				...(restores === undefined ? {} : { restores_store: restores })
			};
			pw.real = true;
			render(UpdatesScreen);
			await fireEvent.click(await screen.findByTestId('updates-rollback'));
			await screen.findByTestId('password-dialog-body-0');
			const body = screen
				.getAllByTestId(/^password-dialog-body-/)
				.map((p) => p.textContent)
				.join('\n');
			const texts = {
				all: 'settings and data changed since then are lost',
				most: 'most settings go back to what they were',
				library:
					'alerts, collections, marks on torrents and API keys added since then are lost. Your settings,',
				check: 'Check VPN interface in Settings afterwards.',
				lacks: `Version ${to === 'image' ? image : to} can't limit crawling to a VPN interface`
			};
			const said = Object.entries(texts).filter(([, text]) => body.includes(text));
			expect(said.map(([name]) => name)).toEqual(says);
			await fireEvent.click(screen.getByTestId('password-dialog-cancel'));
			await until(() => expect(screen.queryByTestId('password-dialog-input')).toBeNull());
		});

		it("says when the previous version's signing key was replaced since", async () => {
			offer();
			(status.rollback as Record<string, unknown>).revoked_key = true;
			pw.real = true;
			render(UpdatesScreen);
			await fireEvent.click(await screen.findByTestId('updates-rollback'));
			await screen.findByTestId('password-dialog-input', undefined, { timeout: 10_000 });
			expect(screen.getByTestId('password-dialog-body-1').textContent).toContain(
				'The key that signed 0.5.0 has been replaced.'
			);
		});

		it('the password dialog: Cancel sends nothing', async () => {
			offer();
			pw.real = true;
			render(UpdatesScreen);
			await fireEvent.click(await screen.findByTestId('updates-rollback'));
			await fireEvent.click(
				await screen.findByTestId('password-dialog-cancel', undefined, { timeout: 10_000 })
			);
			await until(() => expect(screen.queryByTestId('password-dialog-input')).toBeNull());
			expect(mutations()).toEqual([]);
		});

		it('a second press while the dialog is open asks nothing more', async () => {
			offer();
			pw.answer = 'hold';
			render(UpdatesScreen);
			await fireEvent.click(await screen.findByTestId('updates-rollback'));
			await until(() => expect(pw.count).toBe(1));
			await fireEvent.click(screen.getByTestId('updates-rollback'));
			// A second question would show up within microtasks; no timer needed.
			for (let i = 0; i < 50; i++) await Promise.resolve();
			expect(pw.count).toBe(1);
			pw.release?.(PW);
			await until(() =>
				expect(mutations()).toEqual([`POST /updates/rollback {"confirm":true,"password":"${PW}"}`])
			);
			expect(pw.count).toBe(1);
		});

		it('an accepted rollback that changes the status asks nothing more', async () => {
			status.rollback = {
				available: true,
				lost_torrents: 3,
				reason: null,
				restores_store: true,
				to_version: '0.5.0'
			};
			// The 202's status has no `restores_store`: the question's words would change.
			rollbackAnswer = reply(202, {
				...status,
				rollback: { available: true, lost_torrents: null, reason: null, to_version: '0.5.0' }
			});
			pw.real = true;
			render(UpdatesScreen);
			await fireEvent.click(await screen.findByTestId('updates-rollback'));
			const input = await screen.findByTestId('password-dialog-input', undefined, {
				timeout: 10_000
			});
			await fireEvent.input(input, { target: { value: PW } });
			await fireEvent.click(screen.getByTestId('password-dialog-confirm'));
			await until(() => expect(screen.queryByTestId('password-dialog-input')).toBeNull());
			// A second dialog would open within microtasks; no timer needed.
			for (let i = 0; i < 50; i++) await Promise.resolve();
			expect(pw.realCount).toBe(1);
			expect(screen.queryByTestId('password-dialog-input')).toBeNull();
			expect(mutations()).toEqual([`POST /updates/rollback {"confirm":true,"password":"${PW}"}`]);
		});

		it('a status change while the password is on its way keeps the dialog open', async () => {
			status.rollback = {
				available: true,
				lost_torrents: 3,
				reason: null,
				restores_store: true,
				to_version: '0.5.0'
			};
			let open!: () => void;
			rollbackGate = new Promise((resolve) => (open = resolve));
			rollbackAnswer = reply(401, {
				error: { code: 'bad_password', field: 'password', message: 'Wrong password.' }
			});
			pw.real = true;
			render(UpdatesScreen);
			await fireEvent.click(await screen.findByTestId('updates-rollback'));
			const input = await screen.findByTestId('password-dialog-input', undefined, {
				timeout: 10_000
			});
			await fireEvent.input(input, { target: { value: 'not it' } });
			await fireEvent.click(screen.getByTestId('password-dialog-confirm'));
			await until(() => expect(mutations()).toHaveLength(1));
			const reads = () =>
				vi
					.mocked(fetch)
					.mock.calls.filter(
						([u, i]) =>
							(i?.method ?? 'GET') === 'GET' &&
							new URL(String(u), 'http://x').pathname.endsWith('/updates')
					).length;
			const before = reads();
			status.rollback = { ...status.rollback, restores_store: false };
			const handler = events.on.mock.calls.findLast((c) => c[0] === 'updates')![1];
			handler({ state: 'idle', version: null, bytes_done: null, bytes_total: null, error: null });
			await until(() => expect(reads()).toBeGreaterThan(before));
			// The answer isn't back: the same dialog is still open.
			for (let i = 0; i < 50; i++) await Promise.resolve();
			expect(pw.realCount).toBe(1);
			expect(screen.getByTestId('password-dialog-input')).toBeTruthy();
			// The password is refused: it asks again, with the new words.
			open();
			await until(() => expect(pw.realCount).toBe(2));
			await until(() =>
				expect(screen.getByTestId('password-dialog-body-0').textContent).toContain(
					'Your data and settings stay as they are'
				)
			);
			expect(screen.queryByTestId('updates-error')).toBeNull();
			// Cancel ends it: nothing more is asked or sent.
			await fireEvent.click(screen.getByTestId('password-dialog-cancel'));
			await until(() => expect(screen.queryByTestId('password-dialog-input')).toBeNull());
			for (let i = 0; i < 50; i++) await Promise.resolve();
			expect(pw.realCount).toBe(2);
			expect(mutations()).toHaveLength(1);
		});

		it('Cancel after a refused password asks nothing more', async () => {
			offer();
			rollbackAnswer = reply(401, {
				error: { code: 'bad_password', field: 'password', message: 'Wrong password.' }
			});
			pw.real = true;
			render(UpdatesScreen);
			await fireEvent.click(await screen.findByTestId('updates-rollback'));
			const input = await screen.findByTestId('password-dialog-input', undefined, {
				timeout: 10_000
			});
			await fireEvent.input(input, { target: { value: 'not it' } });
			await fireEvent.click(screen.getByTestId('password-dialog-confirm'));
			await until(() => expect(document.body.textContent).toContain('Wrong password.'));
			await fireEvent.click(screen.getByTestId('password-dialog-cancel'));
			await until(() => expect(screen.queryByTestId('password-dialog-input')).toBeNull());
			for (let i = 0; i < 50; i++) await Promise.resolve();
			expect(pw.realCount).toBe(1);
			expect(mutations()).toHaveLength(1);
		});

		it.each([
			[401, 'bad_password'],
			[428, 'confirm_required'],
			[429, 'rate_limited']
		])('a %i %s goes back to the password dialog, not the screen', async (code, name) => {
			offer();
			pw.answer = 'not it';
			rollbackAnswer = reply(code, { error: { code: name, field: 'password', message: 'x' } });
			render(UpdatesScreen);
			await fireEvent.click(await screen.findByTestId('updates-rollback'));
			await until(() => expect(pw.refused).toHaveLength(1));
			expect(screen.queryByTestId('updates-error')).toBeNull();
		});

		it('the dialog says what is lost: a count, none, or unknown; "image" in words', async () => {
			const open = async (lost: number | null, to = '0.5.0') => {
				document.body.innerHTML = '';
				status.rollback = {
					available: true,
					lost_torrents: lost,
					reason: null,
					restores_store: true,
					to_version: to
				};
				render(UpdatesScreen);
				await fireEvent.click(await screen.findByTestId('updates-rollback'));
				await until(() => expect(pw.last).toBeTruthy());
				const body = pw.last!.body.join(' ');
				const title = pw.last!.title;
				pw.last = undefined;
				return { body, title };
			};
			expect((await open(1_204_331)).body).toContain('1,204,331 torrents');
			expect((await open(1)).body).toContain('1 torrent ');
			expect((await open(0)).body).toContain('No torrents will be lost');
			expect((await open(null)).body).toContain("can't say how many");
			const img = await open(null, 'image');
			expect(img.title).not.toContain('image?');
			expect(img.title).toContain('container image');
		});

		describe('restores_store', () => {
			const ask1 = async (restores?: boolean | null) => {
				document.body.innerHTML = '';
				pw.last = undefined;
				status.rollback = {
					available: true,
					lost_torrents: 3,
					reason: null,
					to_version: '0.5.0',
					...(restores === undefined ? {} : { restores_store: restores })
				};
				render(UpdatesScreen);
				await fireEvent.click(await screen.findByTestId('updates-rollback'));
				await until(() => expect(pw.last).toBeTruthy());
				return pw.last!.body.join(' ');
			};

			it('true: the library returns to before the update, what was added is lost', async () => {
				const body = await ask1(true);
				expect(body).toContain('library goes back to what it was before the update');
				expect(body).toContain('3 torrents');
			});

			it('false: data and settings stay, nothing is lost', async () => {
				const body = await ask1(false);
				expect(body).toContain('Your data and settings stay as they are');
				expect(body).not.toContain('lost');
				expect(body).not.toContain('torrents');
			});

			it('absent or null: the conditional caveat, not a claim', async () => {
				for (const v of [undefined, null]) {
					const body = await ask1(v);
					expect(body).toContain('If the last update changed how your data is stored');
					expect(body).not.toContain('This removes');
					expect(body).not.toContain('Your data and settings stay as they are');
				}
			});

			it('follows the field while the dialog is open; Cancel then sends nothing', async () => {
				pw.answer = 'hold';
				expect(await ask1(true)).toContain('library goes back to what it was');
				const before = pw.count;
				status.rollback = { ...status.rollback, restores_store: false };
				const handler = events.on.mock.calls.findLast((c) => c[0] === 'updates')![1];
				handler({ state: 'idle', version: null, bytes_done: null, bytes_total: null, error: null });
				await until(() =>
					expect(pw.last!.body.join(' ')).toContain('Your data and settings stay as they are')
				);
				expect(pw.count).toBe(before + 1);
				expect(mutations()).toEqual([]);
				pw.answer = null;
				document.body.innerHTML = '';
			});

			it('after a re-ask, Roll back sends confirm and the password once', async () => {
				pw.answer = 'hold';
				await ask1(true);
				status.rollback = { ...status.rollback, restores_store: false };
				const handler = events.on.mock.calls.findLast((c) => c[0] === 'updates')![1];
				handler({ state: 'idle', version: null, bytes_done: null, bytes_total: null, error: null });
				await until(() =>
					expect(pw.last!.body.join(' ')).toContain('Your data and settings stay as they are')
				);
				pw.release?.(PW);
				await until(() =>
					expect(mutations()).toEqual([
						`POST /updates/rollback {"confirm":true,"password":"${PW}"}`
					])
				);
			});

			it('leaving the screen mid-question ends it without asking again', async () => {
				pw.answer = 'hold';
				await ask1(true);
				const before = pw.count;
				cleanup();
				// A looping re-ask would show up within microtasks; no timer needed.
				for (let i = 0; i < 50; i++) await Promise.resolve();
				expect(pw.count).toBe(before);
				expect(mutations()).toEqual([]);
			});
		});

		it('a manual rollback is not worded as a failed update', async () => {
			status.notices = ['rolled_back'];
			status.history = [
				{
					at: 2,
					from: '0.6.0',
					level: 'fix',
					lost_torrents: null,
					reason: 'manual',
					result: 'rolled_back',
					version: '0.5.2'
				}
			];
			render(UpdatesScreen);
			const t = (await screen.findByTestId('updates-rolled-back')).textContent ?? '';
			expect(t).toContain('You rolled Lodestar back to 0.5.2');
			expect(t).not.toContain("didn't work");
			expect(t).not.toContain('manual');
		});

		it('any other refusal says it did not start', async () => {
			offer();
			pw.answer = PW;
			rollbackAnswer = reply(428, { error: { code: 'confirmation_required', message: 'x' } });
			render(UpdatesScreen);
			await fireEvent.click(await screen.findByTestId('updates-rollback'));
			expect((await screen.findByTestId('updates-error')).textContent).toContain("didn't start");
		});

		it('a 202 takes the returned status', async () => {
			offer();
			pw.answer = PW;
			rollbackAnswer = reply(202, {
				...status,
				rollback: { available: false, lost_torrents: null, reason: 'busy', to_version: null }
			});
			render(UpdatesScreen);
			await fireEvent.click(await screen.findByTestId('updates-rollback'));
			await until(() => expect(screen.queryByTestId('updates-rollback')).toBeNull());
		});

		it.each([
			['not_supervised', 'supervisor that can restart'],
			['image_mode', 'image does the updating'],
			['busy', 'another rollback is still under way'],
			['no_previous_version', 'No earlier version is kept'],
			['snapshot_missing', 'snapshot of your data'],
			['not_built_yet', "Rolling back isn't built"],
			['io', "couldn't read or write its update files"],
			['helper_unavailable', "couldn't start the task Lodestar update helper"],
			['something_new', "reason this version of Lodestar doesn't describe"]
		])('shows the refusal %s in words', async (reason, words) => {
			offer();
			pw.answer = PW;
			refuse('rollback_unavailable', reason);
			render(UpdatesScreen);
			await fireEvent.click(await screen.findByTestId('updates-rollback'));
			const t = (await screen.findByTestId('updates-error')).textContent ?? '';
			expect(t).toContain(words);
			expect(mutations()).toHaveLength(1); // no retry
		});

		it('shows updates_unavailable in words', async () => {
			offer();
			pw.answer = PW;
			refuse('updates_unavailable');
			render(UpdatesScreen);
			await fireEvent.click(await screen.findByTestId('updates-rollback'));
			expect((await screen.findByTestId('updates-error')).textContent).toContain(
				'no update engine'
			);
		});
	});

	describe('install_failed', () => {
		const fail = async (error: string) => {
			let push: (e: unknown) => void = () => {};
			events.on.mockImplementation((_t: string, h: (e: unknown) => void) => {
				push = h;
				return () => {};
			});
			render(UpdatesScreen);
			await screen.findByTestId('updates-state');
			push({ state: 'failed', version: '0.6.0', bytes_done: null, bytes_total: null, error });
			return (await screen.findByTestId('updates-error')).textContent ?? '';
		};
		it('words a known code, not the code', async () => {
			const t = await fail('download_mismatch');
			expect(t).toContain("didn't match what was signed");
			expect(t).not.toContain('download_mismatch');
		});
		it('words no_space as a disk problem', async () => {
			expect(await fail('no_space')).toContain('free disk space');
		});
		it('falls back to a generic sentence for an unknown code', async () => {
			const t = await fail('brand_new_code');
			expect(t).toContain('Something went wrong while installing');
			expect(t).not.toContain('brand_new_code');
		});
	});
});
