// Settings → Companions' state: the list as the server last said it, and the requests that change
// it. A failed or refused request leaves the list as it was; nothing here says "installed" or
// "removed" without a response that does. The server decides every install: the request is built
// only from the offer it sent.
import { api, ApiError } from '$lib/api/client';
import type {
	Companion,
	Detected,
	InstallOffer,
	RemovalPlan,
	SandboxLevel,
	Template,
	TemplateRequest
} from './logic';
import { isStart } from './logic';
import type { EgressChanged, EgressSetting } from './egress';

export class CompanionsStore {
	items = $state<Companion[]>([]);
	loading = $state(true);
	/** Companions are off in this process (`503 companions_unavailable`). */
	unavailable = $state(false);
	loadFailed = $state(false);
	/** What the last detection found. */
	detected = $state<Detected[] | null>(null);
	/** Companions Lodestar runs that the last detection found still starting, by id. */
	starting = $state<string[]>([]);
	private ctl = new AbortController();
	readonly signal = this.ctl.signal;
	private live = true;
	/** One health watch per companion, by id. Not reactive: nothing renders it. */
	private timers: Record<string, ReturnType<typeof setTimeout>> = {};

	/** After a restart, looks at the row every few seconds (up to a minute) so its health shows. */
	private watch(id: string, left = 20) {
		clearTimeout(this.timers[id]); // a newer restart replaces the watch, there is only ever one per companion
		delete this.timers[id];
		if (!this.live || left === 0) return;
		const t = setTimeout(async () => {
			delete this.timers[id];
			await this.refresh(id);
			// A newer restart armed its own watch while this look ran: leave it alone.
			if (this.timers[id] !== undefined) return;
			if (this.items.find((x) => x.id === id)?.health !== 'healthy') this.watch(id, left - 1);
		}, 3000);
		this.timers[id] = t;
	}

	start() {
		this.live = true;
		void this.load();
	}
	stop() {
		this.live = false;
		this.ctl.abort();
		for (const t of Object.values(this.timers)) clearTimeout(t);
		this.timers = {};
	}

	async load() {
		try {
			const r = await api.get('/companions');
			if (!this.live) return;
			this.items = r.companions;
			this.unavailable = false;
			this.loadFailed = false;
		} catch (e) {
			if (!this.live) return;
			if (e instanceof ApiError && e.code === 'companions_unavailable') this.unavailable = true;
			else if (!(e instanceof ApiError && e.status === 401)) this.loadFailed = true;
		}
		this.loading = false;
	}

	/** Takes one row the server returned in answer to a change. */
	private take(c: Companion) {
		if (!this.live) return;
		this.items = this.items.map((x) => (x.id === c.id ? c : x));
	}

	async refresh(id: string) {
		try {
			this.take(await api.get('/companions/{id}', { path: { id } }));
		} catch {
			/* the list stays as it was */
		}
	}

	offer = (id: string): Promise<InstallOffer> =>
		api.get('/companions/{id}/install', { path: { id } });

	/**
	 * Installs what `offer` said, echoing its version and SHA-256, plus the downloads folder when
	 * one was typed (`undefined` isn't sent: an update keeps the saved one). `acceptUnsandboxed` is
	 * the dialog's acknowledgement, which the server needs where the offer's sandbox level is `none`.
	 */
	async install(offer: InstallOffer, downloads?: string, acceptUnsandboxed = false) {
		try {
			this.take(
				await api.post('/companions/{id}/install', {
					path: { id: offer.id },
					body: {
						version: offer.version,
						sha256: offer.sha256,
						downloads,
						...(acceptUnsandboxed && { accept_unsandboxed: true })
					}
				})
			);
		} catch (e) {
			// Its row now says why it didn't start, and has its log.
			if (e instanceof ApiError && isStart(e.code)) await this.refresh(offer.id);
			throw e;
		}
	}

	removalPlan = (id: string): Promise<RemovalPlan> =>
		api.get('/companions/{id}/remove', { path: { id } });

	async remove(id: string) {
		const r = await api.post('/companions/{id}/remove', { path: { id }, body: { confirm: id } });
		await this.load();
		return r;
	}

	/**
	 * Restarts it. `accept`: for a row held at `sandbox_level_dropped`, the level the row showed,
	 * which the server records before it restarts. A refusal for that reason reads the row again,
	 * so it shows the level now, as the install dialog reads its offer again.
	 */
	async restart(id: string, accept?: SandboxLevel) {
		try {
			await api.post('/companions/{id}/restart', {
				path: { id },
				...(accept && { body: { accept_unsandboxed: true, level: accept } })
			});
		} catch (e) {
			if (e instanceof ApiError && e.code === 'sandbox_level_dropped') await this.refresh(id);
			throw e;
		}
		await this.refresh(id);
		this.watch(id);
	}

	/**
	 * Changes a companion's route (`PUT …/egress`, with the admin password). Takes the route as
	 * saved into its row; when its restart on it began, watches `health` as after Restart. Never
	 * says "applied": the answer says only whether the restart began.
	 */
	async setEgress(id: string, egress: EgressSetting, password: string): Promise<EgressChanged> {
		const r = await api.put('/companions/{id}/egress', {
			path: { id },
			body: { egress, password }
		});
		if (this.live)
			this.items = this.items.map((x) => (x.id === id ? { ...x, egress: r.egress } : x));
		if (r.restarting) {
			await this.refresh(id);
			this.watch(id);
		}
		return r;
	}

	/**
	 * Sets whom a companion's web login is asked of (`PUT …/login`): fewer people only with the
	 * admin password. Whether it does so now, or from its next start.
	 */
	async setLoginAsk(id: string, ask: 'always' | 'not_local', password?: string): Promise<boolean> {
		const r = await api.put('/companions/{id}/login', { path: { id }, body: { ask, password } });
		await this.refresh(id);
		return r.applied;
	}

	/** Lodestar's own web login in place of the one you made there. */
	async useLodestarLogin(id: string) {
		await api.post('/companions/{id}/login/lodestar', { path: { id } });
		await this.refresh(id);
	}

	async logs(id: string): Promise<string[]> {
		return (await api.get('/companions/{id}/logs', { path: { id } })).lines;
	}

	async detect() {
		const r = await api.post('/companions/detect', {});
		this.detected = r.found;
		this.starting = r.starting;
	}

	/** Adds a companion at a target the server found, or at an address typed in. */
	async addAt(id: string, target: Detected['target']) {
		await api.post('/companions/{id}/target', { path: { id }, body: target });
		await this.load();
	}

	template = (id: string, body: TemplateRequest): Promise<Template> =>
		api.post('/companions/{id}/template', { path: { id }, body });

	/** The reveal's response alone carries the value; the caller shows it once and drops it. */
	async reveal(id: string, field: string, password: string): Promise<string> {
		const r = await api.post('/companions/{id}/credentials/{field}/reveal', {
			path: { id, field },
			body: { password }
		});
		// Its row stops saying what Lodestar changed about the login.
		void this.refresh(id);
		return r.value;
	}

	regenerate = async (id: string, field: string) => {
		await api.post('/companions/{id}/credentials/{field}/regenerate', { path: { id, field } });
	};

	/** Sends a pasted secret to be sealed. Nothing is kept here or echoed back. */
	async paste(id: string, value: string) {
		await api.post('/companions/{id}/paste', { path: { id }, body: { value } });
		await this.refresh(id);
	}
}
