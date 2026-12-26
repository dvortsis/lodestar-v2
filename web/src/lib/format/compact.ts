import { DEFAULT_LOCALE, numberFormat, present, type MetricValue } from './shared';

const OPTS: Intl.NumberFormatOptions = {
	notation: 'compact',
	compactDisplay: 'short',
	maximumFractionDigits: 1
};
/** Under 1万 zh has no short form, and compact notation would leave it ungrouped: `1988`. */
const SMALL: Intl.NumberFormatOptions = { ...OPTS, useGrouping: true };

/** `1.2K`, `2.4M` (zh: `8.4万`). Only where metrics.md says so: KPIs, stage strip, pill, axis ticks. */
export function formatCompact(value: MetricValue, locale = DEFAULT_LOCALE): string {
	return present(value, (n) =>
		(Math.abs(n) < 10_000
			? numberFormat(locale, 'compact-small', SMALL)
			: numberFormat(locale, 'compact', OPTS)
		).format(n)
	);
}
