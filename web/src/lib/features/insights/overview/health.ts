// The plain sentence at the top of Insights (UI review 2026-11-13, U25): is it working, what did it
// add, does anything need me. Every clause is chosen from a response field; it never says "working"
// unless the data says so, and a state with no data (loading, error, stale, starting) says that.
import { formatCount } from '$lib/format';
import { m } from '$lib/paraglide/messages.js';
import type { Overview, Startup } from './model';
import type { CrawlerStatus } from './state.svelte';

export type HealthKind =
	| 'loading'
	| 'error'
	| 'stale'
	| 'paused'
	| 'starting'
	| 'unknown'
	| 'stalled'
	| 'degraded'
	| 'working';

export interface HealthInput {
	phase: 'loading' | 'ready' | 'error';
	overview: Overview | undefined;
	startup: Startup;
	/** Whether the all-time startup check is still open or failed (`startup` is `'no'` then). */
	startupCheck?: 'pending' | 'failed';
	/** The selected range is "all": the sentence says "so far", not "over all time". */
	allTime?: boolean;
	/** The no-progress verdict (`Overview.svelte`'s `stalled`). */
	stalled: boolean;
	/** The range as a phrase ("the last 7 days"). */
	rangeText: string;
	/** The VPN guard holds the crawl (`GET /crawler` `vpn_down`): "paused" says why. */
	vpnDown?: boolean;
	/** The first crawl waits for the person's answer (`GET /crawler` `waiting`), so does "paused". */
	waiting?: boolean;
	locale: string;
}

export function healthKind({
	phase,
	overview,
	startup,
	startupCheck,
	stalled
}: HealthInput): HealthKind {
	if (phase === 'error') return 'error';
	if (!overview) return 'loading';
	// A paused crawler never flushes, so the server sends `stale: paused` with it once two minutes
	// pass: that is the normal pause, not out-of-date numbers.
	if (overview.kpi.health.state === 'paused' || overview.stale?.reason === 'paused')
		return 'paused';
	if (overview.stale) return 'stale';
	if (startup === 'yes') return 'starting';
	// Whether it has only just started is not known yet: say nothing about "working".
	if (startupCheck === 'pending') return 'loading';
	if (stalled) return 'stalled';
	if (overview.kpi.health.state === 'degraded') return 'degraded';
	if (startupCheck === 'failed' && overview.kpi.new_searchable === 0) return 'unknown';
	return 'working';
}

function attention(count: number, locale: string): string {
	if (count === 0) return m.insights_health_attention_none();
	const n = formatCount(count, locale);
	return count === 1
		? m.insights_health_attention_one()
		: m.insights_health_attention_many({ count: n });
}

export function healthSentence(input: HealthInput): { kind: HealthKind; text: string } {
	const kind = healthKind(input);
	const { overview, rangeText, locale } = input;
	const count = overview?.exceptions.length ?? 0;
	switch (kind) {
		case 'loading':
			return { kind, text: m.insights_health_loading() };
		case 'error':
			return { kind, text: m.insights_health_error() };
		case 'stale':
			return { kind, text: m.insights_health_stale() };
		case 'paused':
			return {
				kind,
				text: `${
					input.waiting
						? m.insights_health_waiting()
						: input.vpnDown
							? m.insights_health_vpn_down()
							: m.insights_health_paused()
				} ${attention(count, locale)}`
			};
		case 'unknown':
			return { kind, text: m.insights_health_unknown({ range: rangeText }) };
		case 'starting':
			return { kind, text: `${m.insights_health_starting()} ${attention(count, locale)}` };
		case 'stalled':
			// The stalled banner below says what to do, and counts the exceptions: say it once.
			return { kind, text: m.insights_health_stalled() };
		case 'degraded':
			return { kind, text: `${m.insights_health_degraded()} ${attention(count, locale)}` };
		default: {
			const added = overview?.kpi.new_searchable ?? 0;
			const n = formatCount(added, locale);
			const head = input.allTime
				? added === 1
					? m.insights_health_working_all_one()
					: m.insights_health_working_all({ count: n })
				: added === 1
					? m.insights_health_working_one({ range: rangeText })
					: m.insights_health_working({ range: rangeText, count: n });
			return { kind, text: `${head} ${attention(count, locale)}` };
		}
	}
}

const REASONS: Record<string, () => string> = {
	writer_stalled: m.insights_overview_health_reason_writer_stalled,
	index_lag: m.insights_overview_health_reason_index_lag
};

/** The overview's Health, or `waiting`: the first crawl hasn't started. */
export type HealthNow = Overview['kpi']['health'] | { state: 'waiting'; reason: null };

/**
 * The state beside Pause. The button follows `GET /crawler` and Health the overview, two answers that
 * can come one after the other, so the crawler's decides whether it's paused (the VPN's hold counts).
 */
export function healthNow(
	health: Overview['kpi']['health'],
	crawler: Pick<CrawlerStatus, 'paused' | 'state'> | undefined
): HealthNow {
	if (!crawler) return health;
	if (crawler.state === 'waiting') return { state: 'waiting', reason: null };
	const held = crawler.paused || crawler.state === 'vpn_down';
	if (held === (health.state === 'paused')) return health;
	return { state: held ? 'paused' : 'running', reason: null };
}

/** The process's state and its reason, in words (§10.9.2): beside Pause, and on the printed page. */
export const healthWords = ({ state, reason }: HealthNow) => ({
	state: {
		running: m.insights_overview_health_running,
		paused: m.insights_overview_health_paused,
		degraded: m.insights_overview_health_degraded,
		waiting: m.insights_overview_health_waiting
	}[state](),
	// "Paused" needs no "The crawler is paused." after it.
	reason: reason && reason !== 'paused' ? (REASONS[reason]?.() ?? reason) : undefined
});
