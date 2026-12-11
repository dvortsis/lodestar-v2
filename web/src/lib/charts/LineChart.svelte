<script lang="ts">
	import { onMount, untrack } from 'svelte';
	import type uPlot from 'uplot';
	import {
		formatCompact,
		formatCount,
		formatDate,
		formatDateFull,
		formatDateTime,
		type MetricValue
	} from '$lib/format';
	import { currentLocale, displayTimeZone } from '$lib/i18n/locale.svelte';
	import {
		buildData,
		buildOptions,
		readPalette,
		type LineFormat,
		type LineSeries
	} from './lineOptions';
	import type { ValueFormatter } from './shared';

	const DAY = 86400;

	interface Props {
		/** Sample times, Unix seconds, ascending. */
		times: number[];
		series: LineSeries[];
		/** Accessible description (a one-sentence summary; pair with a DataTableAlternative). */
		label: string;
		/** Axis unit, shown beside the value axis. */
		unit: string;
		/** Legend and tooltip values: the exact metric formatter. */
		format?: ValueFormatter;
		/** Value-axis ticks; compact by default (`1.2K`). */
		axisFormat?: ValueFormatter;
		/** Series resolution. Day and week ticks show the date; hour ticks include the time. */
		bucket?: 'hour' | 'day' | 'week';
		/** Counts step by whole numbers on the value axis. Turn off for rates and ratios. */
		integers?: boolean;
		/** IANA time zone, the user's setting. */
		timeZone?: string;
		/** Heading of the legend's date row, e.g. "Date". Empty by default. */
		timeLabel?: string;
		/** uPlot failed to load (offline, blocked chunk). The container stays empty. */
		onerror?: (error: unknown) => void;
		height?: number;
		testid?: string;
	}
	let {
		times,
		series,
		label,
		unit,
		format = formatCount,
		axisFormat = formatCompact,
		bucket = 'day',
		integers = true,
		timeZone,
		timeLabel,
		onerror,
		height = 240,
		testid = 'line-chart'
	}: Props = $props();

	let host: HTMLElement;
	let plot: uPlot | undefined;
	let ready = $state(false);
	let failed = $state(false);
	let create: (() => void) | undefined;

	const locale = $derived(currentLocale());
	// The display zone is read here so a change to the setting rebuilds the labels.
	const zone = $derived(timeZone ?? displayTimeZone());
	const fmt = $derived<LineFormat>({
		axis: (v) => axisFormat(v as MetricValue, locale),
		y: (v) => format(v as MetricValue, locale),
		// Hour ticks drop the time once ticks are a day apart. uPlot puts those ticks at the
		// browser's midnight, so the time stays when the display zone is another zone.
		tick: (s, step) =>
			bucket === 'hour' &&
			(step === undefined ||
				step < DAY ||
				zone !== Intl.DateTimeFormat().resolvedOptions().timeZone)
				? formatDateTime(s, locale, { timeZone: zone })
				: formatDate(s, locale, { timeZone: zone }),
		full: (s) => formatDateFull(s, locale, { timeZone: zone, bucket })
	});
	// Anything that changes how the chart is built (not just what it plots) forces a rebuild.
	const shape = $derived(
		JSON.stringify([
			series.map((s) => [s.label, s.token]),
			unit,
			height,
			integers,
			bucket,
			timeLabel
		])
	);

	function destroy() {
		plot?.destroy();
		plot = undefined;
	}

	// Rebuild only when the shape, the formatting or the theme changes. New samples go through
	// setData and redraw in place; uPlot has no animation, so nothing re-animates (motion-ui) and
	// reduced motion needs no special case. The build is untracked: it reads every prop, and
	// those reads must not make each new sample a rebuild.
	$effect(() => {
		void [shape, fmt];
		untrack(() => create?.());
	});
	$effect(() => {
		const data = buildData(times, series);
		if (plot) plot.setData(data);
	});

	onMount(() => {
		let disposed = false;
		let width = host.clientWidth;
		// Waits for the font once per mount: a face that fails to load must not rebuild in a loop.
		let waited = false;

		const mount = (UPlot: typeof uPlot) => {
			destroy();
			if (disposed) return;
			const css = getComputedStyle(host);
			// The product font (I24): the canvas draws axis text in it, and the legend inherits it.
			const font = `${css.fontSize} ${css.getPropertyValue('--font-sans').trim() || css.fontFamily}`;
			plot = new UPlot(
				buildOptions({
					width: Math.max(width, 1),
					height,
					series,
					palette: readPalette(host, series),
					format: fmt,
					unit,
					integers,
					bucket,
					sample: times.at(-1),
					timeLabel,
					font
				}),
				buildData(times, series),
				host
			);
			ready = true;
			// A canvas draws with whatever face is loaded at that moment and never redraws: if the
			// product font is still loading, draw again once the load settles (labels are measured in
			// it too). A rejected load (a face with only local() sources the client lacks) redraws
			// as well, with whichever faces did load; `waited` keeps either outcome to one redraw.
			// Mount runs only in the browser; a test DOM may have no FontFaceSet.
			const fonts = document.fonts as FontFaceSet | undefined;
			if (fonts && !waited && !fonts.check(font)) {
				waited = true;
				const redraw = () => !disposed && create?.();
				fonts.load(font).then(redraw, redraw);
			}
		};

		// uPlot and its stylesheet load on first mount only: they stay out of the first-load chunk.
		const loaded = Promise.all([import('uplot'), import('uplot/dist/uPlot.min.css')]).then(
			([m]) => m.default
		);
		loaded.then(
			(UPlot) => {
				create = () => mount(UPlot);
				create();
			},
			(error) => {
				failed = true;
				onerror?.(error);
			}
		);

		const sizeWatch = new ResizeObserver(() => {
			width = host.clientWidth;
			plot?.setSize({ width: Math.max(width, 1), height });
		});
		sizeWatch.observe(host);

		// A theme switch rewrites custom properties on <html>; re-read them by rebuilding.
		const theme = new MutationObserver(() => create?.());
		theme.observe(document.documentElement, {
			attributes: true,
			attributeFilter: ['data-theme', 'style', 'class']
		});

		return () => {
			disposed = true;
			create = undefined;
			sizeWatch.disconnect();
			theme.disconnect();
			destroy();
		};
	});
</script>

<div
	bind:this={host}
	class="w-full line-chart"
	style:min-height="{height}px"
	role="img"
	aria-label={label}
	data-testid={testid}
	data-ready={ready}
	data-failed={failed}
></div>

<style>
	/* The legend keys series with a line swatch, not a checkbox square, and shows values only
	   while the pointer is over the chart (the data table has them all). */
	.line-chart :global(.u-legend .u-marker) {
		width: calc(var(--spacing) * 4);
		height: calc(var(--spacing) * 0.5);
		vertical-align: middle;
	}
	.line-chart:not(:hover):not(:focus-within) :global(.u-legend .u-value) {
		visibility: hidden;
	}
	.line-chart:not(:hover):not(:focus-within) :global(.u-legend .u-series:first-child) {
		visibility: hidden;
	}
	/* With the values hidden, the label's colon would dangle (P1). */
	.line-chart:not(:hover):not(:focus-within) :global(.u-legend th::after) {
		content: none;
	}
	/* uPlot's stylesheet sets its own system fonts: the legend uses the product font (I24). */
	.line-chart :global(.uplot) {
		font-family: var(--font-sans);
	}
</style>
