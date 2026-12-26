// Settings → Updates' state: what the server last said, and the requests that change it. A failed or
// refused request leaves `status` and `settings` as they were and sets `error`; nothing here says
// "installed" or "up to date" without a response that does.
import { api, ApiError } from '$lib/api/client';
import { events } from '$lib/state/events.svelte';
import { isLevel, isMode, isStep, type Level, type Mode, type Status, type Step } from './logic';

export interface Settings {
	mode: Mode;
	level: Level;
	/** The saved sentinel: `auto`, `on` or `off`. */
	securityFixes: string;
	revision: number;
	/** Every field's value as the server last said it (Advanced reads these). */
	values: Record<string, unknown>;
	/** The reason a field is locked (the environment variable), by field name. */
	locks: Record<string, string | 'read_only'>;
}

export type Failure =
	| 'load'
	| 'check'
	| 'pause'
	| 'skip'
	| 'clear'
	| 'setting'
	| 'locked'
	| 'stale'
	| 'busy'
	| 'rollback_refused'
	| 'install'
	| 'install_unknown_version'
	| 'install_version_skipped'
	| 'install_unavailable'
	| 'install_manual_confirmation'
	| 'install_not_saved'
	| 'install_failed'
	| 'rollback'
	| 'rollback_unavailable'
	| 'rollback_updates_unavailable';

/** `POST /updates/install` refusals by their code; anything else is the general `install` failure. */
const INSTALL_ANSWERS: Record<string, Failure> = {
	unknown_version: 'install_unknown_version',
	version_skipped: 'install_version_skipped',
	install_unavailable: 'install_unavailable',
	manual_confirmation_required: 'install_manual_confirmation',
	updates_not_saved: 'install_not_saved'
};

const SECTION = { path: { section: 'updates' } };

/** The refusals the password dialog answers itself (wrong, missing, too many tries, signed out). */
const passwordRefusal = (e: unknown): e is ApiError =>
	e instanceof ApiError &&
	(e.status === 401 || e.code === 'confirm_required' || e.code === 'rate_limited');

/** Ends that aren't: Windows' next start goes on with them, and a notice says so. */
const WAITING = ['install_restart', 'rollback_pending', 'install_blocked'];
/** Why an install of the version that runs is refused: on Linux, a queue can still hold one. */
const INSTALL_CODES = ['not_candidate', 'unknown_version', 'version_skipped'];

export class UpdatesStore {
	status = $state<Status>();
	settings = $state<Settings>();
	/** The container image option is offered where the deployment is Docker or Unraid. */
	imageOffered = $state(false);
	/** The install step under way, from the `updates` SSE topic. */
	step = $state<Step | null>(null);
	progress = $state<{ done: number | null; total: number | null }>({ done: null, total: null });
	loading = $state(true);
	busy = $state<string | null>(null);
	error = $state<Failure | null>(null);
	/** A server-worded reason for the last refusal, when it gave one. */
	reason = $state('');
	/** The version the last `failed` event names. */
	private failed?: string;
	/** `GET /updates` said this process serves no update engine. */
	unavailable = $state(false);
	/** The version the live install step concerns. */
	stepVersion = $state<string | null>(null);
	/** Aborted on leave: closes a confirmation still open. */
	private ctl = new AbortController();
	readonly signal = this.ctl.signal;
	private off: (() => void) | undefined;
	private live = true;
	/** Each request's number, and the newest one whose answer was taken: an older answer that comes
	 * later is dropped. */
	private asked = 0;
	private taken = 0;

	start() {
		this.live = true;
		void this.load();
		this.off = events.on(
			'updates',
			(e) => {
				this.step = isStep(e.state) ? e.state : null;
				this.stepVersion = this.step ? e.version : null;
				this.progress = { done: e.bytes_done, total: e.bytes_total };
				// A new try, or an update or a rollback that worked, ends what the last failure said.
				if (this.missed() && (this.step || ['done', 'rolled_back'].includes(e.state)))
					this.error = null;
				// A failed check names no version, and the status says why it failed.
				if (e.state === 'failed' && e.version) {
					// An install that was accepted and then failed: its stable code, never a URL. Or a
					// rollback on Windows that didn't happen.
					this.reason = e.error ?? '';
					this.failed = e.version;
					// What waits for Windows to restart has its own notice, which stays.
					this.error = WAITING.includes(this.reason) ? null : this.verdict();
				}
				if (!isStep(e.state)) void this.refresh();
			},
			{
				onResync: () => {
					// The stream was lost: what it said about a step is no longer known.
					this.step = null;
					void this.refresh();
				}
			}
		);
	}

	stop() {
		this.live = false;
		this.ctl.abort();
		this.off?.();
	}

	async load() {
		this.loading = true;
		await Promise.all([this.refresh(), this.loadSettings(), this.loadDeployment()]);
		this.loading = false;
	}

	/** Takes `GET /updates`; on failure the last status stays. */
	async refresh() {
		const ticket = ++this.asked;
		try {
			const s = await api.get('/updates');
			if (ticket > this.taken) {
				this.take(s, ticket);
				this.unavailable = false;
			}
		} catch (e) {
			if (e instanceof ApiError && e.code === 'updates_unavailable') this.unavailable = true;
			// What didn't happen says more than a refresh that failed after it.
			// A newer answer came: this one doesn't matter.
			else if (ticket > this.taken && !this.missed()) this.fail('load', e);
		}
	}

	/** An answer to a change is newer than anything asked before it came. */
	private take(s: Status, ticket = ++this.asked) {
		this.taken = ticket;
		if (!this.live) return;
		const before = this.status?.running.version;
		this.status = s;
		// A failure that came before the first status is judged with it. Another version runs now:
		// an update or a rollback worked since.
		if (this.missed() && before !== s.running.version) this.error = before ? null : this.verdict();
	}

	/** Whether the banner is about an install or a rollback that didn't happen. */
	private missed = () => this.error === 'install_failed' || this.error === 'rollback_refused';

	/** A rollback that didn't happen names the version that runs; an install, a newer one. Judged once:
	 * that version can change under a banner that stays. */
	private verdict = (): Failure =>
		this.failed === this.status?.running.version && !INSTALL_CODES.includes(this.reason)
			? 'rollback_refused'
			: 'install_failed';

	private async loadSettings() {
		try {
			const r = await api.get('/settings/{section}', SECTION);
			const f = r.fields;
			const locks: Settings['locks'] = {};
			for (const [name, v] of Object.entries(f)) {
				if (v.env) locks[name] = v.env;
				else if (v.read_only) locks[name] = 'read_only';
			}
			if (!isMode(f.mode?.value) || !isLevel(f.level?.value)) throw new Error('settings shape');
			this.settings = {
				mode: f.mode.value,
				level: f.level.value,
				securityFixes: String(f.security_fixes?.value ?? 'auto'),
				revision: r.revision,
				values: Object.fromEntries(Object.entries(f).map(([k, v]) => [k, v.value])),
				locks
			};
		} catch (e) {
			this.fail('load', e);
		}
	}

	private async loadDeployment() {
		try {
			const kind = (await api.get('/system')).deployment.kind;
			this.imageOffered = kind === 'docker' || kind === 'unraid';
		} catch {
			this.imageOffered = false;
		}
	}

	private fail(kind: Failure, e: unknown) {
		if (e instanceof ApiError && e.status === 401) return; // the shell takes the user to sign in
		this.error = kind;
		this.reason = e instanceof ApiError ? e.message : '';
		if (kind === 'rollback' && e instanceof ApiError) {
			// `rollback_unavailable` carries its reason as a code (`busy`, `snapshot_missing`, …).
			this.error =
				e.code === 'rollback_unavailable'
					? 'rollback_unavailable'
					: e.code === 'updates_unavailable'
						? 'rollback_updates_unavailable'
						: 'rollback';
			this.reason = e.code === 'rollback_unavailable' ? (e.reason ?? '') : '';
		}
		if (kind === 'install' && e instanceof ApiError) {
			this.error = INSTALL_ANSWERS[e.code] ?? 'install';
			// `install_unavailable` carries its reason as a code (`busy`).
			this.reason = e.code === 'install_unavailable' ? (e.reason ?? '') : '';
		}
	}

	private async run(name: string, kind: Failure, f: () => Promise<Status | void>) {
		if (this.busy) {
			this.error = 'busy';
			this.reason = '';
			return false;
		}
		this.busy = name;
		this.error = null;
		this.reason = '';
		try {
			const s = await f();
			if (s) this.take(s);
			return true;
		} catch (e) {
			this.fail(kind, e);
			return false;
		} finally {
			this.busy = null;
		}
	}

	check = () => this.run('check', 'check', () => api.post('/updates/check', {}));
	pause = (days: number) =>
		this.run('pause', 'pause', () => api.post('/updates/pause', { body: { days } }));
	skip = (version: string) =>
		this.run('skip', 'skip', () => api.post('/updates/skip', { body: { version } }));
	/**
	 * Starts an install now. `confirmManual` is true only after the person confirmed the release's
	 * manual steps. The 202 answer carries the status; the steps arrive on the `updates` topic.
	 */
	install = async (version: string, confirmManual = false) => {
		return this.run('install', 'install', () =>
			api.post('/updates/install', {
				body: { version, when: 'now', confirm_manual: confirmManual }
			})
		);
	};
	/**
	 * Rolls back to the previous version with the admin password; only the password dialog calls
	 * it. A refusal about the password (wrong, missing, too many tries, signed out) is thrown for
	 * the dialog to show; any other answer settles here like every request. 202 means the restart
	 * follows.
	 */
	rollback = async (password: string) => {
		let refused: ApiError | undefined;
		const ok = await this.run('rollback', 'rollback', async () => {
			try {
				return await api.post('/updates/rollback', { body: { confirm: true, password } });
			} catch (e) {
				if (!passwordRefusal(e)) throw e;
				refused = e;
			}
		});
		if (refused) throw refused;
		return ok;
	};
	clearHistory = () =>
		this.run('clear', 'clear', async () => {
			await api.post('/updates/history/clear', {});
			await this.refresh();
		});

	/** Saves one setting; the server's value comes back with the new revision. A locked one is refused here. */
	async set(name: string, value: unknown) {
		if (!this.settings || this.settings.locks[name]) return false;
		const revision = this.settings.revision;
		const ok = await this.run('setting', 'setting', async () => {
			try {
				await api.patch('/settings/{section}', {
					...SECTION,
					body: { if_revision: revision, [name]: value } as never
				});
			} catch (e) {
				if (e instanceof ApiError && e.status === 409) {
					await this.loadSettings();
					// A reload that failed already said so; keep that rather than hide it.
					if (this.error === null) this.error = e.code === 'stale_revision' ? 'stale' : 'locked';
					return;
				}
				throw e;
			}
			await this.loadSettings();
			await this.refresh();
		});
		return ok && this.error === null;
	}
}
