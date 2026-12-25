<script lang="ts">
	// A worker's status as icon + text (§19.7), with "Clock off" beside it when its clock is skewed and
	// "VPN down" when it says its crawl interface is down (X-vpn-worker-status).
	// The icon is decorative; the text carries the state.
	import { m } from '$lib/paraglide/messages.js';
	import { statusInk } from '$lib/ui/status';
	import IconOnline from '~icons/ph/check-circle-bold';
	import IconDraining from '~icons/ph/hourglass-medium-bold';
	import IconPaused from '~icons/ph/pause-circle-bold';
	import IconOffline from '~icons/ph/wifi-slash-bold';
	import IconQuarantined from '~icons/ph/shield-slash-bold';
	import IconClock from '~icons/ph/clock-bold';
	import type { Worker } from './logic';

	let { worker: w }: { worker: Worker } = $props();

	const LOOK = {
		online: { icon: IconOnline, ink: statusInk.success, text: m.workers_status_online },
		draining: { icon: IconDraining, ink: statusInk.info, text: m.workers_status_draining },
		paused: { icon: IconPaused, ink: statusInk.info, text: m.workers_status_paused },
		offline: { icon: IconOffline, ink: statusInk.warning, text: m.workers_status_offline },
		quarantined: { icon: IconQuarantined, ink: statusInk.error, text: m.workers_status_quarantined }
	} as const;
	const DRAINED = { icon: IconDraining, ink: statusInk.info, text: m.workers_status_drained };
	const look = $derived(w.status === 'offline' && w.drained ? DRAINED : LOOK[w.status]);
</script>

<span class="inline-flex flex-wrap items-center gap-x-3 gap-y-1" data-status={w.status}>
	<span class="inline-flex items-center gap-1">
		<look.icon class="size-4 shrink-0 {look.ink}" aria-hidden="true" />{look.text()}
	</span>
	{#if w.vpn_down && w.status !== 'offline'}
		<span class="inline-flex items-center gap-1" data-vpn-down>
			<IconPaused
				class="size-4 shrink-0 {statusInk.info}"
				aria-hidden="true"
			/>{m.workers_vpn_down()}
		</span>
	{/if}
	{#if w.clock_skewed && w.status !== 'offline'}
		<span class="inline-flex items-center gap-1" data-clock-off>
			<IconClock
				class="size-4 shrink-0 {statusInk.warning}"
				aria-hidden="true"
			/>{m.workers_clock_off()}
		</span>
	{/if}
</span>
