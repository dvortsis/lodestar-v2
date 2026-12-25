// Pure options for the uPlot wrapper, so they can be tested without a canvas. No uPlot import
// here: this file is part of the eager chunk and uPlot itself stays lazy.
import type uPlot from 'uplot';
import { DASH } from '$lib/format';
import { fontPx, widest } from './text';

export interface LineSeries {
	label: string;
	/** One sample per timestamp; `null` is a gap in the line, never zero. */
	values: (number | null)[];
	/** CSS custom property holding the colour, e.g. `--data-1`. Defaults by position. */
	token?: string;
	/**
	 * The previous period: a shaded band with a dashed edge, or, where several would lie over each
	 * other, a thin dashed line. Give it before the series it's compared with: later ones lie on top.
	 */
	previous?: 'band' | 'line';
}

export interface LinePalette {
	series: string[];
	text: string;
	grid: string;
	/** The previous period's shade. */
	band: string;
	/** The page behind the chart: the inside of the open period's ring. */
	surface: string;
}

export interface LineFormat {
	/** Value-axis tick: compact (`1.2K`). */
	axis: (v: number) => string;
	/** Legend and tooltip value: the exact metric formatter. */
	y: (v: number) => string;
	/**
	 * Time-axis tick for a time (Unix seconds). `step` is the spacing uPlot chose between ticks, in
	 * seconds: hour series drop the time of day once ticks are whole days apart, so labels never
	 * repeat ", 00:00".
	 */
	tick: (seconds: number, step?: number) => string;
	/** Legend and tooltip heading: the full absolute date (`formatDateFull`). */
	full: (seconds: number) => string;
}

/** 1, 2, 5, 10, 20, 50, … so a count axis never repeats a label ("0, 1, 1, 2"). */
const INTEGER_STEPS = Array.from({ length: 13 }, (_, e) =>
	[1, 2, 5].map((m) => m * 10 ** e)
).flat();

/** The tokens a chart reads (design-tokens.md §3): primary series `--data-1`, comparison muted. */
export const DEFAULT_TOKENS = [
	'--data-1',
	'--color-muted-text',
	'--data-2',
	'--data-3',
	'--data-4'
];

export function readPalette(el: Element, series: readonly LineSeries[]): LinePalette {
	const css = getComputedStyle(el);
	const get = (name: string) => css.getPropertyValue(name).trim();
	return {
		series: series.map((s, i) => get(s.token ?? DEFAULT_TOKENS[i % DEFAULT_TOKENS.length]!)),
		text: get('--color-muted-text'),
		grid: get('--color-base-300'),
		band: get('--color-selected'),
		surface: get('--color-base-100')
	};
}

const HOUR = 3600;
const DAY = 86400;
/** Allowed tick steps in seconds per bucket: never finer than the bucket, so a label can't repeat. */
export const TIME_STEPS = {
	hour: [HOUR, 2 * HOUR, 6 * HOUR, 12 * HOUR, DAY, 2 * DAY, 3 * DAY, 7 * DAY, 30 * DAY, 365 * DAY],
	day: [DAY, 2 * DAY, 3 * DAY, 7 * DAY, 14 * DAY, 30 * DAY, 91 * DAY, 365 * DAY],
	week: [7 * DAY, 14 * DAY, 28 * DAY, 91 * DAY, 365 * DAY]
} as const;
/** Gap between neighbouring time labels, in px. */
const LABEL_GAP = 16;
/** uPlot's default tick length and tick-to-label gap on the value axis. */
const TICK_AND_GAP = 15;
/** Dashes of the previous period's edge, in px. */
const DASHES = [4, 4];
/** Room kept beyond a time label centred on the plot's first or last edge, in px. */
const EDGE_GAP = 4;

export function buildData(
	times: readonly number[],
	series: readonly LineSeries[]
): uPlot.AlignedData {
	return [[...times], ...series.map((s) => s.values.map((v) => (v === undefined ? null : v)))];
}

export function buildOptions(args: {
	width: number;
	height: number;
	series: readonly LineSeries[];
	palette: LinePalette;
	format: LineFormat;
	/** Axis unit label ("seeders", "GiB"), shown beside the value axis. */
	unit: string;
	/** CSS font shorthand for the axes; the tokens' body font. */
	font: string;
	/** Counts: the value axis steps by whole numbers only. Default true. */
	integers?: boolean;
	/** Series resolution: keeps time ticks to whole buckets. Default day. */
	bucket?: 'hour' | 'day' | 'week';
	/** A time (Unix seconds) whose tick label sizes the spacing between time ticks. */
	sample?: number;
	/** Heading of the legend's date row (a prop, like every string). Default empty. */
	timeLabel?: string;
	/** A narrow chart: the unit stands over the plot instead of beside the axis. */
	narrow?: boolean;
	/** The last sample's period is still running: the words that say so. Its value is a ring, never a fall. */
	soFar?: string;
}): uPlot.Options {
	const { palette, format, narrow, soFar } = args;
	const px = fontPx(args.font);
	const sample = format.tick(args.sample ?? 0).split('\n');
	const tickWidth = widest(args.font, sample);
	const isOpen = (u: uPlot, i: number | null | undefined) => !!soFar && i === u.data[0].length - 1;
	// A time label is centred on its tick, so one on the plot's left or right edge reaches half its
	// width past the plot: that much room is kept on both sides, or the first label is clipped.
	const half = Math.ceil(tickWidth / 2) + EDGE_GAP;
	const line = Math.ceil(px * 1.5);
	const labelSize = narrow ? 0 : line + 8;
	const axis = (extra: uPlot.Axis): uPlot.Axis => ({
		stroke: palette.text,
		font: args.font,
		grid: { stroke: palette.grid, width: 1 },
		ticks: { stroke: palette.grid, width: 1 },
		...extra
	});
	return {
		width: args.width,
		height: args.height,
		legend: {
			live: true,
			markers: {
				width: (_u, i) => (args.series[i - 1]?.previous ? 1 : 0),
				dash: 'dashed',
				stroke: (_u, i) => palette.series[i - 1] ?? 'transparent',
				fill: (_u, i) => {
					const s = args.series[i - 1];
					return s?.previous
						? s.previous === 'band'
							? palette.band
							: 'transparent'
						: (palette.series[i - 1] ?? 'transparent');
				}
			}
		},
		cursor: {
			drag: { x: false, y: false },
			// The pointer's dot in its line's colour, not the open ring's inside.
			points: { fill: (_u, i) => palette.series[i - 1] ?? 'transparent' }
		},
		// Top and bottom keep uPlot's own; the right is the last time label's half.
		padding: [narrow ? line + 8 : null, half, null, null],
		hooks: {
			draw: [
				(u) => {
					const { ctx, bbox } = u;
					const r = devicePixelRatio;
					const text = (s: string, x: number, y: number, align: CanvasTextAlign) => {
						ctx.save();
						ctx.font = args.font.replace(/[\d.]+px/, `${px * r}px`);
						ctx.fillStyle = palette.text;
						ctx.textAlign = align;
						ctx.textBaseline = 'bottom';
						ctx.fillText(s, x, y);
						ctx.restore();
					};
					if (narrow) text(args.unit, 0, bbox.top - 8 * r, 'left');
					const last = u.data[0].length - 1;
					// A whole period with none beside it has no line to be on: a dot.
					args.series.forEach((s, n) => {
						if (s.previous) return;
						const v = u.data[n + 1]!;
						const whole = (i: number) => v[i] != null && !isOpen(u, i);
						ctx.fillStyle = palette.series[n]!;
						for (let i = 0; i <= last; i++) {
							if (!whole(i) || whole(i - 1) || whole(i + 1)) continue;
							ctx.beginPath();
							ctx.arc(
								u.valToPos(u.data[0][i]!, 'x', true),
								u.valToPos(v[i]!, 'y', true),
								3 * r,
								0,
								2 * Math.PI
							);
							ctx.fill();
						}
					});
					const top = Math.max(
						...args.series.map((s, i) => (s.previous ? -1 : (u.data[i + 1]![last] ?? -1)))
					);
					if (soFar && top >= 0)
						text(
							soFar,
							Math.min(
								u.valToPos(u.data[0][last]!, 'x', true) + 6 * r,
								bbox.left + bbox.width + half * r
							),
							u.valToPos(top, 'y', true) - 6 * r,
							'right'
						);
				}
			]
		},
		scales: { x: { time: true }, y: { range: (_u, _min, max) => [0, max > 0 ? max * 1.1 : 1] } },
		axes: [
			axis({
				incrs: [...TIME_STEPS[args.bucket ?? 'day']],
				// Room for the longest label plus a gap, so neighbours never touch.
				space: tickWidth + LABEL_GAP,
				...(sample.length > 1 ? { size: TICK_AND_GAP + sample.length * line } : {}),
				values: (_u, splits, _axis, _space, step) => splits.map((s) => format.tick(s, step))
			}),
			axis({
				...(narrow ? {} : { label: args.unit }),
				labelFont: args.font,
				labelSize,
				// Wide enough for the widest tick label at this font size, so values never run
				// into the unit label, and, with the unit label, for half the first time label.
				size: (_u, values) =>
					Math.max(
						TICK_AND_GAP + Math.ceil(values ? widest(args.font, values) : 40),
						half - labelSize
					),
				...(args.integers === false ? {} : { incrs: INTEGER_STEPS }),
				values: (_u, splits) => splits.map((s) => format.axis(s))
			})
		],
		series: [
			{
				// uPlot falls back to an English "Time" for an empty string, but accepts an element.
				label: Object.assign(document.createElement('span'), {
					textContent: args.timeLabel ?? ''
				}),
				value: (_u, v) => (v === null ? DASH : format.full(v))
			},
			...args.series.map((s, i): uPlot.Series => ({
				label: s.label,
				stroke: palette.series[i],
				width: s.previous ? 1 : 2,
				spanGaps: false,
				...(s.previous
					? {
							class: 'line-previous',
							dash: DASHES,
							points: { show: false },
							...(s.previous === 'band' ? { fill: palette.band } : {})
						}
					: {
							// The line stops at the last whole period; the open one is a ring of its own.
							gaps: (u, _s, _from, to, gaps) => {
								if (isOpen(u, to) && to > 0) {
									const at = (n: number) => u.valToPos(u.data[0][n]!, 'x', true);
									// Two pixels early: a steep fall is as wide as the line.
									gaps.push([at(to - 1) - 2 * devicePixelRatio, at(to)]);
								}
								return gaps;
							},
							points: soFar
								? {
										show: true,
										size: 8,
										width: 2,
										fill: palette.surface,
										filter: (u) => [u.data[0].length - 1]
									}
								: { show: false }
						}),
				value: (u, v, _s, idx) =>
					v === null
						? DASH
						: isOpen(u, idx) && !s.previous
							? `${format.y(v)} (${soFar})`
							: format.y(v)
			}))
		]
	};
}
