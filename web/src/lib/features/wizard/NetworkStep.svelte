<script lang="ts">
	// The Network check step: is the DHT port reachable from outside (§10.10.10, §18.7)? Live from
	// `GET /network/check`, read until the server has an answer; Retest restarts the measurement.
	import { getContext, onDestroy, untrack, type Snippet } from 'svelte';
	import { m } from '$lib/paraglide/messages.js';
	import { formatCount } from '$lib/format';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import { createNetworkCheck } from './network.svelte';
	import { VPN_GUIDE } from './guide';

	const net = createNetworkCheck();
	// Nothing to check while the crawl waits (WizardPage's hold): no DHT node has been contacted.
	const held = getContext<(() => boolean) | undefined>('wizard-held') ?? (() => false);
	let going = false;
	$effect(() => {
		if (held() || going) return;
		going = true;
		untrack(() => net.start());
	});
	// The help for an unreachable port goes below the Back/Continue row (WizardPage's slot): it is
	// advice, not a prerequisite of Continue, so its arrival moves nothing above it.
	const setAfter = getContext<((s?: Snippet) => void) | undefined>('wizard-after');
	onDestroy(() => {
		net.destroy();
		setAfter?.(undefined);
	});

	const check = $derived(net.check);
	const off = $derived(check?.reason === 'dht_off');
	// One small polite region: it changes only when the verdict does, not on each progress tick.
	const verdict = $derived(
		!check || off
			? ''
			: check.reachable === true
				? m.wizard_net_reachable()
				: check.reachable === false
					? m.wizard_net_unreachable()
					: ''
	);
	const reasons = {
		dht_off: () => m.wizard_net_reason_dht_off(),
		bootstrapping: () => m.wizard_net_reason_bootstrapping(),
		measuring: () => m.wizard_net_reason_measuring(),
		unsolicited_queries: () => m.wizard_net_reason_ok(),
		few_unsolicited_sources: () => m.wizard_net_reason_few(),
		no_unsolicited_queries: () => m.wizard_net_reason_none()
	};
	// Every text the reason line can show, for the hidden copies that size it.
	const sized = Object.keys(reasons) as (keyof typeof reasons)[];
	const view = $derived.by(() => {
		if (!check) return { kind: 'info' as const, title: m.wizard_net_loading() };
		if (off) return { kind: 'info' as const, title: m.wizard_net_off() };
		if (check.reachable === true)
			return { kind: 'success' as const, title: m.wizard_net_reachable() };
		if (check.reachable === false)
			return { kind: 'warning' as const, title: m.wizard_net_unreachable() };
		return { kind: 'info' as const, title: m.wizard_net_measuring() };
	});
	$effect(() => {
		setAfter?.(check && check.reachable !== true && !off ? help : undefined);
	});
</script>

<!-- Safety first (UI review U4): it works either way, what others see, and why a VPN is the safe choice. -->
<p class="text-body font-semibold" data-testid="wizard-net-lead">{m.wizard_net_lead()}</p>
<p class="text-body" data-testid="wizard-net-see">
	{m.wizard_net_see()}
	<!-- eslint-disable svelte/no-navigation-without-resolve -- an external https link to the user guide -->
	<a class="link ls-focus" href={VPN_GUIDE} target="_blank" rel="noopener noreferrer"
		>{m.wizard_net_vpn_guide()}<span class="sr-only"> {m.wizard_new_tab()}</span></a
	>
	<!-- eslint-enable svelte/no-navigation-without-resolve -->
</p>
<div class="sr-only" role="status" aria-live="polite">{verdict}</div>

<div class="flex flex-col gap-3" data-testid="wizard-net">
	{#if held()}
		<Banner kind="info" live={false}>{m.wizard_net_waits()}</Banner>
	{:else}{@render results()}{/if}
</div>

{#snippet results()}
	<div>
		<Button onclick={() => net.retestNow()} loading={net.retest === 'busy'}>
			{net.retest === 'busy' ? m.wizard_net_retesting() : m.wizard_net_retest()}
		</Button>
	</div>
	{#if net.failed && !check}
		<Banner kind="error">{m.wizard_net_error()}</Banner>
	{:else}
		<!-- The answer's text sits in a grid cell with every text it could be (hidden, not read), so
		     the banner is as tall as the tallest at this width: loading, then any answer, moves nothing
		     below it (X-welcome-network-step). -->
		<Banner kind={view.kind} title={view.title} live={false}>
			<div class="answer">
				{#if !check}
					<span class="cell" aria-hidden="true">&nbsp;</span>
				{:else}
					<span class="cell">
						{reasons[check.reason]()}
						{#if check.reachable === null && !off}
							<span data-testid="wizard-net-progress"
								>{m.wizard_net_progress({
									seconds: formatCount(check.measured_s),
									total: formatCount(check.min_window_s)
								})}</span
							>
						{/if}
					</span>
				{/if}
				{#each sized as k (k)}
					<span class="cell" aria-hidden="true"
						>{reasons[k]()}
						{#if k === 'bootstrapping' || k === 'measuring'}
							{m.wizard_net_progress({ seconds: '600', total: '600' })}
						{/if}</span
					>
				{/each}
			</div>
		</Banner>
		<!-- The address line is stacked like the answer: the widest an IPv4 address and port can be, hidden. -->
		<div class="answer text-body text-muted-text">
			{#if check?.external.ip && check.external.port !== null}
				<p class="cell" data-testid="wizard-net-address">
					{m.wizard_net_address({ ip: check.external.ip, port: String(check.external.port) })}
				</p>
			{/if}
			<p class="cell" aria-hidden="true">
				{m.wizard_net_address({ ip: '255.255.255.255', port: '65535' })}
			</p>
		</div>
		{#if check && net.failed}<Banner kind="warning">{m.wizard_net_error()}</Banner>{/if}
		{#if check && net.stopped}<p class="text-muted-text">{m.wizard_net_stopped()}</p>{/if}
	{/if}
	{#if net.retest === 'limited'}
		<Banner kind="info">
			<span data-testid="wizard-net-limited"
				>{net.retryAfter === undefined
					? m.wizard_net_limited()
					: m.wizard_net_limited_in({ seconds: formatCount(net.retryAfter) })}</span
			>
		</Banner>
	{:else if net.retest === 'error'}
		<Banner kind="error">{m.wizard_net_retest_error()}</Banner>
	{/if}
{/snippet}

{#snippet help()}
	<section class="flex flex-col gap-2">
		<h3 class="text-body-lg font-semibold">{m.wizard_net_help_title()}</h3>
		<ul class="list-disc ps-4 text-body">
			<li>{m.wizard_net_help_still()}</li>
			<li>{m.wizard_net_help_vpn()}</li>
		</ul>
		<!-- Port forwarding is for those who know what it exposes, so it starts closed. -->
		<details class="text-body" data-testid="wizard-net-forward">
			<summary class="cursor-pointer font-medium">{m.wizard_net_help_know()}</summary>
			<p class="mt-2">{m.wizard_net_help_forward()}</p>
		</details>
	</section>
{/snippet}

<style>
	.answer {
		display: grid;
	}
	.cell {
		grid-area: 1 / 1;
	}
	.cell[aria-hidden='true'] {
		visibility: hidden;
	}
</style>
