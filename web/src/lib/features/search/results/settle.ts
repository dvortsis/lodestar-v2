// After "Block this…" applied: reload as many rows as were shown (the scroll holds), say how many
// went, and put focus on the row that took the blocked row's slot (the next, or the previous if it
// was last), or on the results heading when none is left. Loaded only after an apply.
// How many went is the server's: the change in its total when both totals are exact and it fell.
// Otherwise the note says results went, with no number (the client never counts rows, standards §4).
// A reload that failed, or that a newer query overtook (it refines), leaves the note alone: its
// totals aren't the block's.
import { tick } from 'svelte';
import { m } from '$lib/paraglide/messages.js';
import { currentLocale } from '$lib/i18n/locale.svelte';
import { formatCount } from '$lib/format';
import { results } from './results.svelte';

export async function settle(hash: string) {
	const at = results.hits.findIndex((h) => h.hash === hash);
	const had = results.hits.length;
	const total = results.total;
	const approx = results.totalApprox;
	await results.reload(had);
	const rows = results.hits;
	// The net change in an exact total; arrivals since the first search can make it low or nothing,
	// and the note then gives no number rather than none at all.
	const gone = approx || results.totalApprox ? 0 : total - results.total;
	if (!results.error && !results.refining)
		results.note =
			gone > 1
				? m.search_results_blocked_other({ count: formatCount(gone, currentLocale()) })
				: gone === 1
					? m.search_results_blocked_one()
					: m.search_results_blocked_some();
	await tick();
	const next = rows[Math.min(Math.max(at, 0), rows.length - 1)];
	const row = next && document.querySelector(`[data-hash="${next.hash}"]`);
	(row?.closest<HTMLElement>('[data-index]') ?? document.getElementById('rp-label'))?.focus({
		preventScroll: true
	});
}
