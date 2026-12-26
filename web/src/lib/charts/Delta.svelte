<script lang="ts">
	// A server-computed change against the comparison period: arrow, signed text and the period.
	import { DASH, formatDelta, type DeltaKind, type MetricValue } from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';

	interface Props {
		value: MetricValue;
		kind?: DeltaKind;
		/** What it is against ("vs previous period"). */
		text: string;
		testid: string;
	}
	let { value, kind = 'count', text, testid }: Props = $props();

	const deltaText = $derived(formatDelta(value, currentLocale(), kind));
	// Direction is never colour alone: icon + signed text + the period text. It follows the
	// printed sign, so a change that rounds to "0.0%" shows no up arrow, and an unknown change
	// ("—") shows no icon at all: null is not zero.
	const arrow = $derived(
		deltaText.includes(DASH)
			? null
			: deltaText.includes('+')
				? 'up'
				: deltaText.includes('−')
					? 'down'
					: 'flat'
	);
</script>

<span class="flex flex-wrap items-center gap-x-1 text-small tabular-nums" data-testid={testid}>
	{#if arrow}<svg
			class="size-3 shrink-0"
			viewBox="0 0 12 12"
			fill="none"
			stroke="currentColor"
			stroke-width="1.5"
			stroke-linecap="round"
			stroke-linejoin="round"
			aria-hidden="true"
			data-trend={arrow}
		>
			<path
				d={arrow === 'up'
					? 'M6 10V2M2.5 5.5 6 2l3.5 3.5'
					: arrow === 'down'
						? 'M6 2v8M2.5 6.5 6 10l3.5-3.5'
						: 'M2 4.5h8M2 7.5h8'}
			/>
		</svg>{/if}
	<span>{deltaText}</span>
	<span class="text-muted-text">{text}</span>
</span>
