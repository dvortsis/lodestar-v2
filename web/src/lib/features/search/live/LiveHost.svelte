<script lang="ts">
	// "12 new results · Show" (§10.4 "Live"): the poller and its banner, loaded by the results panel
	// once there are rows. The announcement goes through the panel's own polite region.
	import { tick } from 'svelte';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import { search } from '$lib/state/search.svelte';
	import Button from '$lib/ui/controls/Button.svelte';
	import Info from '~icons/ph/info-bold';
	import { selection } from '../bulk/selection.svelte';
	import { formatCount } from '../results/ResultRow.svelte';
	import { results, type ResultsQuery } from '../results/results.svelte';
	import { createLive } from './live.svelte';
	import './live.css';

	// `said` is the panel's polite region: cleared first so the same text is read again.
	// `list` is the panel's navigable list (its `moveTo` keeps the active row in step with focus).
	let {
		said = $bindable(''),
		list
	}: { said?: string; list: () => { moveTo: (i: number) => void } | undefined } = $props();
	let frame = 0;
	const announce = (text: string) => {
		said = '';
		cancelAnimationFrame(frame);
		frame = requestAnimationFrame(() => (said = text));
	};
	$effect(() => () => cancelAnimationFrame(frame));
	const locale = $derived(currentLocale());
	// A grouped List is a tree grid (GS-5).
	const grid = () =>
		document.querySelector<HTMLElement>('#results [role="grid"], #results [role="treegrid"]');

	const queryShown = (): ResultsQuery => ({
		ast: search.q ? search.ast : search.browse ? { op: 'all' } : null,
		sort: search.sort,
		hidden: search.hidden,
		exact: search.exact,
		browse: search.browse
	});
	const live = createLive({
		shown: () => {
			const q = queryShown();
			return q.ast && results.status === 'ready' && results.showing(q)
				? { query: q, total: results.total, approx: results.totalApprox }
				: null;
		},
		// Scrolled deep, or a selection held (S-search-5): nothing should change under the user.
		paused: () => {
			const g = grid();
			return (
				selection.mode ||
				selection.count > 0 ||
				(!!g && -g.getBoundingClientRect().top > innerHeight * 2)
			);
		},
		announce: (n) =>
			announce(
				n === 1
					? m.search_live_announce_one()
					: m.search_live_announce_other({ count: formatCount(n, locale) })
			)
	});
	$effect(() => live.start());
	// A new answer from the top (a new query, a list that started over, Show) holds what was new: the
	// count starts again, registered for the query of those rows, and the registration before it is
	// released. Not by the address: another view, or the drawer closing, changes it and loses no news.
	$effect(() => {
		const q = results.query;
		live.reset();
		void live.follow(q, true);
	});
	/** Show: the list again from the top; the list moves its own active row and focus there. */
	async function show() {
		await results.reload();
		await tick();
		list()?.moveTo(0);
	}
</script>

<!-- Not a live region: the throttled announcement (the panel's) is the only thing spoken. -->
{#if live.fresh > 0}
	<div class="lv-banner rp-banner">
		<Info class="lv-icon" aria-hidden="true" />
		<span class="lv-text" data-testid="results-live"
			>{live.fresh === 1
				? m.search_live_new_one()
				: m.search_live_new_other({ count: formatCount(live.fresh, locale) })}</span
		>
		<Button
			dense
			data-testid="results-live-show"
			aria-label={(live.fresh === 1 ? m.search_live_show_label_one : m.search_live_show_label)({
				count: formatCount(live.fresh, locale)
			})}
			onclick={() => void show()}>{m.search_live_show()}</Button
		>
	</div>
{/if}
