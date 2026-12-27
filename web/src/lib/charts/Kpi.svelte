<script lang="ts">
	import { formatCount, type DeltaKind, type MetricValue } from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import Delta from './Delta.svelte';
	import type { ValueFormatter } from './shared';
	import Sparkline from './Sparkline.svelte';

	interface Props {
		label: string;
		value: MetricValue;
		/** The metric's formatter from `$lib/format`; counts by default. */
		format?: ValueFormatter;
		/** Change against the comparison period (server-computed). Omit when there is none. */
		delta?: { value: MetricValue; kind?: DeltaKind; text: string };
		sparkline?: { values: (number | null)[]; label: string };
		testid?: string;
	}
	let { label, value, format = formatCount, delta, sparkline, testid = 'kpi' }: Props = $props();

	const locale = $derived(currentLocale());
</script>

<div class="flex min-w-0 flex-col gap-1" data-testid={testid}>
	<span class="text-small text-muted-text">{label}</span>
	<div class="flex items-end justify-between gap-3">
		<span class="text-display font-semibold tabular-nums" data-testid="{testid}-value"
			>{format(value, locale)}</span
		>
		{#if sparkline}<Sparkline {...sparkline} testid="{testid}-sparkline" />{/if}
	</div>
	{#if delta}
		<Delta {...delta} testid="{testid}-delta" />
	{/if}
</div>
