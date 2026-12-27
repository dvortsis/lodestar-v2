import { DEFAULT_LOCALE, numberFormat, present, type MetricValue } from './shared';

/** Under 1万 zh has no short form, and compact notation alone would leave it ungrouped: `1988`. */
const opts = (useGrouping: boolean): Intl.NumberFormatOptions => ({
	notation: 'compact',
	maximumFractionDigits: 1,
	useGrouping
});

/** `1.2K`, `2.4M` (zh: `8.4万`). Only where metrics.md says so: KPIs, the status row, pill, axis ticks. */
export function formatCompact(value: MetricValue, locale = DEFAULT_LOCALE): string {
	return present(value, (n) => {
		const small = Math.abs(n) < 1e4;
		return numberFormat(locale, `compact${small}`, opts(small)).format(n);
	});
}
