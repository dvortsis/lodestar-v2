<script lang="ts">
	import { ticketed } from '$lib/api/download';
	import { PAGE_BODY, PAGE_FRAME, PAGE_H1, PAGE_HEADER } from '$lib/ui/layout/classes';
	// The Insights overview (§10.9): one story, top to bottom. This file only composes: the data and
	// the crawler controls live in `state.svelte.ts`, the URL contract in `query.ts`.
	import { untrack, type Component } from 'svelte';
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import { bucketTimeZone, formatDate } from '$lib/format';
	import { currentLocale, displayTimeZone } from '$lib/i18n/locale.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import { statusRef } from '$lib/shell/status-ref.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Button from '$lib/ui/controls/Button.svelte';
	import RelativeTime from '$lib/ui/labels/RelativeTime.svelte';
	import ContextBar from './ContextBar.svelte';
	import DetailLinks from './DetailLinks.svelte';
	import Exceptions from './Exceptions.svelte';
	import Hatch from './Hatch.svelte';
	import { healthNow, healthSentence, type HealthNow } from './health';
	import { resolve } from '$app/paths';
	import type { Loaded } from '$lib/features/shell/privacy/door';
	import type { Route } from './href';
	import Lazy from './Lazy.svelte';
	import { csvHref } from './links';
	import { isFirstHour, type Overview } from './model';
	import { needsCanonical, parseQuery, searchFor, type InsightsQuery } from './query';
	import Skeleton from './Skeleton.svelte';
	import StatusRow from './StatusRow.svelte';
	import { createInsights } from './state.svelte';
	import './insights.css';
	import './overview.css';

	const insights = createInsights();
	// The print layout loads after mount, so its markup and CSS are not in the route's first load.
	let Print = $state.raw<
		Component<{
			rangeText: string;
			compare: boolean;
			tz: string;
			health: HealthNow;
		}>
	>();
	$effect(() => {
		void import('../print/PrintReport.svelte').then(
			(mod) => (Print = mod.default),
			() => {}
		);
	});
	let contextHeight = $state(0);
	const locale = $derived(currentLocale());
	const params = $derived(page.url.searchParams);
	const query = $derived(parseQuery(params));
	const overview = $derived(insights.overview);

	// The URL is the state: a malformed one is replaced by what it parses to, with no error.
	$effect(() => {
		if (needsCanonical(params)) {
			void goto(resolve((page.url.pathname + searchFor(params, query)) as Route), {
				replaceState: true,
				keepFocus: true,
				noScroll: true
			});
		}
	});
	// One request per state change; Back and Forward land here too.
	const queryKey = $derived(JSON.stringify(query));
	$effect(() => {
		const q = queryKey;
		untrack(() => void insights.load(JSON.parse(q) as InsightsQuery));
	});
	$effect(() => insights.start());

	function setQuery(next: InsightsQuery) {
		void goto(resolve((page.url.pathname + searchFor(params, next)) as Route), {
			keepFocus: true,
			noScroll: true
		});
	}

	function jump(id: string) {
		const heading = document.getElementById(`insights-${id}-heading`);
		heading?.scrollIntoView({ block: 'start' });
		heading?.focus({ preventScroll: true });
	}

	// Palette-only commands (no keys); the registry loads on demand like the shell's.
	$effect(() => {
		let off: (() => void)[] = [];
		let gone = false;
		void import('$lib/keys').then(
			({ keys }) => {
				if (gone) return;
				const section = () => m.insights_overview_palette_section();
				off = [
					keys.register({
						id: 'insights.pause',
						title: () => m.insights_overview_pause(),
						section,
						keys: [],
						when: () => insights.crawler?.paused === false,
						run: () => void insights.pause()
					}),
					keys.register({
						id: 'insights.resume',
						title: () => m.insights_overview_resume(),
						section,
						keys: [],
						when: () => insights.crawler?.paused === true,
						run: () => void insights.resume()
					}),
					keys.register({
						id: 'insights.compare',
						title: () => m.insights_overview_compare(),
						section,
						keys: [],
						when: () => query.range !== 'all',
						run: () => setQuery({ ...query, compare: !query.compare })
					})
				];
			},
			() => {}
		); // the page has a button for each
		return () => {
			gone = true;
			off.forEach((f) => f());
		};
	});

	const rangeText = $derived.by(() => {
		if (query.range === 'custom' && query.from !== undefined && query.to !== undefined) {
			return m.insights_overview_text_custom({
				from: formatDate(query.from, locale, { timeZone: 'UTC' }),
				to: formatDate(query.to - 1, locale, { timeZone: 'UTC' })
			});
		}
		return {
			'24h': m.insights_overview_text_24h(),
			'7d': m.insights_overview_text_7d(),
			'30d': m.insights_overview_text_30d(),
			all: m.insights_overview_text_all(),
			custom: m.insights_overview_text_7d()
		}[query.range];
	});
	const fieldError = $derived(
		insights.error?.status === 400 &&
			(insights.error.field === 'from' || insights.error.field === 'to')
			? { field: insights.error.field, message: insights.error.message }
			: undefined
	);
	const notices = {
		paused: () => m.insights_overview_notice_paused(),
		resumed: () => m.insights_overview_notice_resumed()
	};
	const announcement = $derived(insights.notice ? notices[insights.notice]() : '');
	const paused = $derived(overview?.kpi.health.state === 'paused');
	// `cohort_stalled` from this response; the no-progress call needs `uptime_s`, so it is the status
	// pill's verdict. An index lag has its own exception, and a writer stall always comes with the
	// stale banner (the server sets both together), so neither adds a second warning.
	const stalled = $derived(
		!!overview &&
			!paused &&
			!overview.stale &&
			(overview.exceptions.some((e) => e.kind === 'cohort_stalled') ||
				(statusRef.current?.pill.kind === 'stalled' &&
					statusRef.current.pill.reason === 'no_progress'))
	);
	const now = $derived(overview && healthNow(overview.kpi.health, insights.crawler));
	const vpnDown = $derived(insights.crawler?.state === 'vpn_down');
	const waiting = $derived(insights.crawler?.state === 'waiting');
	const staleText: Record<string, () => string> = {
		paused: () =>
			waiting
				? m.insights_health_waiting()
				: vpnDown
					? m.insights_overview_stale_vpn()
					: m.insights_overview_stale_paused(),
		writer_stalled: () => m.insights_overview_stale_writer()
	};
	const staleReason = $derived(
		overview?.stale
			? (staleText[overview.stale.reason]?.() ??
					m.insights_overview_stale_other({ reason: overview.stale.reason }))
			: ''
	);
	const firstHour = $derived(!!overview && isFirstHour(insights.startup, paused, overview));
	const health = $derived(
		healthSentence({
			phase: insights.phase,
			overview,
			startup: insights.startup,
			startupCheck: insights.startupCheck,
			allTime: query.range === 'all',
			stalled,
			rangeText,
			locale,
			vpnDown,
			waiting
		})
	);
</script>

<Hatch />
<div class={PAGE_FRAME} data-page-frame="">
	<div class={PAGE_BODY}>
		<div
			class="ins-page"
			data-testid="insights-page"
			style:--ins-context-height="{contextHeight}px"
		>
			<!-- The print report has its own title (PrintReport). -->
			<header class="{PAGE_HEADER} print:hidden">
				<h1 class={PAGE_H1} tabindex="-1">{m.insights_overview_title()}</h1>
				<a class="link ls-focus target w-fit text-small" href="{resolve('/help')}/insights"
					>{m.help_link_insights()}</a
				>
			</header>
			{#if Print && overview}
				<Print
					{rangeText}
					compare={query.compare}
					tz={displayTimeZone()}
					health={now ?? overview.kpi.health}
				/>
			{/if}

			<ContextBar
				bind:height={contextHeight}
				{query}
				tz={displayTimeZone()}
				updatedAt={overview?.updated_at}
				crawler={insights.crawler}
				health={firstHour ? undefined : now}
				busy={insights.busy}
				crawlerError={insights.crawlerError}
				{fieldError}
				onrange={(range) => setQuery({ range, compare: query.compare })}
				oncustom={(from, to) => setQuery({ range: 'custom', from, to, compare: query.compare })}
				oncompare={(compare) => setQuery({ ...query, compare })}
				onpause={() => void insights.pause()}
				onresume={() => void insights.resume()}
				onintensity={(level) => void insights.setIntensity(level)}
				undo={insights.undo}
				onundo={() => void insights.undoIntensity()}
				onundohold={(held) => insights.holdUndo(held)}
			/>

			<!-- One plain sentence first (U25); it prints with the report (§10.9.6). -->
			{#if !fieldError}
				<p class="ins-health" data-testid="insights-health-sentence" data-kind={health.kind}>
					{health.text}
				</p>
			{/if}

			<div class="sr-only" role="status" aria-live="polite" data-testid="insights-announce">
				{announcement}
			</div>

			{#if insights.phase === 'error' && fieldError}
				<p class="ins-sentence" data-testid="insights-range-invalid">
					{m.insights_overview_range_invalid()}
				</p>
			{:else if insights.phase === 'error'}
				<Banner kind="error" title={m.insights_overview_error_title()}>
					{m.insights_overview_error_body()}
					{#snippet action()}
						<Button onclick={() => void insights.retry()} data-testid="insights-retry"
							>{m.insights_overview_retry()}</Button
						>
					{/snippet}
				</Banner>
			{:else if !overview}
				<Skeleton />
			{:else}
				{#if overview.privacy}
					<!-- Loaded only while something identifying is recorded (§10.10.12). -->
					<Lazy
						load={() => import('$lib/features/shell/privacy/door').then<Loaded>((d) => d.load())}
						props={{ overview, reload: insights.refresh }}
						height=""
					/>
				{/if}
				{#if stalled}
					<Banner kind="warning" title={m.insights_overview_stalled_title()}>
						<span data-testid="insights-stalled">{m.insights_overview_stalled_body()}</span>
					</Banner>
				{/if}

				<!-- Its links jump to sections the first hour doesn't render, so it waits for them. -->
				{#if !firstHour}
					<section
						id="insights-status"
						class="ins-section"
						aria-labelledby="insights-status-heading"
					>
						<h2 id="insights-status-heading" class="sr-only">
							{m.insights_overview_status_title()}
						</h2>
						<StatusRow {overview} onjump={jump} />
						<p class="ins-summary">{m.insights_overview_status_time()}</p>
					</section>
				{/if}

				{#if overview.stale}
					<Banner kind="warning" title={m.insights_overview_stale_title()}>
						<span data-testid="insights-stale">{staleReason}</span>
						{m.insights_overview_stale_since()}
						<RelativeTime seconds={overview.stale.since} />.
					</Banner>
				{/if}

				<!-- Held by the VPN guard (X-vpn-bind-ui), or waiting for the first crawl's answer: the
				     context bar says why, and there's nothing to Resume, so the paused scene (which says to) stays out. -->
				{#if (paused && !vpnDown && !waiting) || insights.startup === 'yes'}
					<Lazy
						load={() => import('./States.svelte')}
						props={{
							kind: paused && !vpnDown && !waiting ? ('paused' as const) : ('starting' as const),
							live: insights.live
						}}
						height="ins-sk-panel"
					/>
				{/if}

				<!-- Empty charts say nothing in the first hour; the pipeline above shows the progress. The charts
				     return as soon as something is searchable or needs attention (`isFirstHour`). -->
				{#if !firstHour}
					<!-- §10.9.6. The DOM is the wide order (trend, needs attention, funnel), so focus follows
				     what a keyboard user on a wide screen sees (WCAG 2.4.3). On a narrow screen CSS order
				     puts needs attention and the funnel before the trend, as the plan shows. -->
					<div class="ins-story" data-calm={overview.exceptions.length === 0 ? '' : undefined}>
						<section
							id="insights-movement"
							class="ins-section ins-movement"
							aria-labelledby="insights-movement-heading"
						>
							<h2 id="insights-movement-heading" class="ins-heading" tabindex="-1">
								{m.insights_overview_movement_title()}
							</h2>
							<p class="ins-sub">
								{m.insights_overview_movement_time({
									tz: bucketTimeZone(overview.range.bucket, displayTimeZone())
								})}
							</p>
							<Lazy
								load={() => import('./Movement.svelte')}
								props={{ overview, query, rangeText }}
								height="ins-sk-movement"
							/>
						</section>
						<section
							id="insights-exceptions"
							class="ins-section ins-exceptions"
							aria-labelledby="insights-exceptions-heading"
						>
							<h2 id="insights-exceptions-heading" class="ins-heading" tabindex="-1">
								{m.insights_overview_exceptions_title()}
							</h2>
							<p class="ins-sub">{m.insights_overview_exceptions_time()}</p>
							<Exceptions exceptions={overview.exceptions} />
							{#if overview.exceptions.length}
								<a
									class="ins-link target"
									href={resolve(csvHref('exceptions', query) as Route)}
									download
									onclick={ticketed}
									data-testid="insights-exceptions-csv">{m.insights_overview_csv()}</a
								>
							{/if}
						</section>
						<section
							id="insights-funnel"
							class="ins-section ins-funnel"
							aria-labelledby="insights-funnel-heading"
						>
							<h2 id="insights-funnel-heading" class="ins-heading" tabindex="-1">
								{m.insights_overview_funnel_heading()}
							</h2>
							<p class="ins-sub">{m.insights_overview_funnel_time()}</p>
							<Lazy
								load={() => import('./Funnel.svelte')}
								props={{ overview, query, rangeText }}
								height="ins-sk-funnel"
							/>
						</section>
					</div>

					<section
						id="insights-segments"
						class="ins-section"
						aria-labelledby="insights-segments-heading"
					>
						<h2 id="insights-segments-heading" class="ins-heading" tabindex="-1">
							{m.insights_overview_segments_title()}
						</h2>
						<p class="ins-sub">{m.insights_overview_segments_time()}</p>
						<Lazy
							load={() => import('./Segments.svelte')}
							props={{ segments: overview.segments, query, rangeText }}
							height="ins-sk-funnel"
						/>
					</section>

					<section id="insights-serve" class="ins-section" aria-labelledby="insights-serve-heading">
						<h2 id="insights-serve-heading" class="ins-heading" tabindex="-1">
							{m.insights_overview_serve_title()}
						</h2>
						<p class="ins-sub">{m.insights_overview_serve_time()}</p>
						<Lazy
							load={() => import('./ServePanel.svelte')}
							props={{ serve: overview.serve, query }}
							height="ins-sk-kpi"
						/>
					</section>
				{/if}

				<section id="insights-detail" class="ins-section" aria-labelledby="insights-detail-heading">
					<h2 id="insights-detail-heading" class="ins-heading" tabindex="-1">
						{m.insights_overview_detail_title()}
					</h2>
					<DetailLinks {query} />
				</section>
			{/if}
		</div>
	</div>
</div>
