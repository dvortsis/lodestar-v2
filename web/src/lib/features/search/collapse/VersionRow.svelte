<script lang="ts">
	// One row under an open group (UI review 02 §5.1), at the list's own height: another version as the
	// shared row, titled by its own release name (the work's title is the row's above), or the group's state (loading, failed, none) or its "Show all". The list opens
	// the row (Enter, a click): a version's drawer, the best version's at Related for "Show all", a
	// retry for a failed load.
	import Elbow from '~icons/ph/arrow-elbow-down-right-bold';
	import ResultRow, { formatCount, showBidi, type Density } from '../results/ResultRow.svelte';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import type { GroupRow } from './expand.svelte';

	interface Props {
		row: GroupRow;
		density: Density;
		testid: string;
	}
	let { row, density, testid }: Props = $props();
	const locale = $derived(currentLocale());
	/** In Compact a name has one line, and names differ at their end: the cut goes before these. */
	const END = 12;
	/** Rounded, so a pixel more is kept: an end half a pixel over would lose its place to an ellipsis. */
	let endWidth = $state(0);
	const parentTitle = $derived(showBidi(row.parent.title ?? row.parent.name));
</script>

<div class="cl-row" data-testid={testid} data-row={row.row}>
	<Elbow class="cl-elbow" aria-hidden="true" />
	{#if row.row === 'version'}
		<span class="sr-only">{m.search_collapse_version_of({ title: parentTitle })}: </span>
		{@const v = row.hit}
		<!-- Where the badges give way (Compact, a phone): long names can differ only past their cut. -->
		{#snippet resolution()}<span data-testid="{testid}-resolution">{v.resolution}</span>{/snippet}
		<!-- Plain names only: a right-to-left one, split, could read in another order. -->
		{#snippet name()}<span class="cl-whole sr-only">{v.name}</span><span
				class="cl-part"
				aria-hidden="true"
				style:max-width="calc(100% - {endWidth + 1}px)">{v.name.slice(0, -END)}</span
			><span class="cl-part" aria-hidden="true" bind:offsetWidth={endWidth}
				>{v.name.slice(-END)}</span
			>{/snippet}
		<ResultRow
			hit={{ ...v, title: null }}
			{density}
			{testid}
			root={false}
			extra={v.resolution ? resolution : undefined}
			titled={density === 'compact' && /^[ -~]+$/.test(v.name) ? name : undefined}
		/>
	{:else if row.row === 'more'}
		<span class="cl-more" data-testid="{testid}-more"
			>{row.total == null
				? m.search_collapse_show_all_versions()
				: m.search_collapse_show_all({ count: formatCount(row.total, locale) })}</span
		>
	{:else if row.row === 'loading'}
		<span class="cl-note" role="status">{m.search_collapse_loading()}</span>
	{:else if row.row === 'failed'}
		<span class="cl-note">{m.search_collapse_failed()}</span>
		<span class="cl-more">{m.search_collapse_retry()}</span>
	{:else}
		<span class="cl-note">{m.search_collapse_none()}</span>
	{/if}
</div>
