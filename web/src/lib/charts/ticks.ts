// Which edge labels a histogram draws, and how wide they are (L5). Apart from text.ts, which the
// line chart loads too.
import { measureText } from './text';

/** A computed `letter-spacing` or `word-spacing` ("normal", "1.92px") as px; 0 when normal. */
export const spacingPx = (value: string) => parseFloat(value) || 0;

/**
 * Width of `text` in `font` plus the CSS letter and word spacing the page adds (WCAG 1.4.12
 * text-spacing overrides set both; the canvas measures the font alone), in CSS px.
 */
export const labelWidth = (font: string, text: string, letter: number, word: number) =>
	measureText(font, text) + letter * [...text].length + word * (text.split(/[ \u00a0]/).length - 1);

/**
 * Which labels of a row of `widths.length` evenly spaced edges to draw, so no two touch. The first
 * is drawn from its edge rightwards, the last ends at its edge, the rest are centred on theirs.
 * They go at a regular stride wide enough for the widest label and to clear the first, which
 * reaches a whole width from its edge, not half. The last always shows, displacing any label that
 * would touch it; with no room for both ends, it shows alone. Unmeasured (`row` 0): the ends.
 *
 * `widths` are the labels' measured widths, `row` the row's width, both in CSS px.
 */
export function pickTicks(widths: readonly number[], row: number, gap: number): number[] {
	const last = widths.length - 1;
	if (last < 1) return last ? [] : [0];
	if (!(row > 0)) return [0, last];
	if (widths[0]! + gap + widths[last]! > row) return [last];
	const step = row / last;
	const most = Math.max(...widths);
	const stride = Math.max(
		1,
		Math.ceil((most + gap) / step),
		Math.ceil((widths[0]! + gap + most / 2) / step)
	);
	const picked = [0];
	for (let i = stride; i < last; i += stride)
		if (i * step + widths[i]! / 2 + gap + widths[last]! <= row) picked.push(i);
	return [...picked, last];
}
