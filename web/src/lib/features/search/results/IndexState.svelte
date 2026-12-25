<script lang="ts">
	// The index-state banners and the cold-start page (§10.4 States, §10.19), loaded when the index
	// state or a rebuild needs them, and the regex time-budget banner (RX-2), when a search stopped.
	// It renders only what applies, so the panel keeps it mounted once loaded. `full` is the
	// full-page "still growing" state (< 1,000 torrents).
	import { untrack } from 'svelte';
	import { formatCount, formatPercent, formatRate } from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import StateScene from '$lib/shell/StateScene.svelte';
	import Button from '$lib/ui/controls/Button.svelte';
	import { events } from '$lib/state/events.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import EmptyState from '$lib/ui/feedback/EmptyState.svelte';
	import { results } from './results.svelte';
	import type { Banner as Kind, IndexState } from './recover';

	interface Props {
		banner: Kind;
		/** Null when `/search/state` failed: a live rebuild still shows. Before it answers, the
		 *  remembered figures (`index-memory.ts`). */
		state: Pick<IndexState, 'searchable_torrents' | 'growth_per_hour'> | null;
		full?: boolean;
		/** The query whose rows are on screen: over them the growing line keeps its text (another
		 *  could wrap and move them). */
		hold?: string | null;
		focusBar: () => void;
		/** Reads `/search/state` again: while the index is still loading, as its count moves. */
		refresh?: () => unknown;
	}
	// `state` is read as `figures`: a local named `state` would make `$state` a store read.
	let { banner, state: figures, full, hold, focusBar, refresh }: Props = $props();
	const locale = $derived(currentLocale());
	// A rate under 1/h would show as "+0/h": leave it out, and a missing one too.
	const per = $derived(figures?.growth_per_hour ?? 0);
	const rate = $derived(per >= 1 ? per : null);
	const unavailable = $derived(
		banner?.kind === 'rebuild'
			? new Intl.ListFormat(locale, { type: 'conjunction' }).format(banner.rebuild.unavailable)
			: ''
	);
	const growing = (count: number) =>
		rate !== null
			? m.search_state_growing_rate({
					count: formatCount(count, locale),
					rate: formatRate(rate, locale)
				})
			: m.search_state_growing({ count: formatCount(count, locale) });
	// X-index-banner-late: while rows are on screen the line keeps its text (a longer or shorter one
	// could wrap or unwrap and move them); new figures show with a new query's rows, or without rows.
	const text = $derived(growing(figures?.searchable_torrents ?? 0));
	// What the line showed last, and over which query: plain, so the rule below reads them untracked.
	let last = '';
	let over: typeof hold;
	const line = $derived.by(() => {
		if (!hold || hold !== over) last = text;
		over = hold;
		return last;
	});
	// X-index-ready-partial: while the index is still loading, read its state again with each crawler
	// snapshot whose searchable count moved (every 5 s at most, on the stream the shell already holds
	// open, so the topics don't change). The figures climb, and the banner goes once the server clears
	// the flag. Reads 5 s apart don't overlap in practice; the next snapshot corrects a late answer.
	const loading = $derived(banner?.kind === 'loading');
	$effect(() => {
		if (!loading) return;
		let seen = untrack(() => (banner?.kind === 'loading' ? banner.catchUp.searchable : null));
		return events.on('crawler', (d) => {
			if (d.searchable == null || d.searchable === seen) return;
			seen = d.searchable;
			refresh?.();
		});
	});
</script>

<!-- RX-2: a `/…/` term ran out of its time budget; the count beside the rows shows "≈". Only over
     the answer it belongs to: a new query's loading or failure never shows the old one's. -->
{#if results.stoppedAfter && results.status === 'ready'}
	<Banner kind="warning" class="rp-banner">
		<p class="font-medium" data-testid="results-regex-stopped-after">
			{m.search_results_regex_stopped_title({ seconds: formatCount(results.stoppedAfter, locale) })}
		</p>
		<span data-testid="results-regex-stopped">{m.search_results_regex_stopped_body()}</span>
	</Banner>
{/if}
{#if banner?.kind === 'rebuild'}
	<Banner kind="info" class="rp-banner">
		<span data-testid="results-rebuilding"
			>{m.search_state_rebuilding({
				done: formatCount(banner.rebuild.done, locale),
				total: formatCount(banner.rebuild.total, locale)
			})}</span
		>
		{#if unavailable}
			<span data-testid="results-unavailable">
				{m.search_state_unavailable({ fields: unavailable })}</span
			>
		{/if}
	</Banner>
{/if}
{#if banner?.kind === 'loading'}
	<Banner kind="info" class="rp-banner">
		<span data-testid="results-loading"
			>{m.search_state_loading({
				count: formatCount(banner.catchUp.searchable, locale),
				total: formatCount(
					{ value: banner.catchUp.total, approx: banner.catchUp.total_approx },
					locale
				)
			})}</span
		>
	</Banner>
{/if}
<!-- X-search-recheck-line: Insights' own sentences, from its keys. Phase 2 with no share reads as
     phase 1, as there. A stuck check reads the same; Insights has what to do about it. -->
{#if banner?.kind === 'recheck' && results.status !== 'empty'}
	<Banner kind="info" class="rp-banner">
		<span data-testid="results-recheck"
			>{banner.gate.phase === 2 && banner.gate.progress != null
				? m.insights_overview_exc_filter_core_gate_2({
						percent: formatPercent(banner.gate.progress, locale, 0)
					})
				: m.insights_overview_exc_filter_core_gate_1()}</span
		>
	</Banner>
{/if}
{#if full && figures}
	<EmptyState
		title={m.search_state_cold_title()}
		text={rate !== null
			? m.search_state_cold_body_rate({
					count: formatCount(figures.searchable_torrents, locale),
					rate: formatRate(rate, locale)
				})
			: m.search_state_cold_body({ count: formatCount(figures.searchable_torrents, locale) })}
		data-testid="results-cold-page"
		textTestid="results-cold-start"
	>
		{#snippet illustration()}<StateScene id="searching_crawling" />{/snippet}
		{#snippet action()}
			<Button onclick={focusBar}>{m.search_results_empty_focus()}</Button>
		{/snippet}
	</EmptyState>
{:else if banner?.kind === 'growing' && results.status !== 'empty'}
	<Banner kind="info" class="rp-banner rp-growing">
		<span data-testid="results-cold-start" aria-describedby="rp-growing-note">{line}</span>
	</Banner>
	<!-- What "in all" counts: the figure is the whole index, so a search can show fewer. Outside the
	     banner's live text, so it is the line's description and not re-read with each new count. -->
	<span id="rp-growing-note" class="sr-only" data-testid="results-growing-note"
		>{m.search_state_growing_note()}</span
	>
{/if}
