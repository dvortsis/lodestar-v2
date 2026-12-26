<script lang="ts">
	// Level 1 (§10.9.1): one row of five tiles, the stages in the order a torrent takes, each with its
	// number, what the number counts and its time base, then the figures that go with that stage. An
	// ordered list of links to the level that explains the stage, and its own text equivalent: the
	// exact count is read out where the compact one shows. Every number is a response field through its
	// formatter; a null is a dash with its reason, never 0, and a change shows only when sent.
	import Delta from '$lib/charts/Delta.svelte';
	import {
		formatCompact,
		formatCount,
		formatPercent,
		formatSpan,
		type DeltaKind,
		type MetricValue
	} from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import { hasFinishedImport, plusImported } from './imports';
	import { STAGES, type Stage } from './links';
	import { TILE_TARGET, type Overview } from './model';

	interface Props {
		overview: Pick<Overview, 'stages' | 'kpi' | 'annotations'>;
		onjump: (target: string) => void;
	}
	let { overview, onjump }: Props = $props();

	const locale = $derived(currentLocale());
	const stages = $derived(overview.stages);
	const kpi = $derived(overview.kpi);
	const text: Record<Stage, { name: () => string; hint: () => string; base: () => string }> = {
		discover: {
			name: m.insights_stage_discover,
			hint: m.insights_overview_stage_discover_hint,
			base: m.insights_overview_stage_time_harvest
		},
		fetch: {
			name: m.insights_stage_fetch,
			hint: m.insights_overview_stage_fetch_hint,
			base: m.insights_overview_stage_time_range
		},
		understand: {
			name: m.insights_stage_understand,
			hint: m.insights_overview_stage_understand_hint,
			base: m.insights_overview_stage_time_range
		},
		index: {
			name: m.insights_stage_index,
			hint: m.insights_overview_stage_index_hint,
			base: m.insights_overview_stage_time_now
		},
		serve: {
			name: m.insights_stage_serve,
			hint: m.insights_overview_stage_serve_hint,
			base: m.insights_overview_stage_time_range
		}
	};
	// Said last in each link's name: what's on the tile, then where it goes.
	const target = {
		funnel: m.insights_overview_funnel_heading,
		segments: m.insights_overview_segments_title,
		movement: m.insights_overview_movement_title,
		serve: m.insights_overview_serve_title
	};
	const value = (stage: Stage): MetricValue =>
		stage === 'discover' ? { value: stages.discover, approx: true } : stages[stage];
	const about = (seconds: number | null) => formatSpan({ value: seconds, approx: true }, locale);
	const plus = $derived(plusImported(kpi.new_searchable_imported, locale));
</script>

{#snippet change(key: string, v: number | null, kind: DeltaKind, against: string)}
	{#if v !== null}<Delta value={v} {kind} text={against} testid="insights-kpi-{key}-delta" />{/if}
{/snippet}
{#snippet more(key: string, figure: string, words: string)}
	<span class="ins-stage-more"
		><b data-testid="insights-kpi-{key}-value">{figure}</b>
		{words}</span
	>
{/snippet}

<nav aria-label={m.insights_overview_strip_label()} data-testid="insights-tiles">
	<ol class="ins-strip">
		{#each STAGES as stage (stage)}
			<li>
				<a
					class="ins-stage"
					href="#insights-{TILE_TARGET[stage]}"
					data-testid="insights-stage-{stage}"
					onclick={(e) => {
						e.preventDefault();
						onjump(TILE_TARGET[stage]);
					}}
				>
					<span class="ins-stage-name">{text[stage].name()}</span>
					<span
						class="ins-stage-value"
						aria-hidden="true"
						data-testid="insights-stage-{stage}-value">{formatCompact(value(stage), locale)}</span
					>
					<span class="sr-only" data-testid="insights-stage-{stage}-exact"
						>{stages[stage] === null
							? stage === 'index'
								? m.insights_overview_search_off()
								: m.insights_overview_not_measured()
							: formatCount(value(stage), locale)}</span
					>
					<span class="ins-muted">{text[stage].hint()}</span>
					<span class="ins-muted" data-testid="insights-stage-{stage}-base"
						>{text[stage].base()}</span
					>
					{#if stage === 'discover'}
						{@render more(
							'yield',
							formatPercent(kpi.yield, locale, 1),
							m.insights_overview_tile_yield()
						)}
						{@render change(
							'yield',
							kpi.yield_delta,
							'points',
							m.insights_overview_vs_previous_points()
						)}
						{#if kpi.yield === null}<span class="ins-muted" data-testid="insights-kpi-yield-none"
								>{m.insights_overview_no_completed_cohorts()}</span
							>{/if}
					{:else if stage === 'fetch'}
						{@render more(
							'time',
							about(kpi.time_to_searchable_p50_s),
							m.insights_overview_tile_time()
						)}
						{@render more(
							'time-p95',
							about(kpi.time_to_searchable_p95_s),
							m.insights_overview_tile_time_p95()
						)}
						{#if kpi.time_to_searchable_p50_s === null}<span
								class="ins-muted"
								data-testid="insights-kpi-time-none"
								>{m.insights_overview_no_completed_cohorts()}</span
							>{/if}
					{:else if stage === 'index'}
						{@render change(
							'searchable',
							kpi.searchable_delta,
							'compact',
							m.insights_overview_vs_previous()
						)}
						{#if hasFinishedImport(overview.annotations) && kpi.searchable_delta !== null}<span
								class="ins-muted"
								data-testid="insights-kpi-delta-import">{m.insights_import_delta_note()}</span
							>{/if}
						{@render more(
							'new',
							formatCompact(kpi.new_searchable, locale),
							m.insights_overview_tile_new()
						)}
						{@render change(
							'new',
							kpi.new_searchable_delta,
							'compact',
							m.insights_overview_vs_previous()
						)}
						{#if plus}<span class="ins-muted" data-testid="insights-kpi-new-imported">{plus}</span
							>{/if}
					{/if}
					<span class="sr-only"
						>{m.insights_overview_tile_goto({ section: target[TILE_TARGET[stage]]() })}</span
					>
				</a>
			</li>
		{/each}
	</ol>
</nav>
