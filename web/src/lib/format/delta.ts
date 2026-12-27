import { DASH, DEFAULT_LOCALE, MINUS, numberFormat, present, type MetricValue } from './shared';

export type DeltaKind = 'count' | 'compact' | 'points';

const EXCEPT_ZERO = 'exceptZero';
const OPTS: Record<DeltaKind, Intl.NumberFormatOptions> = {
	count: { maximumFractionDigits: 0, signDisplay: EXCEPT_ZERO },
	compact: { notation: 'compact', maximumFractionDigits: 1, signDisplay: EXCEPT_ZERO },
	points: { minimumFractionDigits: 1, maximumFractionDigits: 1, signDisplay: EXCEPT_ZERO }
};

/**
 * A signed change: `+1,240`, `−3`, `0`. The change of a ratio is in points, a number without "%":
 * `−3.2`, `0.0`; the text beside it says "points". Uses the metric's own number options plus
 * `signDisplay: 'exceptZero'` and replaces the hyphen-minus with U+2212. A value that rounds to zero
 * prints unsigned. Pair with an icon and the period text, never colour alone.
 */
export function formatDelta(
	value: MetricValue,
	locale = DEFAULT_LOCALE,
	kind: DeltaKind = 'count'
): string {
	const opts = OPTS[kind];
	if (!opts) return DASH; // an unknown kind from untyped callers: never throw
	return present(value, (n) => {
		// Compact notation leaves a number it can't shorten ungrouped (zh, under 1万), as in compact.ts.
		const small = kind === 'compact' && Math.abs(n) < 1e4;
		return numberFormat(
			locale,
			`delta-${kind}${small}`,
			small ? { ...opts, useGrouping: true } : opts
		)
			.format(kind === 'points' ? n * 100 : n)
			.replaceAll('-', MINUS);
	});
}
