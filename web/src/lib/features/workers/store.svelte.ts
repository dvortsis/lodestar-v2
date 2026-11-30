// Settings → Workers' state: the list as the server last said it, polled while the screen is open
// and the tab is visible, and the requests that change a worker. A failed or refused request leaves
// the list as it was: nothing here says "paused" or "revoked" without a response that does.
import { api, ApiError, isAbort } from '$lib/api/client';
import {
	connected,
	rates,
	remember,
	sampleOf,
	type Rates,
	type Sample,
	type Worker,
	type WorkerList,
	type WorkerPatch
} from './logic';

/** How often the list is read while the screen shows (§19.7's live values; heartbeats are 5 s). */
export const POLL_MS = 5000;

export class WorkersStore {
	list = $state.raw<WorkerList | null>(null);
	loading = $state(true);
	/** The last read failed; the list on screen (if any) is the one before it. */
	loadFailed = $state(false);
	/** Per-minute rates by worker id, worked out from the polls (none until two). */
	// eslint-disable-next-line svelte/prefer-svelte-reactivity -- replaced whole on each poll, never mutated
	rates = $state.raw<ReadonlyMap<number, Rates>>(new Map());
	// eslint-disable-next-line svelte/prefer-svelte-reactivity -- bookkeeping the screen never reads
	private history = new Map<number, Sample[]>();
	private timer: ReturnType<typeof setTimeout> | undefined;
	private ctl: AbortController | undefined;
	private live = false;
	private readonly now: () => number;

	constructor(now: () => number = Date.now) {
		this.now = now;
	}

	private onVisible = () => {
		if (document.visibilityState === 'visible') void this.load();
	};

	start() {
		this.live = true;
		document.addEventListener('visibilitychange', this.onVisible);
		void this.load();
	}

	stop() {
		this.live = false;
		document.removeEventListener('visibilitychange', this.onVisible);
		clearTimeout(this.timer);
		this.ctl?.abort();
		this.history.clear();
	}

	/** Reads the list now, then again in `POLL_MS` while the tab is visible. */
	async load() {
		if (!this.live) return;
		clearTimeout(this.timer);
		this.ctl?.abort();
		const ctl = (this.ctl = new AbortController());
		try {
			const list = await api.get('/workers', { signal: ctl.signal });
			if (!this.live || ctl.signal.aborted) return;
			this.take(list);
			this.loadFailed = false;
		} catch (e) {
			if (!this.live || isAbort(e)) return;
			if (!(e instanceof ApiError && e.status === 401)) this.loadFailed = true;
		}
		this.loading = false;
		if (this.live && document.visibilityState === 'visible')
			this.timer = setTimeout(() => void this.load(), POLL_MS);
	}

	private take(list: WorkerList) {
		const at = this.now();
		// eslint-disable-next-line svelte/prefer-svelte-reactivity -- local, then replaces `rates` whole
		const next = new Map<number, Rates>();
		// eslint-disable-next-line svelte/prefer-svelte-reactivity -- local to this call
		const seen = new Set<number>();
		for (const w of list.workers) {
			seen.add(w.id);
			const h = remember(this.history.get(w.id) ?? [], sampleOf(w, at));
			this.history.set(w.id, h);
			next.set(w.id, rates(h, connected(w)));
		}
		for (const id of [...this.history.keys()]) if (!seen.has(id)) this.history.delete(id);
		this.list = list;
		this.rates = next;
	}

	/**
	 * Puts the worker a change returned into the list; the rates wait for the next poll. A read
	 * already on its way started before the change, so it's dropped and the polls start again.
	 */
	private put(w: Worker) {
		if (!this.live || !this.list) return;
		clearTimeout(this.timer);
		this.ctl?.abort();
		this.list = { ...this.list, workers: this.list.workers.map((x) => (x.id === w.id ? w : x)) };
		if (document.visibilityState === 'visible')
			this.timer = setTimeout(() => void this.load(), POLL_MS);
	}

	pause = async (id: number) => this.put(await api.post('/workers/{id}/pause', { path: { id } }));
	resume = async (id: number) => this.put(await api.post('/workers/{id}/resume', { path: { id } }));
	drain = async (id: number) => this.put(await api.post('/workers/{id}/drain', { path: { id } }));
	quarantine = async (id: number) =>
		this.put(await api.post('/workers/{id}/quarantine', { path: { id } }));
	release = async (id: number, password: string) =>
		this.put(await api.post('/workers/{id}/release', { path: { id }, body: { password } }));
	update = async (id: number, body: WorkerPatch) =>
		this.put(await api.patch('/workers/{id}', { path: { id }, body }));

	/** Revokes a worker, then reads the list again (it may now show as offline or gone). */
	async revoke(id: number) {
		const r = await api.post('/workers/{id}/revoke', { path: { id } });
		void this.load();
		return r;
	}

	purgePreview = (id: number, unattributed: boolean, signal?: AbortSignal) =>
		api.get('/workers/{id}/purge/preview', {
			path: { id },
			query: unattributed ? { unattributed: true } : {},
			...(signal ? { signal } : {})
		});

	purge = (id: number, password: string, unattributed: boolean) =>
		api.post('/workers/{id}/purge', { path: { id }, body: { password, unattributed } });

	/** The join token's one response. The caller shows it once and drops it; nothing here keeps it. */
	createToken = (name: string, password: string) =>
		api.post('/workers/tokens', { body: { name, password } });
}
