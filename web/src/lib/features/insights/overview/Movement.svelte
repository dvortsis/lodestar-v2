<script lang="ts">
	// Level 2, Movement (§10.9.2): two separate, aligned line charts on the same times, never a
	// dual axis. A null point is a gap (paused or not running), never 0. With Compare on, the
	// previous period is a shaded band under the line. Hour buckets and annotations are shown in the display zone,
	// day buckets in UTC, as the server counts them (docs/metrics.md §2, X-labels).
	import LineChart from '$lib/charts/LineChart.svelte';
	import { ticketed } from '$lib/api/download';
	import {
		bucketTimeZone,
		formatCompact,
		formatCount,
		formatDateFull,
		type MetricValue
	} from '$lib/format';
	import { currentLocale, displayTimeZone } from '$lib/i18n/locale.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import ChartPanel from './ChartPanel.svelte';
	import { resolve } from '$app/paths';
	import type { Route } from './href';
	import { csvHref } from './links';
	import { importText } from './imports';
	import { lastIsOpen, type Overview } from './model';
	import type { InsightsQuery } from './query';

	interface Props {
		overview: Overview;
		query: InsightsQuery;
		/** The range as a phrase for summaries ("the last 7 days"). */
		rangeText: string;
	}
	let { overview, query, rangeText }: Props = $props();

	const locale = $derived(currentLocale());
	const bucket = $derived(overview.range.bucket);
	const zone = $derived(displayTimeZone());
	const tz = $derived(bucketTimeZone(bucket, zone));
	const times = $derived(overview.trend.map((p) => p.at));
	const unit = $derived(
		bucket === 'hour' ? m.insights_overview_per_hour() : m.insights_overview_per_day()
	);
	const prev = $derived.by(() => {
		const p = overview.previous?.trend;
		if (!p) return undefined;
		if (p.length !== overview.trend.length) {
			if (import.meta.env.DEV)
				console.warn('insights: previous trend length differs; comparison dropped');
			return undefined;
		}
		return p;
	});
	let failed = $state(false);
	const open = $derived(lastIsOpen(overview.trend, bucket, overview.updated_at));
	const soFar = $derived(m.insights_overview_so_far());
	const summary = (title: string) =>
		m.insights_overview_chart_summary({ title, unit, range: rangeText }) +
		(open
			? ` ${bucket === 'hour' ? m.insights_overview_open_hour() : m.insights_overview_open_day()}`
			: '');

	function series(field: 'searchable' | 'harvested', label: string) {
		const own = { label, values: overview.trend.map((p) => p[field]), token: '--data-1' };
		return prev
			? [
					{
						label: m.insights_overview_previous_period(),
						values: prev.map((p) => p[field]),
						token: '--color-muted-text',
						previous: 'band' as const
					},
					own
				]
			: [own];
	}
	const fmt = (v: number | null | undefined) => formatCount(v, locale);
	// Harvested counts are always approximate (metrics.md §6.3).
	const approxCount = (v: MetricValue, l?: string) =>
		formatCount({ value: typeof v === 'object' && v !== null ? v.value : v, approx: true }, l);
	function rows(field: 'searchable' | 'harvested') {
		return overview.trend.map((p, i) => ({
			at:
				formatDateFull(p.at, locale, { timeZone: tz, bucket }) +
				(open && i === overview.trend.length - 1 ? ` (${soFar})` : ''),
			value: field === 'harvested' ? approxCount(p[field], locale) : fmt(p[field]),
			previous:
				field === 'harvested' ? approxCount(prev?.[i]?.[field], locale) : fmt(prev?.[i]?.[field])
		}));
	}
	const columns = (label: string) => [
		{ key: 'at', label: m.insights_overview_col_time() },
		{ key: 'value', label, numeric: true },
		...(prev
			? [{ key: 'previous', label: m.insights_overview_previous_period(), numeric: true }]
			: [])
	];

	const kindText: Record<string, (text: string) => string> = {
		restart: (t) => m.insights_overview_note_restart({ version: t }),
		stopped: () => m.insights_overview_note_stopped(),
		paused: () => m.insights_overview_note_paused(),
		resumed: () => m.insights_overview_note_resumed(),
		intensity: (t) => {
			const level = Object.hasOwn(levelText, t) ? levelText[t]!() : undefined;
			return level
				? m.insights_overview_note_intensity({ level })
				: m.insights_overview_note_intensity_changed();
		}
	};
	// The server sends the setting's value; show its label, Insights' own messages with the same words
	// as Settings. A level or kind this build doesn't know (or a name like "constructor", which the
	// own-key checks keep off the prototype) is a sentence of its own, never the raw English word.
	const levelText: Record<string, () => string> = {
		low: () => m.insights_overview_level_low(),
		balanced: () => m.insights_overview_level_balanced(),
		aggressive: () => m.insights_overview_level_aggressive()
	};
	const note = (a: Overview['annotations'][number]) =>
		importText(a, locale) ??
		(Object.hasOwn(kindText, a.kind) ? kindText[a.kind]!(a.text) : undefined) ??
		m.insights_overview_note_unrecognised();
</script>

<!-- What "searchable" is made of; the tile above has the sum. -->
<p class="ins-summary" data-testid="insights-index-parts">
	{m.insights_overview_stage_index_hint()} · {m.insights_import_crawled()}
	<span data-testid="insights-kpi-crawled"
		>{formatCount(overview.kpi.searchable_crawled, locale)}</span
	>
	· {m.insights_overview_kpi_imported()}
	<span data-testid="insights-kpi-imported">{formatCount(overview.kpi.imported, locale)}</span
	>{#if overview.kpi.imported === null}<span class="sr-only"
			>{m.insights_overview_not_measured()}</span
		>{/if}
</p>

<div class="ins-col" data-testid="insights-movement-charts">
	{#each [{ id: 'new', field: 'searchable' as const, title: m.insights_overview_chart_new(), csv: 'trend' }, { id: 'harvested', field: 'harvested' as const, title: m.insights_overview_chart_harvested(), csv: undefined }] as c (c.id)}
		<ChartPanel
			id="ins-{c.id}"
			title={c.title}
			summary={summary(c.title)}
			caption={c.title}
			columns={columns(c.title)}
			rows={rows(c.field)}
			csv={c.csv}
			{query}
			forceTable={failed}
			testid="insights-chart-{c.id}"
		>
			<LineChart
				{times}
				series={series(c.field, c.title)}
				label={summary(c.title)}
				soFar={open ? soFar : undefined}
				{unit}
				format={c.field === 'harvested' ? approxCount : formatCount}
				axisFormat={formatCompact}
				{bucket}
				timeZone={tz}
				timeLabel={m.insights_overview_col_time()}
				onerror={() => (failed = true)}
				testid="insights-line-{c.id}"
			/>
		</ChartPanel>
	{/each}
</div>

{#if overview.annotations.length}
	<div class="ins-plain" data-testid="insights-annotations">
		<div class="ins-card-head">
			<h3 class="ins-card-title">{m.insights_overview_annotations()}</h3>
			<a
				class="ins-link target"
				href={resolve(csvHref('annotations', query) as Route)}
				download
				onclick={ticketed}
				data-testid="insights-annotations-csv">{m.insights_overview_csv()}</a
			>
		</div>
		<ol class="ins-list">
			{#each overview.annotations as a, i (a.at + a.kind + i)}
				<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
				<li
					class="ins-item-row"
					tabindex="0"
					aria-label="{note(a)}, {formatDateFull(a.at, locale, { timeZone: zone })}"
					data-testid="insights-annotation-{a.kind}"
				>
					<span>{note(a)}</span>
					<span class="ins-muted ins-num">{formatDateFull(a.at, locale, { timeZone: zone })}</span>
				</li>
			{/each}
		</ol>
	</div>
{/if}
