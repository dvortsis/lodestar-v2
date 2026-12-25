import { describe, expect, it, vi } from 'vitest';
import { clampRange, dragRange, moveEdge, nearestEdge } from './brush';
import { buildData, buildOptions, readPalette, TIME_STEPS } from './lineOptions';
import { GROUP_TYPES } from '$lib/features/insights/overview/links';
import { categoryColor } from './category';
import { lengthPct, numeric } from './shared';
import { sparkPath } from './sparkline';
import { measureText, resetMeasure } from './text';
import { labelWidth, pickTicks, spacingPx } from './ticks';

describe('sparkPath', () => {
	it('breaks the line at nulls instead of zero-filling', () => {
		const g = sparkPath([1, 2, null, 3, 4], 64, 24);
		expect(g.d.match(/M/g)).toHaveLength(2);
		expect(g.points).toBe(4);
	});
	it('draws an isolated sample as a dot', () => {
		const g = sparkPath([null, 5, null], 64, 24);
		expect(g.d).toBe('');
		expect(g.dots).toHaveLength(1);
	});
	it('is empty with no known samples and mid-height when flat', () => {
		expect(sparkPath([null, null], 64, 24)).toEqual({ d: '', dots: [], points: 0 });
		expect(sparkPath([7, 7], 64, 24).d).toContain(' 12');
	});
});

describe('brush', () => {
	const r = { from: 2, to: 5 };
	it('moves edges by one and keeps one bin', () => {
		expect(moveEdge(r, 'from', 'ArrowLeft', 8)).toEqual({ from: 1, to: 5 });
		expect(moveEdge(r, 'to', 'ArrowRight', 8)).toEqual({ from: 2, to: 6 });
		expect(moveEdge({ from: 4, to: 5 }, 'from', 'ArrowRight', 8)).toEqual({ from: 4, to: 5 });
		expect(moveEdge({ from: 4, to: 5 }, 'to', 'ArrowLeft', 8)).toEqual({ from: 4, to: 5 });
	});
	it('clamps to the plot and supports Home/End', () => {
		expect(moveEdge({ from: 0, to: 3 }, 'from', 'ArrowLeft', 8).from).toBe(0);
		expect(moveEdge({ from: 0, to: 8 }, 'to', 'ArrowRight', 8).to).toBe(8);
		expect(moveEdge(r, 'from', 'Home', 8).from).toBe(0);
		expect(moveEdge(r, 'to', 'End', 8).to).toBe(8);
	});
	it('maps pointer positions to the nearest edge and drags either way', () => {
		expect(nearestEdge(0.5, 8)).toBe(4);
		expect(nearestEdge(-1, 8)).toBe(0);
		expect(nearestEdge(2, 8)).toBe(8);
		expect(dragRange(5, 2, 8)).toEqual({ from: 2, to: 5 });
		expect(dragRange(3, 3, 8)).toEqual({ from: 3, to: 4 });
		expect(dragRange(8, 8, 8)).toEqual({ from: 7, to: 8 });
	});
});

describe('text-driven spacing', () => {
	const args = {
		width: 1,
		height: 1,
		series: [{ label: 'a', values: [1] }],
		palette: {
			series: ['red'],
			text: 'gray',
			grid: 'silver',
			band: 'whitesmoke',
			surface: 'white'
		},
		format: {
			axis: (v: number) => `${v}`,
			y: (v: number) => `${v}`,
			tick: () => 'Oct 20, 2025',
			full: () => ''
		},
		unit: 'seeders',
		sample: 1
	};
	it('grows time-tick spacing and the value-axis size with the font size', () => {
		const at = (px: number) =>
			buildOptions({ ...args, font: `${px}px sans-serif` }).axes as [
				{ space: number },
				{ size: (u: unknown, v: string[]) => number; labelSize: number }
			];
		const [small, big] = [at(16), at(24)];
		expect(big[0].space).toBeGreaterThan(small[0].space);
		const values = ['0', '1.2K', '120K'];
		expect(big[1].size(null, values)).toBeGreaterThan(small[1].size(null, values));
		expect(big[1].labelSize).toBeGreaterThan(small[1].labelSize);
	});
	it('measures with the canvas when there is one', () => {
		const getContext = HTMLCanvasElement.prototype.getContext;
		const measure = vi.fn((t: string) => ({ width: t.length * 3 }));
		HTMLCanvasElement.prototype.getContext = (() => ({ font: '', measureText: measure })) as never;
		resetMeasure();
		expect(measureText('16px x', 'abcd')).toBe(12);
		HTMLCanvasElement.prototype.getContext = getContext;
		resetMeasure();
	});
});

describe('clampRange', () => {
	it('fits a stored selection to a smaller bin count and drops it with no bins', () => {
		expect(clampRange({ from: 2, to: 9 }, 5)).toEqual({ from: 2, to: 5 });
		expect(clampRange({ from: 7, to: 9 }, 5)).toEqual({ from: 4, to: 5 });
		expect(clampRange({ from: 0, to: 3 }, 0)).toBeNull();
	});
});

describe('shared', () => {
	it('keeps bar lengths finite and bounded', () => {
		expect(lengthPct(5, 10)).toBe('50%');
		expect(lengthPct(null, 10)).toBe('0%');
		expect(lengthPct(5, 0)).toBe('0%');
		expect(lengthPct(50, 10)).toBe('100%');
	});
	it('reads plain numbers out of metric values', () => {
		expect(numeric({ value: 3, approx: true })).toBe(3);
		expect(numeric(null)).toBeNull();
		expect(numeric(Number.NaN)).toBeNull();
	});
});

describe('line options', () => {
	const series = [{ label: 'Seeders', values: [1, null, 3] }];
	const format = {
		axis: (v: number) => `${v}k`,
		y: (v: number) => `${v}!`,
		tick: (s: number) => `t${s}`,
		full: (s: number) => `T${s}`
	};
	const opts = buildOptions({
		width: 300,
		height: 200,
		series,
		palette: {
			series: ['red'],
			text: 'gray',
			grid: 'silver',
			band: 'whitesmoke',
			surface: 'white'
		},
		format,
		unit: 'seeders',
		font: '12px sans-serif'
	});
	it('keeps nulls as gaps and does not span them', () => {
		expect(buildData([1, 2, 3], series)[1]).toEqual([1, null, 3]);
		expect(opts.series?.[1]?.spanGaps).toBe(false);
	});
	it('shows the unit on the value axis and formats ticks and legend values', () => {
		expect(opts.axes?.[1]?.label).toBe('seeders');
		const values = opts.axes?.[1]?.values as (u: unknown, s: number[]) => string[];
		expect(values(null, [0, 5])).toEqual(['0k', '5k']);
		const full = opts.series?.[0]?.value as (u: unknown, v: number | null) => string;
		expect(full(null, 9)).toBe('T9');
		expect(full(null, null)).toBe('—');
	});
	it('steps counts by whole numbers only, unless told otherwise', () => {
		const incrs = opts.axes?.[1]?.incrs as number[];
		expect(incrs.every((n) => Number.isInteger(n))).toBe(true);
		expect(incrs[0]).toBe(1);
		const free = buildOptions({
			width: 1,
			height: 1,
			series,
			palette: {
				series: ['red'],
				text: 'gray',
				grid: 'silver',
				band: 'whitesmoke',
				surface: 'white'
			},
			format,
			unit: 'ratio',
			font: '12px sans-serif',
			integers: false
		});
		expect(free.axes?.[1]?.incrs).toBeUndefined();
	});
	it('keeps time ticks to whole buckets and spaces them by label width', () => {
		const day = opts.axes?.[0];
		expect(Math.min(...(day?.incrs as number[]))).toBe(86400);
		const week = buildOptions({
			width: 1,
			height: 1,
			series,
			palette: {
				series: ['red'],
				text: 'gray',
				grid: 'silver',
				band: 'whitesmoke',
				surface: 'white'
			},
			format,
			unit: 'u',
			font: '12px sans-serif',
			bucket: 'week'
		});
		expect(Math.min(...(week.axes?.[0]?.incrs as number[]))).toBe(7 * 86400);
		const sampled = buildOptions({
			width: 1,
			height: 1,
			series,
			palette: {
				series: ['red'],
				text: 'gray',
				grid: 'silver',
				band: 'whitesmoke',
				surface: 'white'
			},
			format,
			unit: 'u',
			font: '12px sans-serif',
			sample: 1761000000
		});
		expect(Math.min(...TIME_STEPS.hour)).toBe(3600);
		// "t1761000000" is 11 characters: the minimum gap grows with the label.
		expect(sampled.axes?.[0]?.space).toBeGreaterThan(11 * 6);
		expect(sampled.axes?.[0]?.space).toBeGreaterThan(Number(day?.space));
	});
	it('replaces the English "Time" legend heading with the given text', () => {
		const label = opts.series?.[0]?.label as unknown as HTMLElement;
		expect(label).toBeInstanceOf(HTMLElement);
		expect(label.textContent).toBe('');
	});
	it('starts the value scale at zero', () => {
		const range = opts.scales?.y?.range as unknown as (
			u: unknown,
			min: number,
			max: number
		) => number[];
		expect(range(null, 3, 10)[0]).toBe(0);
		expect(range(null, 0, 0)).toEqual([0, 1]);
	});
	it('reads colours from the element, by token', () => {
		const el = document.createElement('div');
		el.style.setProperty('--data-1', 'rgb(1, 2, 3)');
		el.style.setProperty('--color-muted-text', 'rgb(4, 5, 6)');
		document.body.append(el);
		const p = readPalette(el, [
			{ label: 'a', values: [] },
			{ label: 'b', values: [] }
		]);
		expect(p.series).toEqual(['rgb(1, 2, 3)', 'rgb(4, 5, 6)']);
		el.remove();
	});
});

describe('pickTicks (no label overlap, L5)', () => {
	// Extents as drawn: the first from its edge rightwards, the last ending at its edge, the rest
	// centred on theirs.
	const extents = (picked: number[], widths: number[], row: number) =>
		picked.map((i) => {
			const x = (row * i) / (widths.length - 1);
			const w = widths[i]!;
			return i === 0 ? [x, x + w] : i === widths.length - 1 ? [x - w, x] : [x - w / 2, x + w / 2];
		});
	const apart = (spans: number[][], gap: number) =>
		spans.every((s, k) => k === 0 || s[0]! - spans[k - 1]![1]! >= gap - 1e-9);

	it('keeps a gap between every pair of drawn labels, the ends included', () => {
		for (const row of [120, 200, 260, 333, 480, 1000]) {
			for (const n of [2, 5, 13, 21, 22]) {
				const widths = Array.from({ length: n }, (_, i) => 60 + (i % 3) * 10);
				const picked = pickTicks(widths, row, 16);
				expect(picked.at(-1)).toBe(n - 1);
				expect(apart(extents(picked, widths, row), 16)).toBe(true);
			}
		}
	});
	it('widens the stride until no label runs into the left-aligned first one', () => {
		// 13 edges, 80 px labels. In 480 px five fit, a stride of 3, but edge 3 (120 px) would start
		// at 80 px, inside the first label and its 16 px gap; a stride of 4 clears both ends. In
		// 400 px a stride of 4 puts edge 4's label at 93 px; at 5, edge 10 runs into the last label
		// and gives way to it.
		const widths = Array(13).fill(80);
		expect(pickTicks(widths, 480, 16)).toEqual([0, 4, 8, 12]);
		expect(pickTicks(widths, 400, 16)).toEqual([0, 5, 12]);
	});
	it('shows the first and last only before the row is measured', () => {
		expect(pickTicks([10, 10, 10, 10], 0, 16)).toEqual([0, 3]);
		expect(pickTicks([10], 100, 16)).toEqual([0]);
		expect(pickTicks([], 100, 16)).toEqual([]);
	});
	it('gives the first way when both ends cannot fit', () => {
		expect(pickTicks([80, 80], 100, 16)).toEqual([1]);
	});
});

describe('text spacing in measurements (WCAG 1.4.12)', () => {
	it('reads computed spacing as px, normal as 0', () => {
		expect(spacingPx('1.92px')).toBe(1.92);
		expect(spacingPx('normal')).toBe(0);
	});
	it('adds letter spacing per character and word spacing per space', () => {
		resetMeasure();
		const plain = measureText('10px x', 'ab cd');
		expect(labelWidth('10px x', 'ab cd', 0, 0)).toBe(plain);
		expect(labelWidth('10px x', 'ab cd', 2, 3)).toBeCloseTo(plain + 5 * 2 + 3);
		expect(labelWidth('10px x', '1\u00a0KiB', 0, 3)).toBeCloseTo(
			labelWidth('10px x', '1\u00a0KiB', 0, 0) + 3
		);
	});
});

describe('categoryColor (I20)', () => {
	it('gives groups and content types the category slot, the rest the neutral one', () => {
		expect(categoryColor('video')).toBe('var(--data-1)');
		expect(categoryColor('movie')).toBe('var(--data-1)');
		expect(categoryColor('audiobook')).toBe('var(--data-2)');
		expect(categoryColor('game')).toBe('var(--data-3)');
		expect(categoryColor('comic')).toBe('var(--data-4)');
		expect(categoryColor('images')).toBe('var(--data-5)');
		expect(categoryColor('archives')).toBe('var(--data-6)');
		expect(categoryColor('adult')).toBe('var(--data-other)');
		expect(categoryColor('unclassified')).toBe('var(--data-other)');
		expect(categoryColor('constructor')).toBe('var(--data-other)');
	});

	it("colours every type as its group, as Insights' Search links group them", () => {
		// The segment bar's colour and its Search link must agree on a type's group.
		for (const [group, types] of Object.entries(GROUP_TYPES)) {
			for (const type of types) expect(categoryColor(type), type).toBe(categoryColor(group));
		}
	});
});

describe('time axis edges (P1)', () => {
	const args = {
		width: 1,
		height: 1,
		series: [{ label: 'a', values: [1] }],
		palette: {
			series: ['red'],
			text: 'gray',
			grid: 'silver',
			band: 'whitesmoke',
			surface: 'white'
		},
		format: {
			axis: (v: number) => `${v}`,
			y: (v: number) => `${v}`,
			tick: (s: number, step?: number) => (step && step >= 86400 ? 'Nov 6, 2026' : `t${s}`),
			full: () => ''
		},
		unit: 'n',
		font: '16px sans-serif',
		sample: 1
	};
	it('keeps half a time label of room right of the plot and left of it, with the value axis', () => {
		const opts = buildOptions(args);
		const half = Math.ceil(measureText(args.font, 't1') / 2) + 4;
		expect(opts.padding).toEqual([null, half, null, null]);
		const y = opts.axes![1] as { size: (u: unknown, v: string[]) => number; labelSize: number };
		expect(y.size(null, ['1']) + y.labelSize).toBeGreaterThanOrEqual(half);
	});
	it('passes the tick step to the tick formatter', () => {
		const x = buildOptions(args).axes![0] as { values: (...a: unknown[]) => string[] };
		expect(x.values(null, [5], 0, 50, 3600)).toEqual(['t5']);
		expect(x.values(null, [5], 0, 50, 86400)).toEqual(['Nov 6, 2026']);
	});
	it('makes the value axis wide enough for a long first time label', () => {
		const long = {
			...args,
			format: { ...args.format, tick: () => 'Wednesday, November 26, 2026, 23:00' }
		};
		const opts = buildOptions(long);
		const y = opts.axes![1] as { size: (u: unknown, v: string[]) => number; labelSize: number };
		const half = Math.ceil(measureText(long.font, long.format.tick()) / 2) + 4;
		expect(y.size(null, ['1']) + y.labelSize).toBe(half);
	});
});

describe('a narrow chart, the previous period and the open one (X-va-insights-phone)', () => {
	const args = {
		width: 324,
		height: 240,
		series: [
			{ label: 'Previous', values: [4, 5, 6], previous: 'band' as const },
			{ label: 'Now', values: [1, 2, 0] }
		],
		palette: {
			series: ['gray', 'red'],
			text: 'gray',
			grid: 'silver',
			band: 'whitesmoke',
			surface: 'white'
		},
		format: {
			axis: (v: number) => `${v}`,
			y: (v: number) => `${v}`,
			tick: () => 'Oct 20\n14:00',
			full: () => ''
		},
		unit: 'per hour',
		font: '16px sans-serif',
		sample: 1
	};
	it('gives the unit label’s room to the plot, and has room for both lines of a time label', () => {
		const [x, y] = buildOptions({ ...args, narrow: true }).axes!;
		expect(y!.label).toBeUndefined();
		expect(y!.labelSize).toBe(0);
		expect(x!.size).toBeGreaterThanOrEqual(2 * 16 * 1.5);
		// The longer line sets the spacing, not both together.
		expect(x!.space).toBe(measureText(args.font, 'Oct 20') + 16);
		expect(buildOptions(args).axes![1]!.label).toBe('per hour');
	});
	it('draws the previous period as a dashed band, or a dashed line where several overlap', () => {
		const [, band, now] = buildOptions(args).series;
		expect(band).toMatchObject({ fill: 'whitesmoke', dash: [4, 4], width: 1 });
		expect(now!.dash).toBeUndefined();
		const line = buildOptions({
			...args,
			series: [{ ...args.series[0]!, previous: 'line' }, args.series[1]!]
		}).series[1]!;
		expect(line.dash).toEqual([4, 4]);
		expect(line.fill).toBeUndefined();
	});
	it('gives the pointer’s dot its line’s colour, ring or no ring', () => {
		const fill = buildOptions({ ...args, soFar: 'so far' }).cursor!.points!.fill as unknown as (
			u: unknown,
			i: number
		) => string;
		expect([fill(null, 1), fill(null, 2)]).toEqual(['gray', 'red']);
	});
	it('ends the line before the open period and says "so far" beside its value', () => {
		const u = { data: [[10, 20, 30]], valToPos: (v: number) => v };
		type Gaps = (u: unknown, s: number, a: number, b: number, g: number[][]) => number[][];
		type Value = (u: unknown, v: number | null, s: number, i: number) => string;
		const parts = (soFar?: string) => {
			const [, before, now] = buildOptions({ ...args, soFar }).series;
			return {
				gaps: (now!.gaps as unknown as Gaps)(u, 2, 0, 2, []),
				now: (i: number) => (now!.value as unknown as Value)(u, 7, 2, i),
				before: (before!.value as unknown as Value)(u, 7, 1, 2),
				ring: now!.points!.show
			};
		};
		const open = parts('so far');
		expect(open.gaps).toHaveLength(1);
		expect(open.gaps[0]![0]).toBeLessThan(20);
		expect(open.gaps[0]![1]).toBe(30);
		expect([open.now(1), open.now(2), open.before, open.ring]).toEqual([
			'7',
			'7 (so far)',
			'7',
			true
		]);
		const whole = parts();
		expect([whole.gaps, whole.now(2), whole.ring]).toEqual([[], '7', false]);
	});
});
