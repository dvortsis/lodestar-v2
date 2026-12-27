<script lang="ts">
	// Crawler and index state, icon + text, linking to Insights (§10.3). Narrow widths keep the icon
	// and hide the words visually; they stay in the accessible name. Numbers come from the server
	// through the formatters. The count is the searchable one, the figure Search and Insights show
	// (X-hidden-count), and is left out while unknown.
	import { onMount, type Component } from 'svelte';
	import IconBroadcast from '~icons/ph/broadcast-bold';
	import IconReady from '~icons/ph/check-circle-bold';
	import IconPause from '~icons/ph/pause-circle-bold';
	import IconRebuild from '~icons/ph/arrows-clockwise-bold';
	import IconWarning from '~icons/ph/warning-bold';
	import IconOffline from '~icons/ph/wifi-slash-bold';
	import IconUnknown from '~icons/ph/circle-dashed-bold';
	import IconConnecting from '~icons/ph/circle-notch-bold';
	import IconStarting from '~icons/ph/hourglass-medium-bold';
	import IconWarming from '~icons/ph/flame-bold';
	import IconStalled from '~icons/ph/warning-octagon-bold';
	import IconRestart from '~icons/ph/power-bold';
	import { resolve } from '$app/paths';
	import { m } from '$lib/paraglide/messages.js';
	import { formatCompact, formatCount } from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import Tooltip from '$lib/ui/overlays/Tooltip.svelte';
	import type { shellStatus } from './status.svelte';
	import type { Route } from './nav';
	import { useFleet } from '$lib/features/insights/workers/fleet.svelte';
	import type { PillKind } from './status';

	let { status, href = '/insights' }: { status: typeof shellStatus; href?: string } = $props();
	const state = $derived(status.pill);

	const icons: Record<PillKind, Component> = {
		unknown: IconUnknown,
		connecting: IconConnecting,
		reconnecting: IconOffline,
		busy: IconWarning,
		crawling: IconBroadcast,
		idle: IconReady,
		paused: IconPause,
		vpn_down: IconPause,
		waiting: IconPause,
		rebuilding: IconRebuild,
		failed: IconWarning,
		starting: IconStarting,
		warming: IconWarming,
		stalled: IconStalled,
		restart: IconRestart
	};
	const words: Record<PillKind, () => string> = {
		unknown: () => m.shell_status_placeholder(),
		connecting: () => m.shell_status_connecting(),
		reconnecting: () => m.shell_status_reconnecting(),
		busy: () => m.shell_status_busy(),
		crawling: () => m.shell_status_crawling(),
		idle: () => m.shell_status_idle(),
		paused: () => m.shell_status_paused(),
		vpn_down: () => m.shell_status_vpn_down(),
		waiting: () => m.shell_status_waiting(),
		rebuilding: () => m.shell_status_rebuilding(),
		failed: () => m.shell_status_failed(),
		starting: () => m.shell_status_starting(),
		warming: () => m.shell_status_warming(),
		stalled: () => m.shell_status_stalled(),
		restart: () => m.shell_status_restart()
	};
	// States that carry an explanation: a tooltip on the link and a polite announcement (the
	// words alone say "Stalled"; this says what it means and where to look).
	const help: Partial<Record<PillKind, () => string>> = {
		restart: () => m.shell_status_restart_help(),
		vpn_down: () => m.shell_status_vpn_down_help(),
		waiting: () =>
			state.waits === 'restart'
				? m.shell_status_waiting_restart_help()
				: m.shell_status_waiting_help(),
		starting: () => m.shell_status_starting_help(),
		warming: () => m.shell_status_warming_help(),
		stalled: () =>
			state.reason === 'index_lag' ? m.shell_status_lag_help() : m.shell_status_stalled_help()
	};

	// The top bar's stand-in link, still there while this is made, hands over the focus it has.
	let link: HTMLElement;
	const held = document.activeElement?.matches('[data-testid="status-pill"]');
	onMount(() => {
		if (held) link.focus({ preventScroll: true });
	});

	const locale = $derived(currentLocale());
	const showsCount = $derived(
		state.kind === 'crawling' ||
			state.kind === 'restart' ||
			state.kind === 'idle' ||
			state.kind === 'paused' ||
			state.kind === 'vpn_down' ||
			state.kind === 'starting' ||
			state.kind === 'warming' ||
			state.kind === 'stalled'
	);
	// The fleet (WK-17): " · N workers · X/h" after the count, with paused and offline when above zero.
	const fleet = useFleet(() => showsCount);

	const Icon = $derived(icons[state.kind]);
	const helpText = $derived(help[state.kind]?.() ?? '');
	/** What needs someone wears the warning sign; what stands still, a quiet one (kit: `data-state`). */
	const tone = $derived(
		/^(stalled|vpn_down|failed|waiting|reconnecting|busy|restart)$/.test(state.kind)
			? 'attention'
			: /^(crawling|idle)$/.test(state.kind)
				? 'ok'
				: 'idle'
	);
	const rate = $derived(
		state.kind === 'crawling' && status.perHour !== null
			? m.look_per_hour({ count: formatCount(status.perHour, locale) })
			: ''
	);
	const c = $derived(status.crawler);
	const count = $derived(
		state.kind === 'rebuilding'
			? m.shell_status_rebuild_progress({
					done: formatCount(state.done, locale),
					total: formatCount(state.total, locale)
				})
			: state.kind === 'warming'
				? m.shell_status_warming_counts({
						found: formatCompact(state.found ?? null, locale),
						stored: formatCompact(state.stored ?? null, locale)
					})
				: showsCount && state.searchable !== null
					? m.shell_status_searchable({ count: formatCompact(state.searchable, locale) })
					: ''
	);
</script>

<!-- One link whatever the state: a new element would drop the keyboard focus on it. -->
<Tooltip side="bottom" content={helpText}>
	{#snippet trigger({ props })}
		<a
			bind:this={link}
			{...props}
			href={resolve(
				(state.kind === 'restart'
					? '/settings'
					: state.kind === 'waiting'
						? '/welcome?next=/'
						: href) as Route
			)}
			data-testid="status-pill"
			data-kind={state.kind}
			data-state={tone}
			data-reason={state.reason}
			class="status-widget"
		>
			<span class="status-icon"><Icon aria-hidden="true" /></span>
			<span class="widget-words">
				<strong>{m.look_crawler()}</strong>
				<small
					><span data-testid="status-pill-text">{words[state.kind]()}</span>
					{#if rate}<span class="tabular-nums">· {rate}</span>{/if}
					{#if fleet.text}<span class="tabular-nums" data-testid="status-pill-fleet"
							>· {fleet.text}</span
						>{/if}</small
				>
			</span>
			{#if count}<span class="sr-only" data-testid="status-pill-count">{count}</span>{/if}
			<span class="sr-only">{m.shell_status_label()}</span>
		</a>
	{/snippet}
</Tooltip>
{#if c && !c.waiting && c.dht_nodes === 0}
	<a class="status-widget" data-state="attention" href={resolve('/insights/discover' as Route)}
		><span class="status-icon"><IconOffline aria-hidden="true" /></span><span class="widget-words"
			><strong>{m.look_connection()}</strong><small>{m.look_connection_none()}</small></span
		></a
	>
{/if}
<!-- Always present, so a change into "Needs attention" or "Starting" is announced; empty otherwise. "Restart needed" is announced by the restart watch's own region, so it is left out here. -->
<span class="sr-only" role="status" data-testid="status-pill-announce"
	>{state.kind === 'restart' ? '' : helpText}</span
>
