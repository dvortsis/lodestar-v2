// Settings → Workers (§19.7, WK-16): the pure part. The screen fetches, this decides the order, the
// state in words and the per-minute rates. Nothing here reads the clock or the network.
import type { components } from '$lib/api/schema';

export type Worker = components['schemas']['Worker'];
export type WorkerList = components['schemas']['WorkerList'];
export type WorkerStatus = components['schemas']['WorkerStatus'];
export type WorkerBudget = components['schemas']['WorkerBudget'];
export type WorkerPatch = components['schemas']['WorkerPatch'];
export type TokenCreated = components['schemas']['WorkerTokenCreated'];
export type PurgePreview = components['schemas']['WorkerPurgePreview'];

/**
 * Problems first (review 02 §5.7): quarantined, offline, then a connected worker whose clock is off,
 * then draining, paused and online. A worker's status is the server's; only the order is ours.
 */
export function rank(w: Worker): number {
	if (w.status === 'quarantined') return 0;
	if (w.status === 'offline') return 1;
	if (w.clock_skewed) return 2;
	if (w.status === 'draining') return 3;
	if (w.status === 'paused') return 4;
	return 5;
}

/** The list in display order: by `rank`, then by name (a worker with no name after), then by id. */
export function sorted(workers: readonly Worker[]): Worker[] {
	return [...workers].sort(
		(a, b) =>
			rank(a) - rank(b) ||
			(a.name === null ? 1 : 0) - (b.name === null ? 1 : 0) ||
			(a.name ?? '').localeCompare(b.name ?? '') ||
			a.id - b.id
	);
}

/** The severity a status is shown with (icon + text): the icons and inks of `ui/status`. */
export function tone(w: Worker): 'success' | 'warning' | 'error' | 'info' {
	if (w.status === 'quarantined') return 'error';
	if (w.status === 'offline' || w.clock_skewed) return 'warning';
	if (w.status === 'online') return 'success';
	return 'info';
}

/** The counters a rate is worked out from. */
export const COUNTERS = ['claimed', 'fetched', 'processed'] as const;
export type Counter = (typeof COUNTERS)[number];

/** One poll's counters for one worker; `at` is Unix ms. */
export interface Sample {
	at: number;
	claimed: number | null;
	fetched: number | null;
	processed: number | null;
}
/** Per minute, or null while there aren't two samples to compare. */
export type Rates = Record<Counter, number | null>;

/** How far back a rate looks: about a minute, so one heartbeat more or less doesn't swing it. */
export const RATE_WINDOW_MS = 60_000;

export const sampleOf = (w: Worker, at: number): Sample => ({
	at,
	claimed: w.claimed,
	fetched: w.fetched,
	processed: w.processed
});

/**
 * Adds a sample to a worker's history and trims it to the window: the samples inside it, and the
 * newest one before it, so a rate always spans about a minute once there's that much history. A
 * counter that went down means the worker restarted (its counters start again at 0), so the history
 * starts again from this sample.
 */
export function remember(history: readonly Sample[], next: Sample): Sample[] {
	const last = history.at(-1);
	if (last && COUNTERS.some((c) => dropped(last[c], next[c]))) return [next];
	const all = [...history, next];
	let from = 0;
	while (from + 1 < all.length - 1 && next.at - all[from + 1]!.at >= RATE_WINDOW_MS) from++;
	return all.slice(from);
}

const dropped = (a: number | null, b: number | null) => a !== null && b !== null && b < a;

/**
 * Per-minute rates from the oldest to the newest sample. "—" (null) with fewer than two samples, a
 * counter the worker hasn't reported, or a worker that isn't connected (its counters are its last
 * report, so a rate would read as a false 0).
 */
export function rates(history: readonly Sample[], connected: boolean): Rates {
	const first = history[0];
	const last = history.at(-1);
	const span = first && last ? last.at - first.at : 0;
	const one = (c: Counter): number | null => {
		if (!connected || !first || !last || span <= 0) return null;
		const a = first[c];
		const b = last[c];
		if (a === null || b === null || b < a) return null;
		return ((b - a) * 60_000) / span;
	};
	return { claimed: one('claimed'), fetched: one('fetched'), processed: one('processed') };
}

/** The worker is connected now: its live values are current. */
export const connected = (w: Worker) => w.status !== 'offline';

/** What a worker can be asked to do from its drawer, by its state. */
export function actions(w: Worker): {
	pause: boolean;
	drain: boolean;
	resume: boolean;
	quarantine: boolean;
	release: boolean;
} {
	const quarantined = w.status === 'quarantined';
	const draining = w.status === 'draining';
	return {
		pause: !quarantined && !w.paused && !draining,
		// A drain is sent to the worker, so it needs a connected one (`409 worker_offline`).
		drain: !quarantined && !draining && w.status !== 'offline',
		// Resume clears both the admin's pause and a drain.
		resume: !quarantined && (w.paused || draining),
		quarantine: !quarantined,
		release: quarantined
	};
}

/** A join name: 1–63 lowercase letters, digits and hyphens, no hyphen at either end. */
export const NAME = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/;

/** Seconds left until `expiresAt` (Unix seconds), never below 0. */
export const secondsLeft = (expiresAt: number, nowMs: number) =>
	Math.max(0, Math.ceil(expiresAt - nowMs / 1000));

/** `m:ss` for the join token's countdown. */
export function countdown(seconds: number): string {
	const s = Math.max(0, Math.floor(seconds));
	return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
}

/** The ways to join, in the order the Add worker dialog offers them. `cli_read` first (WK-14). */
export const JOIN_KINDS = ['cli_read', 'docker_run', 'compose', 'unraid', 'windows'] as const;
export type JoinKind = (typeof JOIN_KINDS)[number];

/** The budget form's limits, the API's own (WorkerBudget, WorkerPatch). */
export const LIMITS = {
	cpu_permille: { min: 1, max: 1000 },
	pool_cap: { min: 1, max: 1_000_000 },
	kbps: { min: 0, max: 4_294_967_295 },
	ram_mb: { min: 0, max: 4_294_967_295 }
} as const;

/** The budget fields as the form holds them: text, as typed. */
export interface BudgetDraft {
	intensity: Worker['intensity'];
	dht: Worker['dht'];
	pool_cap: string;
	cpu_permille: string;
	down_kbps: string;
	up_kbps: string;
	ram_mb: string;
}

export const draftOf = (w: Worker): BudgetDraft => ({
	intensity: w.intensity,
	dht: w.dht,
	pool_cap: String(w.pool_cap),
	cpu_permille: String(w.budget.cpu_permille),
	down_kbps: String(w.budget.down_kbps),
	up_kbps: String(w.budget.up_kbps),
	ram_mb: String(w.budget.ram_mb)
});

type NumberField = 'pool_cap' | 'cpu_permille' | 'down_kbps' | 'up_kbps' | 'ram_mb';
const RANGE: Record<NumberField, { min: number; max: number }> = {
	pool_cap: LIMITS.pool_cap,
	cpu_permille: LIMITS.cpu_permille,
	down_kbps: LIMITS.kbps,
	up_kbps: LIMITS.kbps,
	ram_mb: LIMITS.ram_mb
};

/** A whole number in range, or the range it must be in. */
function whole(text: string, field: NumberField): number | { min: number; max: number } {
	const range = RANGE[field];
	const t = text.trim();
	if (!/^\d+$/.test(t)) return range;
	const n = Number(t);
	return n >= range.min && n <= range.max ? n : range;
}

/**
 * The PATCH body for what changed (only what changed; `budget` whole, as the API takes it), or the
 * fields that are out of range with the range each must be in. `null` patch: nothing changed.
 */
export function patchOf(
	w: Worker,
	d: BudgetDraft
):
	| { patch: WorkerPatch | null; errors?: undefined }
	| { patch?: undefined; errors: Partial<Record<NumberField, { min: number; max: number }>> } {
	const errors: Partial<Record<NumberField, { min: number; max: number }>> = {};
	const value = (f: NumberField): number => {
		const v = whole(d[f], f);
		if (typeof v === 'number') return v;
		errors[f] = v;
		return 0;
	};
	const pool = value('pool_cap');
	const budget: WorkerBudget = {
		cpu_permille: value('cpu_permille'),
		down_kbps: value('down_kbps'),
		up_kbps: value('up_kbps'),
		ram_mb: value('ram_mb')
	};
	if (Object.keys(errors).length > 0) return { errors };
	const patch: WorkerPatch = {};
	if (d.intensity !== w.intensity) patch.intensity = d.intensity;
	if (d.dht !== w.dht) patch.dht = d.dht;
	if (pool !== w.pool_cap) patch.pool_cap = pool;
	const b = w.budget;
	if (
		budget.cpu_permille !== b.cpu_permille ||
		budget.down_kbps !== b.down_kbps ||
		budget.up_kbps !== b.up_kbps ||
		budget.ram_mb !== b.ram_mb
	)
		patch.budget = budget;
	return { patch: Object.keys(patch).length > 0 ? patch : null };
}
