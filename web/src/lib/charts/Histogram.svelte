<script lang="ts">
	import { DASH, formatCount, RANGE_SEPARATOR, type MetricValue } from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import {
		clampRange,
		dragRange,
		moveEdge,
		nearestEdge,
		type BrushKey,
		type BrushRange
	} from './brush';
	import { labelWidth, pickTicks, spacingPx } from './ticks';
	import { lengthPct, numeric, type ValueFormatter } from './shared';

	interface Props {
		/** One count per bin, from the server. `null` is unknown; both it and 0 draw empty. */
		counts: MetricValue[];
		/** Labelled bin edges (`counts.length + 1`), formatted by the caller through `$lib/format`. */
		edges: string[];
		/** Accessible name of the chart. */
		label: string;
		/** Names for the two brush handles, e.g. "Lower bound" / "Upper bound". Omit to disable brushing. */
		handleLabels?: { from: string; to: string };
		/** Selected bin range as edge indexes (`from < to`); bindable. Clamped when the bins change. */
		selection?: BrushRange | null;
		/** Every change of the range (drag, keys): cheap, for local feedback. */
		onbrush?: (range: BrushRange | null) => void;
		/** The range is settled (pointer released, key pressed, cleared): the moment to query. */
		oncommit?: (range: BrushRange | null) => void;
		/** Replaces the labels drawn under the plot (same length as `edges`); tooltips and slider text keep `edges`. */
		tickLabels?: string[];
		/**
		 * The first bin is not one of the regular bins but gathers everything before them (a range
		 * far wider than the rest): it is drawn apart, with a wider gap after it, and this text
		 * ("Earlier") labels it under the plot in place of its start edge. Its tooltip keeps the
		 * real edges.
		 */
		lead?: string;
		format?: ValueFormatter;
		testid?: string;
	}
	let {
		counts,
		edges,
		label,
		handleLabels,
		selection = $bindable(null),
		onbrush,
		oncommit,
		tickLabels,
		lead,
		format = formatCount,
		testid = 'histogram'
	}: Props = $props();

	const locale = $derived(currentLocale());
	const bins = $derived(counts.length);
	const peak = $derived(Math.max(0, ...counts.map((c) => numeric(c) ?? 0)));
	// A range stored for a different bin count is clamped (or dropped) rather than drawn outside.
	const sel = $derived(selection ? clampRange(selection, bins) : null);

	// Label as many edges as fit without touching (text.ts pickTicks). Widths are measured in the
	// row's own font and CSS letter and word spacing, so user text-spacing overrides (WCAG 1.4.12)
	// can't make neighbours overlap.
	let rowWidth = $state(0);
	let row = $state<HTMLElement>();
	let rowFont = $state('12px sans-serif');
	let letter = $state(0);
	let word = $state(0);
	$effect(() => {
		if (!row || typeof ResizeObserver === 'undefined') return;
		const node = row;
		const read = () => {
			const css = getComputedStyle(node);
			rowWidth = node.clientWidth;
			rowFont = css.font;
			letter = spacingPx(css.letterSpacing);
			word = spacingPx(css.wordSpacing);
		};
		const watch = new ResizeObserver(read);
		watch.observe(node);
		read();
		return () => watch.disconnect();
	});
	const labels = $derived.by(() => {
		const texts = [...(tickLabels ?? edges)];
		if (lead !== undefined && texts.length) texts[0] = lead;
		return texts;
	});
	const shown = $derived(
		pickTicks(
			labels.map((t) => labelWidth(rowFont, t, letter, word)),
			rowWidth,
			16
		).map((i) => ({ text: labels[i]!, i }))
	);

	let plot = $state<HTMLElement>();
	// What the current pointer drag moves: a fresh selection from an anchor, or one handle.
	let drag: { kind: 'new'; anchor: number } | { kind: 'from' | 'to' } | null = null;

	const same = (a: BrushRange | null, b: BrushRange | null) =>
		a === b || (!!a && !!b && a.from === b.from && a.to === b.to);

	// Commit only when the range differs from the last committed one: a key at the limit, key
	// auto-repeat and a release without movement change nothing, so they must not re-query.
	// The reference is the range at the start of each gesture, so a selection the parent changed
	// meanwhile (cleared chip, history, new bins) is never mistaken for the last commit.
	let committed: BrushRange | null = null;
	function commit(range: BrushRange | null) {
		if (same(committed, range)) return;
		committed = range;
		oncommit?.(range);
	}

	function set(range: BrushRange | null, settle: boolean) {
		if (!same(sel, range)) {
			selection = range;
			onbrush?.(range);
		}
		if (settle) commit(range);
	}

	function edgeAt(event: PointerEvent): number {
		const box = plot!.getBoundingClientRect();
		return nearestEdge(box.width > 0 ? (event.clientX - box.left) / box.width : 0, bins);
	}
	function down(event: PointerEvent) {
		if (!handleLabels || !plot || bins < 1) return;
		const anchor = edgeAt(event);
		committed = sel;
		drag = { kind: 'new', anchor };
		plot.setPointerCapture?.(event.pointerId);
		set(dragRange(anchor, anchor, bins), false);
	}
	// A handle moves only its own edge; the press must not reach the plot, which would restart.
	function handleDown(event: PointerEvent, edge: 'from' | 'to') {
		if (!plot || !sel) return;
		event.stopPropagation();
		committed = sel;
		drag = { kind: edge };
		plot.setPointerCapture?.(event.pointerId);
	}
	function move(event: PointerEvent) {
		if (!drag || !plot) return;
		const at = edgeAt(event);
		if (drag.kind === 'new') set(dragRange(drag.anchor, at, bins), false);
		else if (sel)
			set(
				drag.kind === 'from'
					? { from: Math.min(at, sel.to - 1), to: sel.to }
					: { from: sel.from, to: Math.max(at, sel.from + 1) },
				false
			);
	}
	function up() {
		if (!drag) return;
		drag = null;
		commit(sel);
	}

	function plotKey(event: KeyboardEvent) {
		// Keyboard entry into the brush: Enter or an arrow selects every bin; the handles take over.
		if (event.target !== plot || sel || !handleLabels || bins < 1) return;
		if (!['Enter', 'ArrowLeft', 'ArrowRight'].includes(event.key)) return;
		committed = sel;
		set({ from: 0, to: bins }, true);
		event.preventDefault();
	}
	function key(event: KeyboardEvent, edge: 'from' | 'to') {
		if (!sel) return;
		committed = sel;
		if (event.key === 'Escape') {
			set(null, true);
			plot?.focus();
		} else if (['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) {
			set(moveEdge(sel, edge, event.key as BrushKey, bins), true);
		} else return;
		event.preventDefault();
	}
	const pos = (edge: number) => `${bins ? (edge / bins) * 100 : 0}%`;
	const FOCUS =
		'focus-visible:outline-(length:--focus-ring-width) focus-visible:outline-solid focus-visible:outline-primary focus-visible:outline-offset-(--focus-ring-offset)';
</script>

<div class="flex flex-col gap-1" data-testid={testid}>
	<!-- svelte-ignore a11y_no_noninteractive_element_interactions, a11y_no_noninteractive_tabindex -->
	<div
		bind:this={plot}
		class="relative flex h-14 items-end border-b border-field-border {FOCUS} {handleLabels
			? 'touch-none cursor-crosshair'
			: ''}"
		role="group"
		aria-label={label}
		tabindex={handleLabels ? 0 : undefined}
		onkeydown={plotKey}
		onpointerdown={down}
		onpointermove={move}
		onpointerup={up}
		onpointercancel={up}
	>
		{#each counts as count, i (i)}
			{@const n = numeric(count)}
			{@const apart = i === 0 && lead !== undefined}
			<!-- The lead bin stands apart: its bar leaves up to 8 px (at most half of it) free on its
			     right. The gap comes out of the bar, not the bin, so every bin keeps one width and the
			     labels, selection and handles stay over their bars. -->
			<div
				class="flex h-full min-w-0 flex-1 items-end px-px"
				data-testid="{testid}-bin"
				data-lead={apart ? 'true' : undefined}
				data-empty={n === null || n === 0 ? 'true' : 'false'}
				title="{edges[i] ?? DASH}{RANGE_SEPARATOR}{edges[i + 1] ?? DASH}: {format(count, locale)}"
			>
				{#if n !== null && n > 0}
					<div
						class="min-h-px w-full rounded-t-selector forced-colors:border"
						style:width={apart ? 'max(50%, calc(100% - var(--spacing) * 2))' : undefined}
						style:height={lengthPct(n, peak)}
						style:background-color="var(--data-1)"
					></div>
				{/if}
			</div>
		{/each}
		{#if sel && handleLabels}
			<div
				class="pointer-events-none absolute inset-y-0 bg-selected opacity-60"
				style:left={pos(sel.from)}
				style:width={pos(sel.to - sel.from)}
				data-testid="{testid}-selection"
			></div>
			{#each ['from', 'to'] as const as edge (edge)}
				<div
					class="absolute inset-y-0 -ml-1 w-2 cursor-ew-resize rounded-selector bg-base-content ring-2 ring-base-100 {FOCUS}"
					style:left={pos(sel[edge])}
					role="slider"
					tabindex="0"
					aria-label={handleLabels[edge]}
					aria-orientation="horizontal"
					aria-valuemin={edge === 'from' ? 0 : sel.from + 1}
					aria-valuemax={edge === 'from' ? sel.to - 1 : bins}
					aria-valuenow={sel[edge]}
					aria-valuetext={edges[sel[edge]]}
					data-testid="{testid}-handle-{edge}"
					onkeydown={(e) => key(e, edge)}
					onpointerdown={(e) => handleDown(e, edge)}
				></div>
			{/each}
		{/if}
	</div>
	<div
		class="relative h-4 text-caption text-muted-text tabular-nums"
		aria-hidden="true"
		bind:this={row}
	>
		{#each shown as { text, i } (i)}
			<span
				class="absolute whitespace-nowrap {i === 0
					? ''
					: i === edges.length - 1
						? '-translate-x-full'
						: '-translate-x-1/2'}"
				style:left={pos(i)}
				data-testid="{testid}-edge">{text}</span
			>
		{/each}
	</div>
</div>
