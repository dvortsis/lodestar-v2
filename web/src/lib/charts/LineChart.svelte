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
	import type { LineFormat, LineSeries } from './lineOptions';
	import { dateFormat, formatSeconds } from '$lib/format/shared';
	import type { ValueFormatter } from './shared';

	const DAY = 86400;
	/** Up to this width of its own, the chart takes short dates and gives its margins to the plot. */
	const NARROW = 720;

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
		/** The last sample's period is still running: the words for it ("so far"). */
		soFar?: string;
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
		soFar,
		onerror,
		height = 240,
		testid = 'line-chart'
	}: Props = $props();

	let host: HTMLElement;
	let plot: uPlot | undefined;
	let build: typeof import('./lineOptions') | undefined;
	let ready = $state(false);
	let failed = $state(false);
	let narrow = $state(false);
	let create: (() => void) | undefined;

	const locale = $derived(currentLocale());
	// The display zone is read here so a change to the setting rebuilds the labels.
	const zone = $derived(timeZone ?? displayTimeZone());
	const fmt = $derived<LineFormat>({
		axis: (v) => axisFormat(v as MetricValue, locale),
		y: (v) => format(v as MetricValue, locale),
		// Hour ticks drop the time once ticks are a day apart. uPlot puts those ticks at the
		// browser's midnight, so the time stays when the display zone is another zone.
		tick: (s, step) => {
			const timed =
				bucket === 'hour' &&
				(step === undefined ||
					step < DAY ||
					zone !== Intl.DateTimeFormat().resolvedOptions().timeZone);
			if (!narrow) return (timed ? formatDateTime : formatDate)(s, locale, { timeZone: zone });
			// Two short lines: the day, then its time, or its year when the days alone could repeat.
			const part = (key: string, o: Intl.DateTimeFormatOptions) =>
				formatSeconds(s, dateFormat(locale, key, zone, o));
			const day = part('tick-day', { month: 'short', day: 'numeric' });
			return timed
				? `${day}\n${part('tick-time', { timeStyle: 'short', hourCycle: 'h23' })}`
				: (times.at(-1) ?? 0) - (times[0] ?? 0) > 300 * DAY
					? `${day}\n${part('tick-year', { year: 'numeric' })}`
					: day;
		},
		full: (s) => formatDateFull(s, locale, { timeZone: zone, bucket })
	});
	// Anything that changes how the chart is built (not just what it plots) forces a rebuild.
	const shape = $derived(
		JSON.stringify([
			series.map((s) => [s.label, s.token, s.previous]),
			soFar,
			narrow,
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
		void [times, series];
		if (plot) plot.setData(build!.buildData(times, series));
	});

	onMount(() => {
		let disposed = false;
		let width = host.clientWidth;
		narrow = width > 0 && width < NARROW;
		// Waits for the font once per mount: a face that fails to load must not rebuild in a loop.
		let waited = false;

		const mount = (UPlot: typeof uPlot) => {
			const { buildData, buildOptions, readPalette } = build!;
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
					narrow,
					soFar,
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

		// uPlot, its stylesheet and the options load on first mount only: they stay out of the first-load chunk.
		const loaded = Promise.all([
			import('uplot'),
			import('uplot/dist/uPlot.min.css'),
			import('./lineOptions')
		]).then(([m, , options]) => {
			build = options;
			return m.default;
		});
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
			narrow = width > 0 && width < NARROW;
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
		/* The key to a canvas, which keeps its own colours when a system forces the page's. */
		forced-color-adjust: none;
	}
	/* The series being compared comes first, though the previous period is drawn under it. */
	.line-chart :global(.u-legend tbody) {
		display: flex;
		flex-wrap: wrap;
		justify-content: center;
	}
	.line-chart :global(.u-legend .line-previous) {
		order: 1;
	}
	.line-chart :global(.u-legend .line-previous .u-marker) {
		box-sizing: border-box;
		height: calc(var(--spacing) * 2);
		border-width: 1px 0 0 !important;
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
