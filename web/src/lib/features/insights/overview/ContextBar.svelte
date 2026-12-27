<script lang="ts">
	// The global context bar (§10.9): range, compare, last updated and the crawler's pause and
	// intensity. It stays usable when the overview fails to load. Compare is a parameter, not a
	// filter; every non-default range is a chip that resets it.
	import { tick } from 'svelte';
	import { resolve } from '$app/paths';
	import IconPause from '~icons/ph/pause-bold';
	import IconPlay from '~icons/ph/play-bold';
	import IconError from '~icons/ph/x-circle-bold';
	import IconRunning from '~icons/ph/check-circle-bold';
	import IconPaused from '~icons/ph/pause-circle-bold';
	import IconDegraded from '~icons/ph/warning-bold';
	import Button from '$lib/ui/controls/Button.svelte';
	import SegmentedControl from '$lib/ui/controls/SegmentedControl.svelte';
	import Lazy from './Lazy.svelte';
	import Chip from '$lib/ui/labels/Chip.svelte';
	import RelativeTime from '$lib/ui/labels/RelativeTime.svelte';
	import { formatDate } from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import { compareAllowed, dayOf, lastDay, type InsightsQuery, type RangeId } from './query';
	import type { CrawlerAction, CrawlerStatus, Intensity } from './state.svelte';
	import { healthWords, type HealthNow } from './health';
	import type { Overview } from './model';
	import { vpnDownText } from './vpn';
	import { wideScreen } from './wide.svelte';

	interface Props {
		height?: number;
		query: InsightsQuery;
		/** The display time zone (Language & region; the browser's for Automatic), and `updated_at`. */
		tz: string;
		updatedAt: number | undefined;
		crawler: CrawlerStatus | undefined;
		/** The process as the overview read it (§10.9.2); none before it's in, or in the first hour. */
		health?: HealthNow;
		busy: CrawlerAction | undefined;
		crawlerError: { action: CrawlerAction; message: string } | undefined;
		/** A server `400` for the custom range, shown on its field. */
		fieldError: { field: string; message: string } | undefined;
		onrange: (range: Exclude<RangeId, 'custom'>) => void;
		oncustom: (from: number, to: number) => void;
		oncompare: (on: boolean) => void;
		onpause: () => void;
		onresume: () => void;
		onintensity: (level: Intensity) => void;
		/** Shown for a few seconds after an intensity change (U26): the level now in force. `onundo` puts back the one before it. */
		undo?: { level: Intensity };
		onundo?: () => void;
		/** Focus entered or left the Undo line: the 10 s wait pauses while it is inside. */
		onundohold?: (held: boolean) => void;
	}
	let {
		height = $bindable(0),
		query,
		tz,
		updatedAt,
		crawler,
		health,
		busy,
		crawlerError,
		fieldError,
		onrange,
		oncustom,
		oncompare,
		onpause,
		onresume,
		onintensity,
		undo,
		onundo,
		onundohold
	}: Props = $props();

	const vpnDown = $derived(vpnDownText(crawler));
	const icons = {
		running: IconRunning,
		paused: IconPaused,
		degraded: IconDegraded,
		waiting: IconPaused
	};

	const screen = wideScreen();
	const wide = $derived(screen.current);
	let barHeight = $state(0);
	let topHeight = $state(0);
	// What stays over the page: headings scroll to under it.
	$effect(() => {
		height = wide ? barHeight : topHeight;
	});

	const locale = $derived(currentLocale());
	let shown = $state<RangeId>('7d');
	let editing = $state(false);
	let reveal = $state<'see' | 'focus'>();
	// What the server has: reset whenever the status is refetched, so a failed change snaps back.
	let level = $state<Intensity>('balanced');
	$effect(() => {
		if (crawler) level = crawler.intensity;
	});
	let fromDay = $state('');
	let toDay = $state('');

	// The URL is the state: follow it (Back and Forward included).
	const queryKey = $derived(JSON.stringify(query));
	$effect(() => {
		const q = JSON.parse(queryKey) as InsightsQuery;
		shown = q.range;
		reveal = undefined;
		editing = q.range === 'custom';
		if (q.range === 'custom' && q.from !== undefined && q.to !== undefined) {
			fromDay = dayOf(q.from);
			toDay = lastDay(q.to);
		}
	});

	const ranges = $derived([
		{ value: '24h', label: m.insights_overview_range_24h() },
		{ value: '7d', label: m.insights_overview_range_7d() },
		{ value: '30d', label: m.insights_overview_range_30d() },
		{ value: 'all', label: m.insights_overview_range_all() },
		{ value: 'custom', label: m.insights_overview_range_custom() }
	]);
	// One change at a time: while a request is in flight the state ignores another click (U26), and
	// the control shows what the server has again. The options are not disabled: that would drop
	// the keyboard focus from the radio.
	const changing = $derived(busy === 'intensity');
	const levels = $derived([
		{ value: 'low', label: m.insights_overview_intensity_low() },
		{ value: 'balanced', label: m.insights_overview_intensity_balanced() },
		{ value: 'aggressive', label: m.insights_overview_intensity_aggressive() }
	]);
	const nameOf = (v: Intensity) => levels.find((l) => l.value === v)?.label ?? '';
	let bar: HTMLElement | undefined = $state();
	let undoShown = false;
	// When the Undo line goes away while focus is on it (the button pressed, or the time up), focus
	// moves to the intensity control instead of falling to the page.
	$effect(() => {
		const has = !!undo;
		if (undoShown && !has) {
			const a = document.activeElement;
			// After the checked radio has followed the server's level.
			if (!a || a === document.body)
				void tick().then(() =>
					bar
						?.querySelector<HTMLElement>(
							'[data-testid="insights-intensity"] [role="radio"][aria-checked="true"]'
						)
						?.focus()
				);
		}
		undoShown = has;
	});
	const intensityEffect = $derived(
		crawler
			? {
					low: m.insights_overview_intensity_low_effect(),
					balanced: m.insights_overview_intensity_balanced_effect(),
					aggressive: m.insights_overview_intensity_aggressive_effect()
				}[crawler.intensity]
			: ''
	);
	const levelName = $derived(levels.find((l) => l.value === crawler?.intensity)?.label ?? '');
	const canCompare = $derived(compareAllowed({ ...query, range: shown }));

	function pick(value: string) {
		shown = value as RangeId;
		if (value === 'custom') {
			editing = true;
			// The form is in the part that scrolls away. A tap goes into it; the arrow keys, which may
			// only be passing "Custom", keep their place.
			if (!wide) reveal = document.activeElement?.matches(':focus-visible') ? 'see' : 'focus';
			if (!fromDay) fromDay = toDay = dayOf(Date.now() / 1000);
			return;
		}
		editing = false;
		onrange(value as Exclude<RangeId, 'custom'>);
	}

	// "Custom" pressed again with its form open, maybe far up the page: the radio itself does nothing.
	// On a first press the form isn't there yet.
	function again(e: Event) {
		if (!wide && (e.target as Element).ariaChecked === 'true') bar?.querySelector('input')?.focus();
	}

	function cancel() {
		shown = query.range;
		editing = query.range === 'custom';
	}

	const chip = $derived(
		query.range === 'custom' && query.from !== undefined && query.to !== undefined
			? m.insights_overview_chip_custom({
					from: formatDate(query.from, locale, { timeZone: 'UTC' }),
					to: formatDate(query.to - 1, locale, { timeZone: 'UTC' })
				})
			: query.range === 'all'
				? m.insights_overview_chip_all()
				: query.range === '24h'
					? m.insights_overview_chip_24h()
					: query.range === '30d'
						? m.insights_overview_chip_30d()
						: ''
	);
	const actionText = {
		pause: () => m.insights_overview_action_pause(),
		resume: () => m.insights_overview_action_resume(),
		intensity: () => m.insights_overview_action_intensity()
	};
</script>

<!-- Below x-large only the range and Pause stay on screen; the rest scrolls away with the page, so a
     tap meant for a chart can't land on the intensity (VA-017). -->
{#snippet pause(paused: boolean)}
	{#if paused}
		<Button
			variant="primary"
			dense
			loading={busy === 'resume'}
			onclick={onresume}
			data-testid="insights-resume"
		>
			<IconPlay class="ins-icon-s" aria-hidden="true" /><span class="ins-pause-text"
				>{m.insights_overview_resume()}</span
			>
		</Button>
	{:else}
		<Button
			variant="secondary"
			dense
			loading={busy === 'pause'}
			onclick={onpause}
			data-testid="insights-pause"
		>
			<IconPause class="ins-icon-s" aria-hidden="true" /><span class="ins-pause-text"
				>{m.insights_overview_pause()}</span
			>
		</Button>
	{/if}
{/snippet}
<!-- Beside the control that failed: under the row that stays, or in the bar. -->
{#snippet failed()}
	{#if crawlerError}
		<span class="ins-error" role="alert" data-testid="insights-crawler-error">
			<IconError class="ins-icon-s" aria-hidden="true" />
			{m.insights_overview_crawler_failed({ action: actionText[crawlerError.action]() })}
			{crawlerError.message}
		</span>
	{/if}
{/snippet}
{#snippet compare()}
	<Button
		variant={query.compare && canCompare ? 'primary' : 'secondary'}
		dense
		aria-pressed={query.compare && canCompare}
		disabled={!canCompare}
		aria-describedby={canCompare ? undefined : 'ins-compare-why'}
		onclick={() => oncompare(!query.compare)}
		data-testid="insights-compare"
	>
		{m.insights_overview_compare()}
	</Button>
	{#if !canCompare}
		<span id="ins-compare-why" class="ins-muted" data-testid="insights-compare-why"
			>{m.insights_overview_compare_unavailable()}</span
		>
	{/if}
	{#if chip}
		<Chip
			removeLabel={m.insights_overview_chip_remove({ range: chip })}
			onremove={() => onrange('7d')}
		>
			<span data-testid="insights-range-chip">{chip}</span>
		</Chip>
	{/if}
	<span class="ins-grow ins-muted ins-updated">
		{m.insights_overview_updated()}
		<RelativeTime seconds={updatedAt} timeZone={tz} />
	</span>
	<span class="ins-muted" data-testid="insights-tz">{m.insights_overview_tz({ tz })}</span>
{/snippet}

<div bind:this={bar} bind:clientHeight={barHeight} class="ins-bar" data-testid="insights-bar">
	<!-- The radio inside is the control, by key too. -->
	<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
	<div bind:clientHeight={topHeight} class="ins-row ins-bar-top" onclick={again}>
		<SegmentedControl
			options={ranges}
			bind:value={shown}
			label={m.insights_overview_range_label()}
			onchange={pick}
		/>
		{#if wide}
			{@render compare()}
		{:else if crawler}
			{#if crawler.state !== 'waiting'}{@render pause(crawler.paused)}{/if}
			{@render failed()}
		{/if}
	</div>
	{#if !wide}<div class="ins-row">{@render compare()}</div>{/if}

	{#if editing}
		<Lazy
			load={() => import('./CustomRange.svelte')}
			props={{ from: fromDay, to: toDay, fieldError, reveal, onapply: oncustom, oncancel: cancel }}
			height="ins-sk-custom"
		/>
	{/if}

	<div class="ins-row ins-crawler">
		{#if crawler && wide && crawler.state !== 'waiting'}{@render pause(crawler.paused)}{/if}
		{#if health}
			{@const Icon = icons[health.state]}
			{@const words = healthWords(health)}
			<span class="ins-note" data-testid="insights-health" data-state={health.state}>
				<Icon class="ins-icon-s" aria-hidden="true" />
				<span class="sr-only">{m.insights_overview_kpi_health()}</span>
				<b data-testid="insights-health-state">{words.state}</b>
				{#if words.reason}<span class="ins-muted" data-testid="insights-health-reason"
						>{words.reason}</span
					>{/if}
			</span>
		{/if}
		{#if crawler}
			{#if crawler.intensity_env}
				<span data-testid="insights-intensity-locked">
					{m.insights_overview_intensity_locked({
						level: levelName,
						variable: crawler.intensity_env
					})}
				</span>
			{:else}
				<span data-testid="insights-intensity" class="contents"
					><SegmentedControl
						options={levels}
						bind:value={level}
						label={m.insights_overview_intensity_label()}
						dense
						onchange={(v) => {
							if (changing) level = crawler.intensity;
							else onintensity(v as Intensity);
						}}
					/></span
				>
			{/if}
			<span class="ins-muted ins-sentence" data-testid="insights-intensity-effect"
				>{intensityEffect}</span
			>
			{#if crawler.state === 'waiting'}
				<span class="ins-note ins-sentence" data-testid="insights-waiting">
					<IconPause class="ins-icon-s" aria-hidden="true" />{crawler.waiting === 'restart'
						? m.insights_overview_waiting_restart()
						: m.insights_overview_waiting()}
					<a class="link ls-focus" href="{resolve('/welcome')}?next=/insights"
						>{crawler.waiting === 'restart'
							? m.insights_overview_waiting_how()
							: m.insights_overview_waiting_answer()}</a
					>
				</span>
			{:else if vpnDown}
				<span class="ins-note ins-sentence" data-testid="insights-vpn-down">
					<IconPause class="ins-icon-s" aria-hidden="true" />{vpnDown}
				</span>
			{/if}
		{:else}
			<span class="ins-muted">{m.insights_overview_crawler_unknown()}</span>
		{/if}
		<!-- The region is always there so a screen reader announces the text when it appears. -->
		<span
			class="ins-undo"
			role="status"
			data-testid="insights-intensity-undo"
			onfocusin={() => onundohold?.(true)}
			onfocusout={() => onundohold?.(false)}
		>
			{#if undo && crawler}
				{m.insights_overview_intensity_undo_text({ level: nameOf(undo.level) })}
				<Button
					dense
					onclick={() => onundo?.()}
					loading={changing}
					data-testid="insights-intensity-undo-button">{m.insights_overview_undo()}</Button
				>
			{/if}
		</span>
		{#if wide}{@render failed()}{/if}
	</div>
</div>
