// The live log's controller (§10.10.12). It opens with the ring buffer's recent lines (`GET /logs`),
// then follows `GET /logs/stream` from the newest id, read with `fetch` so a 401, 429 or 503 keeps
// its status and `Retry-After` (as `/events` does). The filters go with both requests, so the server
// filters. Lines are batched into one update per animation frame.
//
// - Following: new lines move the view only while `following`; scrolled up, they count in `unseen`.
// - Pause freezes what is shown; lines keep arriving into `held` and join on resume.
// - At most MAX_LINES are kept; older ones are dropped and `trimmed` counts them.
// - A hidden tab closes the stream after HIDDEN_CLOSE_MS and resumes from the last id on return.
// - Reconnects back off (doubling, jittered, capped), never a tight loop.
// - `resync`: `lagged` (the server skipped lines it couldn't send in time) keeps the view and the
//   stream and adds to `skipped`; the stream carries on from the newest line. `restarted`,
//   `expired` and `malformed` start over from history, except on the first stream after history
//   was loaded: history can end with a line from an earlier run or one older than the ring, and
//   reloading it would only bring the same answer back, so that stream is kept (it carries on
//   from the newest line). Start-overs that repeat before a line arrives back off. While paused
//   a start-over waits for resume, so the frozen view stays as it is.
import { SvelteURLSearchParams } from 'svelte/reactivity';
import {
	ApiError,
	api,
	errorFromResponse,
	handleUnauthorized,
	isAbort,
	pageFetch
} from '$lib/api/client';
import { SseParser } from '$lib/state/sse';
import { normalize, purge, type LogLevel, type LogLine } from './text';

export const MAX_LINES = 10_000;
export const PAGE = 500;
export const HIDDEN_CLOSE_MS = 5_000;
export const BACKOFF_BASE_MS = 1_000;
export const BACKOFF_CAP_MS = 30_000;
export const SILENCE_MS = 35_000;
export const CONNECT_TIMEOUT_MS = 15_000;
const URL_PATH = '/api/v1/logs/stream';

export type StreamStatus = 'connecting' | 'live' | 'reconnecting' | 'offline' | 'unavailable';

export interface Filters {
	level: LogLevel;
	components: string[];
	text: string;
}
export const NO_FILTERS: Filters = { level: 'trace', components: [], text: '' };

export interface LogViewDeps {
	raf: (cb: () => void) => void;
	random: () => number;
	hidden: () => boolean;
}

const query = (f: Filters) => ({
	level: f.level === 'trace' ? undefined : f.level,
	components: f.components.length ? f.components.join(',') : undefined,
	text: f.text.trim() ? f.text.trim().slice(0, 200) : undefined
});

export function createLogView(deps: Partial<LogViewDeps> = {}) {
	const raf = deps.raf ?? ((cb) => requestAnimationFrame(() => cb()));
	const random = deps.random ?? Math.random;
	const isHidden = deps.hidden ?? (() => typeof document !== 'undefined' && document.hidden);

	let lines = $state.raw<LogLine[]>([]);
	// Lines that arrive while paused: a plain buffer (pushing is O(1)), capped like the list.
	let heldBuf: LogLine[] = [];
	let heldCount = $state(0);
	let status = $state<StreamStatus>('connecting');
	let loaded = $state(false);
	let loadError = $state<ApiError | undefined>();
	let paused = $state(false);
	let following = $state(true);
	let unseen = $state(0);
	let trimmed = $state(0);
	let skipped = $state(0);
	let hasEarlier = $state(false);
	let loadingEarlier = $state(false);
	let earlierCtl: AbortController | undefined;
	let earlierError = $state(false);
	let filters = $state<Filters>(NO_FILTERS);
	let generation = $state(0);

	let cursor: string | null = null;
	let lastId: string | undefined;
	let ctl: AbortController | undefined;
	let queue: LogLine[] = [];
	let frame = false;
	let failures = 0;
	let retryMs = BACKOFF_BASE_MS;
	let retryTimer: ReturnType<typeof setTimeout> | undefined;
	let hiddenTimer: ReturnType<typeof setTimeout> | undefined;
	let suspended = false;
	let running = false;
	let run = 0;
	let reloads = 0; // start-overs since a stream last delivered a line
	let reloadPending = false; // a start-over asked for while paused
	let historyFresh = false; // no stream has answered since history was loaded

	function append(batch: LogLine[]) {
		if (!batch.length) return;
		if (paused) {
			for (const l of batch) heldBuf.push(l);
			if (heldBuf.length > MAX_LINES) {
				const extra = heldBuf.length - MAX_LINES;
				heldBuf.splice(0, extra);
				trimmed += extra;
			}
			heldCount = heldBuf.length;
			return;
		}
		const next = lines.concat(batch);
		if (next.length > MAX_LINES) {
			trimmed += next.length - MAX_LINES;
			lines = next.slice(next.length - MAX_LINES);
		} else lines = next;
		if (!following) unseen += batch.length;
	}

	function flush() {
		frame = false;
		const batch = queue;
		queue = [];
		append(batch);
	}

	function enqueue(line: LogLine) {
		if (line.id && line.id === lastId) return;
		if (line.id) lastId = line.id;
		queue.push(line);
		if (!frame) {
			frame = true;
			raf(flush);
		}
	}

	function applyPurge(kinds: string[], through: string) {
		flush();
		lines = purge(lines, kinds, through);
		heldBuf = purge(heldBuf, kinds, through);
		heldCount = heldBuf.length;
	}

	function close() {
		ctl?.abort();
		ctl = undefined;
		clearTimeout(retryTimer);
		retryTimer = undefined;
	}

	/** Reads the newest page and starts the stream from its newest id. */
	async function open() {
		const mine = ++run;
		close();
		const c = (ctl = new AbortController());
		queue = [];
		earlierCtl?.abort();
		earlierCtl = undefined;
		loadingEarlier = false;
		earlierError = false;
		lines = [];
		heldBuf = [];
		heldCount = 0;
		unseen = trimmed = skipped = 0;
		lastId = undefined;
		cursor = null;
		hasEarlier = false;
		loaded = false;
		loadError = undefined;
		reloadPending = false;
		historyFresh = true;
		status = 'connecting';
		generation++;
		try {
			const page = await api.get('/logs', {
				query: { ...query(filters), limit: PAGE },
				signal: c.signal
			});
			if (mine !== run) return;
			const chrono = page.lines.toReversed().map(normalize);
			lines = chrono;
			cursor = page.next_cursor;
			hasEarlier = page.more && page.next_cursor !== null;
			lastId = chrono.findLast((l) => l.id)?.id ?? undefined;
			loaded = true;
		} catch (e) {
			if (mine !== run || isAbort(e)) return;
			loadError = e instanceof ApiError ? e : new ApiError(0, 'network', 'network error');
			loaded = true;
			// The stream below may still work (history is the file/ring read, the stream is the ring).
		}
		if (mine === run && !suspended) void connect(mine);
	}

	function delay(n: number) {
		const exp = Math.min(BACKOFF_CAP_MS, retryMs * 2 ** Math.min(n, 16));
		return Math.round(exp * (0.5 + random() / 2));
	}

	function backoff(min = 0) {
		return Math.max(min, delay(failures++));
	}

	/** Starts over from history: at once the first time, through a backoff when it repeats. */
	function reload() {
		if (paused) {
			reloadPending = true; // the stream carries on into `held`; resume starts over
			return;
		}
		const n = reloads++;
		if (!n) {
			void open();
			return;
		}
		const mine = run;
		close();
		status = 'reconnecting';
		retryTimer = setTimeout(
			() => {
				retryTimer = undefined;
				if (mine !== run || suspended) return;
				if (paused)
					reloadPending = true; // paused during the wait: resume starts over
				else void open();
			},
			delay(n - 1)
		);
	}

	function later(mine: number, wait: number, next: StreamStatus) {
		status = next;
		clearTimeout(retryTimer);
		retryTimer = setTimeout(() => {
			retryTimer = undefined;
			if (mine === run && !suspended) void connect(mine);
		}, wait);
	}

	async function connect(mine: number) {
		if (mine !== run || suspended) return;
		ctl?.abort();
		const c = (ctl = new AbortController());
		let timedOut = false;
		status = failures ? 'reconnecting' : 'connecting';
		const headers: Record<string, string> = { Accept: 'text/event-stream' };
		if (lastId) headers['Last-Event-ID'] = lastId;
		const q = new SvelteURLSearchParams();
		for (const [k, v] of Object.entries(query(filters))) if (v !== undefined) q.set(k, String(v));
		const connectTimer = setTimeout(() => {
			timedOut = true;
			c.abort();
		}, CONNECT_TIMEOUT_MS);
		try {
			const res = await pageFetch(`${URL_PATH}${q.size ? `?${q}` : ''}`, {
				headers,
				credentials: 'same-origin',
				signal: c.signal
			});
			clearTimeout(connectTimer);
			if (!res.ok || !res.body) {
				const e = await errorFromResponse(res);
				if (c.signal.aborted || mine !== run) return;
				if (e.status === 401) {
					handleUnauthorized(e, '/logs/stream');
					status = 'offline';
				} else if (e.status === 429 || e.status === 503) {
					later(mine, backoff(Math.max(1, e.retryAfter ?? 0) * 1000), 'unavailable');
				} else if (e.status >= 400 && e.status < 500 && e.status !== 408) {
					status = 'unavailable'; // a bad filter or the like: retrying cannot help
				} else later(mine, backoff(), 'reconnecting');
				return;
			}
			await read(res.body, c, mine, () => {
				timedOut = true;
				c.abort();
			});
			if (c.signal.aborted && !timedOut) return;
			if (mine === run) later(mine, backoff(), 'reconnecting');
		} catch (e) {
			clearTimeout(connectTimer);
			if (!timedOut && (c.signal.aborted || isAbort(e))) return;
			if (mine === run) later(mine, backoff(), navigator.onLine ? 'reconnecting' : 'offline');
		}
	}

	async function read(
		body: ReadableStream<Uint8Array>,
		c: AbortController,
		mine: number,
		onSilence: () => void
	) {
		const reader = body.getReader();
		const decoder = new TextDecoder();
		const parser = new SseParser();
		let silence: ReturnType<typeof setTimeout> | undefined;
		const arm = () => {
			clearTimeout(silence);
			silence = setTimeout(onSilence, SILENCE_MS);
		};
		c.signal.addEventListener(
			'abort',
			() => {
				clearTimeout(silence);
				void reader.cancel().catch(() => {});
			},
			{ once: true }
		);
		arm();
		let got = false;
		let first = true;
		try {
			for (;;) {
				const { done, value } = await reader.read();
				if (done || c.signal.aborted || mine !== run) return;
				arm();
				if (!got) {
					got = true;
					failures = 0;
					status = 'live';
				}
				for (const item of parser.push(decoder.decode(value, { stream: true }))) {
					if (item.type === 'retry') {
						retryMs = Math.max(BACKOFF_BASE_MS, item.ms);
						continue;
					}
					// The first answer after history decides nothing more: see the header.
					const fresh = first && historyFresh;
					if (first) first = historyFresh = false;
					if (item.event === 'line') reloads = 0;
					handle(item.event, item.data, item.id, fresh);
					// A start-over (or stop) mid-chunk: the rest of the chunk is the old stream's.
					if (c.signal.aborted || mine !== run) return;
				}
			}
		} finally {
			clearTimeout(silence);
		}
	}

	function handle(event: string, data: string, id: string | undefined, fresh: boolean) {
		let payload: unknown;
		try {
			payload = JSON.parse(data);
		} catch {
			return; // a malformed frame is skipped, the stream carries on
		}
		if (!payload || typeof payload !== 'object') return;
		if (event === 'line') {
			const raw = payload as LogLine;
			if (typeof raw.ts !== 'string') return;
			if (id && !raw.id) raw.id = id;
			enqueue(normalize(raw));
		} else if (event === 'purge') {
			const p = payload as { kinds?: string[]; through?: string };
			if (Array.isArray(p.kinds) && typeof p.through === 'string') applyPurge(p.kinds, p.through);
		} else if (event === 'resync') {
			const r = payload as { reason?: unknown; skipped?: unknown };
			if (r.reason === 'lagged') {
				// The stream carries on from the newest line; what was skipped stays in history.
				if (typeof r.skipped === 'number' && r.skipped > 0) skipped += r.skipped;
			} else if (!fresh) reload(); // restarted, expired, malformed (or one this build doesn't know)
		}
	}

	function onVisibility() {
		clearTimeout(hiddenTimer);
		hiddenTimer = undefined;
		if (isHidden()) {
			hiddenTimer = setTimeout(() => {
				hiddenTimer = undefined;
				if (!isHidden() || !running) return;
				suspended = true;
				close();
			}, HIDDEN_CLOSE_MS);
		} else if (suspended) {
			suspended = false;
			failures = 0;
			// Still loading history when it was hidden: start over; else catch up from the last id.
			void (loaded ? connect(run) : open());
		}
	}

	function onNet() {
		if (!running) return;
		if (!navigator.onLine) status = 'offline';
		else if (!ctl && !suspended && !retryTimer) {
			failures = 0;
			void connect(run);
		}
	}

	return {
		get lines() {
			return lines;
		},
		get status() {
			return status;
		},
		get loaded() {
			return loaded;
		},
		get loadError() {
			return loadError;
		},
		get paused() {
			return paused;
		},
		get following() {
			return following;
		},
		get unseen() {
			return unseen;
		},
		get held() {
			return heldCount;
		},
		get trimmed() {
			return trimmed;
		},
		get skipped() {
			return skipped;
		},
		get hasEarlier() {
			return hasEarlier;
		},
		get loadingEarlier() {
			return loadingEarlier;
		},
		get earlierError() {
			return earlierError;
		},
		get filters() {
			return filters;
		},
		/** Changes when the list starts over (a new filter), so the view scrolls to the end. */
		get generation() {
			return generation;
		},
		start() {
			if (running) return;
			running = true;
			suspended = isHidden();
			document.addEventListener('visibilitychange', onVisibility);
			window.addEventListener('online', onNet);
			window.addEventListener('offline', onNet);
			void open();
			// A tab opened hidden loads history and takes no stream until shown.
			if (suspended) status = 'connecting';
		},
		stop() {
			running = false;
			run++;
			close();
			earlierCtl?.abort();
			earlierCtl = undefined;
			clearTimeout(hiddenTimer);
			document.removeEventListener('visibilitychange', onVisibility);
			window.removeEventListener('online', onNet);
			window.removeEventListener('offline', onNet);
		},
		setFilters(next: Filters) {
			filters = next;
			failures = 0;
			reloads = 0;
			paused = false;
			following = true;
			if (running) void open();
		},
		setPaused(on: boolean) {
			if (on === paused) return;
			paused = on;
			if (!on && heldBuf.length) {
				const batch = heldBuf;
				heldBuf = [];
				heldCount = 0;
				append(batch);
			}
			// A start-over asked for while paused (its backoff, if any, already waited): do it now.
			if (!on && reloadPending) void open();
		},
		setFollowing(on: boolean) {
			following = on;
			if (on) unseen = 0;
		},
		async loadEarlier() {
			if (!hasEarlier || loadingEarlier || !cursor) return;
			const mine = run;
			loadingEarlier = true;
			earlierError = false;
			earlierCtl?.abort();
			const ec = (earlierCtl = new AbortController());
			const room = MAX_LINES - lines.length;
			if (room <= 0) {
				hasEarlier = false;
				loadingEarlier = false;
				return;
			}
			try {
				const page = await api.get('/logs', {
					query: { ...query(filters), cursor, limit: Math.min(PAGE, room) },
					signal: ec.signal
				});
				if (mine !== run) return;
				lines = page.lines.toReversed().map(normalize).concat(lines);
				cursor = page.next_cursor;
				hasEarlier = page.more && page.next_cursor !== null && lines.length < MAX_LINES;
			} catch (e) {
				if (mine === run && !isAbort(e)) earlierError = true;
			} finally {
				if (mine === run) loadingEarlier = false;
			}
		},
		retry() {
			clearTimeout(retryTimer);
			retryTimer = undefined;
			failures = 0;
			reloads = 0;
			void (loaded && !loadError ? connect(run) : open());
		}
	};
}
export type LogView = ReturnType<typeof createLogView>;
