// One SSE stream per tab (§9 `/events`), read with `fetch` so a 401 or 429 keeps its status and
// `Retry-After` (EventSource hides both).
//
// Delivery rules:
// - Events are queued and handed to handlers once per animation frame, in arrival order.
// - Several `crawler` snapshots in one frame collapse to the latest (a snapshot supersedes the
//   previous one). `torrents` events are all delivered: each carries a count. Others are kept.
// - In a hidden tab rAF doesn't run, so the backlog stays small: the latest `crawler`, `rebuild`
//   and `insights` event are kept and `torrents` counts fold into one event.
// - `resync` goes through the same queue, so it keeps its place in the order, and calls every
//   consumer's `onResync`. A resync for an expired, unknown or restarted id also forgets
//   `Last-Event-ID`, so the next reconnect doesn't trigger another one. A `lagged` or `visibility`
//   resync (events withheld after "Show adult content" was turned off) keeps it: the stream
//   carries on after it, and a reconnect resumes from the last event received.
// - An aborted connection delivers nothing and doesn't move `Last-Event-ID`.
// Reconnect: `Last-Event-ID`, the server's `retry:` (at least 1 s) as the base, doubled per
// consecutive failure with jitter (50-100 %), capped at 30 s. A clean close, a network error,
// 35 s of silence (2 x the 15 s heartbeat + slack) or 15 s without response headers reconnects.
// 401 stops until a request succeeds (see `onSessionOk`: a login resumes the stream); 429 waits
// `Retry-After` (at least 1 s) and shows `busy`; 503 honours its `Retry-After` too.
// Any other 4xx (an unknown topic after a rollback, a proxy's 403/404 during a restart) is
// `rejected`: no fast retries. It retries at once when the topic set changes, otherwise after
// REJECTED_RETRY_MS, doubled per consecutive rejection with jitter and capped at REJECTED_CAP_MS,
// or when the tab is shown again if at least REJECTED_RETRY_MS has passed since the last attempt.
// A tab opened hidden takes no stream; a tab hidden for 10 s closes its stream (the server allows
// 4 per session) and both open (reopen) with `Last-Event-ID` when visible.
import {
	ApiError,
	errorFromResponse,
	handleUnauthorized,
	isAbort,
	onSessionOk,
	pageFetch
} from '$lib/api/client';
import type { components } from '$lib/api/schema';
import { SseParser } from './sse';

type Event = components['schemas']['Event'];
export type Topic = Exclude<Event['event'], 'resync'>;
export type EventData<T extends Topic> = Extract<Event, { event: T }>['data'];
export type EventsStatus = 'connecting' | 'live' | 'busy' | 'offline' | 'stopped';

export const HIDDEN_CLOSE_MS = 10_000;
export const HEARTBEAT_TIMEOUT_MS = 35_000;
export const BACKOFF_CAP_MS = 30_000;
const DEFAULT_RETRY_MS = 5_000;
const MIN_RETRY_MS = 1_000;
export const CONNECT_TIMEOUT_MS = 15_000;
export const REJECTED_RETRY_MS = 60_000;
export const REJECTED_CAP_MS = 600_000;
const URL_PATH = '/api/v1/events';

type Handler = (data: never) => void;
type Consumer = { topic: Topic; handler: Handler; onResync?: () => void };
type Queued = { event: string; data: unknown };

export type EventsDeps = {
	random: () => number;
	raf: (cb: () => void) => void;
};

export function createEvents(deps: Partial<EventsDeps> = {}) {
	const random = deps.random ?? Math.random;
	const raf = deps.raf ?? ((cb) => requestAnimationFrame(() => cb()));

	let status = $state<EventsStatus>('stopped');
	let error = $state<ApiError | undefined>();

	// Plain collection on purpose: nothing renders from it, only `status` and `error` are reactive.
	// eslint-disable-next-line svelte/prefer-svelte-reactivity
	const consumers = new Set<Consumer>();
	let queue: Queued[] = [];
	let frameScheduled = false;

	let ctl: AbortController | undefined;
	let connectedTopics = '';
	let lastId: string | undefined;
	let retryMs = DEFAULT_RETRY_MS;
	let failures = 0;
	let retryTimer: ReturnType<typeof setTimeout> | undefined;
	let hiddenTimer: ReturnType<typeof setTimeout> | undefined;
	let suspended = false; // closed because the tab was hidden
	let unauthorized = false; // 401: stays down until a request succeeds (a login, say)
	let rejected = false; // a 4xx the server may keep giving (unknown topic): slow retries only
	let rejections = 0; // consecutive rejected attempts, for the slow retry's backoff
	let rejectedAt = 0; // when the last rejected attempt was answered
	let refreshQueued = false;
	let listening = false;
	let offSession: (() => void) | undefined;

	const topicsParam = () => {
		const topics: Topic[] = [];
		for (const c of consumers) if (!topics.includes(c.topic)) topics.push(c.topic);
		return topics.sort().join(',');
	};
	const isHidden = () => typeof document !== 'undefined' && document.visibilityState === 'hidden';

	function close() {
		ctl?.abort();
		ctl = undefined;
		clearTimeout(retryTimer);
		retryTimer = undefined;
	}

	function deliver() {
		frameScheduled = false;
		const batch = queue;
		queue = [];
		// Keep only the last crawler snapshot, at its own position.
		const lastCrawler = batch.findLastIndex((q) => q.event === 'crawler');
		for (const [i, q] of batch.entries()) {
			if (q.event === 'crawler' && i !== lastCrawler) continue;
			for (const c of [...consumers]) {
				if (!consumers.has(c)) continue; // unsubscribed by an earlier handler of this dispatch
				try {
					if (q.event === 'resync') c.onResync?.();
					else if (c.topic === q.event) c.handler(q.data as never);
				} catch (e) {
					globalThis.reportError?.(e);
				}
			}
		}
	}

	function enqueue(item: Queued) {
		if (isHidden()) {
			// rAF doesn't run in a hidden tab, so keep the backlog small: a snapshot supersedes the
			// previous one, and `torrents` counts fold into one event.
			const same = (q: Queued) => q.event === item.event;
			if (item.event === 'crawler' || item.event === 'rebuild' || item.event === 'insights') {
				queue = queue.filter((q) => !same(q));
			} else if (item.event === 'torrents') {
				const prev = queue.findLast(same);
				if (prev) {
					const a = prev.data as EventData<'torrents'>;
					const b = item.data as EventData<'torrents'>;
					// `max_id` is null while Adult is hidden: the newer event's visibility wins.
					const max_id = b.max_id === null ? null : Math.max(a.max_id ?? b.max_id, b.max_id);
					prev.data = { added: a.added + b.added, max_id };
					return;
				}
			}
		}
		queue.push(item);
		if (!frameScheduled) {
			frameScheduled = true;
			raf(deliver);
		}
	}

	function scheduleReconnect(wait: number, next: EventsStatus) {
		status = next;
		clearTimeout(retryTimer);
		retryTimer = setTimeout(() => {
			retryTimer = undefined;
			void connect();
		}, wait);
	}

	function reject() {
		rejected = true;
		status = 'stopped';
		const exp = Math.min(REJECTED_CAP_MS, REJECTED_RETRY_MS * 2 ** Math.min(rejections++, 16));
		rejectedAt = Date.now();
		// connect() refuses while rejected, so the timer lifts the flag first.
		retryTimer = setTimeout(retryRejected, Math.round(exp * (0.5 + random() / 2)));
	}

	function retryRejected() {
		rejected = false; // connect() clears a pending slow retry, so an early retry replaces it
		failures = 0;
		void connect();
	}

	function backoff() {
		const exp = Math.min(BACKOFF_CAP_MS, retryMs * 2 ** Math.min(failures, 16));
		failures++;
		return Math.round(exp * (0.5 + random() / 2));
	}

	async function connect() {
		close();
		if (!consumers.size || suspended || unauthorized || rejected) return;
		const c = (ctl = new AbortController());
		let timedOut = false;
		connectedTopics = topicsParam();
		status = 'connecting';
		const headers: Record<string, string> = { Accept: 'text/event-stream' };
		if (lastId) headers['Last-Event-ID'] = lastId;
		// A hung proxy must not leave us `connecting` for ever: give up on the headers after a while.
		const connectTimer = setTimeout(() => {
			timedOut = true;
			c.abort();
		}, CONNECT_TIMEOUT_MS);
		try {
			const res = await pageFetch(`${URL_PATH}?topics=${encodeURIComponent(connectedTopics)}`, {
				headers,
				credentials: 'same-origin',
				signal: c.signal
			});
			clearTimeout(connectTimer);
			if (!res.ok || !res.body) {
				const e = await errorFromResponse(res);
				if (c.signal.aborted) return;
				error = e;
				if (e.status === 401 || e.code === 'notice_required') {
					// Signed out, or (409 notice_required) the Legal Notice pending: the sign-in page
					// takes over, and the stream resumes once a request works again.
					handleUnauthorized(e, '/events');
					unauthorized = true;
					status = 'stopped';
				} else if (e.status === 429) {
					scheduleReconnect(
						Math.max(MIN_RETRY_MS, (e.retryAfter ?? Math.ceil(backoff() / 1000)) * 1000),
						'busy'
					);
				} else if (e.status >= 400 && e.status < 500 && e.status !== 408) {
					reject(); // e.g. unknown_topic: retry slowly, or when the topics change
				} else if (e.status === 503 && e.retryAfter !== undefined) {
					scheduleReconnect(Math.max(MIN_RETRY_MS, e.retryAfter * 1000), 'offline');
				} else {
					scheduleReconnect(backoff(), 'offline');
				}
				return;
			}
			status = 'live';
			error = undefined;
			await read(res.body, c, () => {
				timedOut = true;
				c.abort();
			});
			if (c.signal.aborted && !timedOut) return;
			scheduleReconnect(backoff(), 'offline'); // clean close, or silence
		} catch (e) {
			clearTimeout(connectTimer);
			if (!timedOut && (c.signal.aborted || isAbort(e))) return;
			error = new ApiError(0, 'network', e instanceof Error ? e.message : 'network error');
			scheduleReconnect(backoff(), 'offline');
		}
	}

	async function read(body: ReadableStream<Uint8Array>, c: AbortController, onSilence: () => void) {
		const reader = body.getReader();
		const decoder = new TextDecoder();
		const parser = new SseParser();
		let silence: ReturnType<typeof setTimeout> | undefined;
		const arm = () => {
			clearTimeout(silence);
			silence = setTimeout(onSilence, HEARTBEAT_TIMEOUT_MS);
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
		let gotBytes = false;
		try {
			for (;;) {
				const { done, value } = await reader.read();
				// A superseded connection must not queue events or move `lastId`.
				if (done || c.signal.aborted) return;
				arm();
				if (!gotBytes) {
					gotBytes = true;
					failures = 0;
					rejections = 0;
				}
				for (const item of parser.push(decoder.decode(value, { stream: true }))) {
					if (item.type === 'retry') {
						retryMs = Math.max(MIN_RETRY_MS, item.ms);
						continue;
					}
					if (item.id) lastId = item.id;
					if (item.event === 'resync') {
						if (!/"reason"\s*:\s*"(lagged|visibility)"/.test(item.data)) lastId = undefined;
						enqueue({ event: 'resync', data: undefined });
						continue;
					}
					try {
						enqueue({ event: item.event, data: JSON.parse(item.data) });
					} catch {
						// a malformed payload is skipped, the stream carries on
					}
				}
			}
		} finally {
			clearTimeout(silence);
		}
	}

	function refresh() {
		if (refreshQueued) return;
		refreshQueued = true;
		queueMicrotask(() => {
			refreshQueued = false;
			if (!consumers.size) {
				close();
				lastId = undefined;
				unauthorized = false;
				rejected = false;
				rejections = 0;
				suspended = false;
				status = 'stopped';
				return;
			}
			if (rejected && !suspended && topicsParam() !== connectedTopics) {
				// The topic set changed (the consumer with the bad topic left, say): try it now.
				retryRejected();
				return;
			}
			if (suspended || unauthorized || rejected) return;
			if (isHidden() && !ctl) {
				// Opened in a background tab: take no slot until it's shown.
				suspended = true;
				status = 'stopped';
				return;
			}
			if (retryTimer) return; // waiting out a backoff or Retry-After: connect() reads the topics then
			if (!ctl || topicsParam() !== connectedTopics) {
				failures = 0;
				void connect();
			}
		});
	}

	function onVisibility() {
		clearTimeout(hiddenTimer);
		hiddenTimer = undefined;
		if (isHidden()) {
			hiddenTimer = setTimeout(() => {
				hiddenTimer = undefined;
				if (!isHidden() || !consumers.size) return;
				suspended = true;
				// A rejected stream has no connection, and keeps its slow retry: it reconnects on show.
				if (!rejected) close();
				status = 'stopped';
			}, HIDDEN_CLOSE_MS);
		} else if (rejected) {
			// Shown again: retry a rejected stream early if the topics changed or the base wait has
			// passed (not once per tab switch); else its scheduled retry stands.
			suspended = false;
			if (Date.now() - rejectedAt >= REJECTED_RETRY_MS || topicsParam() !== connectedTopics) {
				retryRejected();
			}
		} else if (suspended) {
			suspended = false;
			failures = 0;
			void connect();
		}
	}

	/** A request succeeded (a login, say): a stream that stopped on a 401 may start again. */
	function onSession() {
		if (!unauthorized) return;
		unauthorized = false;
		failures = 0;
		close(); // forget the failed attempt so refresh() opens a new stream
		refresh();
	}

	function listen(on: boolean) {
		if (typeof document === 'undefined' || on === listening) return;
		listening = on;
		if (on) {
			document.addEventListener('visibilitychange', onVisibility);
			offSession = onSessionOk(onSession);
		} else {
			document.removeEventListener('visibilitychange', onVisibility);
			offSession?.();
			clearTimeout(hiddenTimer);
			hiddenTimer = undefined;
		}
	}

	return {
		get status() {
			return status;
		},
		get error() {
			return error;
		},
		/** Subscribes to a topic; returns the unsubscribe. The first consumer opens the stream. */
		on<T extends Topic>(
			topic: T,
			handler: (data: EventData<T>) => void,
			opts: { onResync?: () => void } = {}
		): () => void {
			const consumer: Consumer = { topic, handler: handler as Handler, onResync: opts.onResync };
			consumers.add(consumer);
			listen(true);
			refresh();
			return () => {
				if (!consumers.delete(consumer)) return;
				if (!consumers.size) listen(false);
				refresh();
			};
		}
	};
}

export const events = createEvents();
