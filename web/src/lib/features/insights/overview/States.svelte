<script lang="ts">
	// The paused and starting-up scenes (§10.9.6). Loaded only when one applies, with their art.
	import EmptyState from '$lib/ui/feedback/EmptyState.svelte';
	import { formatCount } from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import StateScene from '$lib/shell/StateScene.svelte';
	import type { CrawlerEvent } from './state.svelte';

	interface Props {
		kind: 'paused' | 'starting';
		live: CrawlerEvent | undefined;
		/** Paused by the VPN guard (X-vpn-bind-ui), not by the person: no "Resume" advice. */
		vpnDown?: boolean;
	}
	let { kind, live, vpnDown = false }: Props = $props();
	const locale = $derived(currentLocale());
</script>

{#if kind === 'paused'}
	<!-- The context bar keeps the one Resume button (§10.14: one next step), so none here. -->
	<div class="ins-plain">
		<EmptyState
			title={vpnDown ? m.insights_overview_vpn_title() : m.insights_overview_paused_title()}
			text={vpnDown ? m.insights_overview_vpn_body() : m.insights_overview_paused_body()}
			data-testid="insights-paused"
		>
			{#snippet illustration()}<StateScene id="offline_idle" />{/snippet}
		</EmptyState>
	</div>
{:else}
	<div class="ins-plain">
		<EmptyState
			title={m.insights_overview_starting_title()}
			text={m.insights_overview_starting_body()}
			data-testid="insights-starting"
		>
			{#snippet illustration()}<StateScene id="searching_crawling" />{/snippet}
			{#snippet action()}
				<div role="group" aria-label={m.insights_overview_starting_pipeline()}>
					<dl class="ins-counters">
						<div>
							<dt>{m.insights_overview_starting_nodes()}</dt>
							<dd data-testid="insights-starting-nodes">
								{formatCount(live?.dht_nodes, locale)}
							</dd>
						</div>
						<div>
							<dt>{m.harvested()}</dt>
							<dd data-testid="insights-starting-harvested">
								{formatCount(live?.harvested, locale)}
							</dd>
						</div>
						<div>
							<dt>{m.insights_overview_funnel_fetched()}</dt>
							<dd data-testid="insights-starting-fetched">
								{formatCount(live?.fetched, locale)}
							</dd>
						</div>
						<div>
							<dt>{m.insights_overview_funnel_stored()}</dt>
							<dd data-testid="insights-starting-stored">
								{formatCount(live?.stored, locale)}
							</dd>
						</div>
					</dl>
				</div>
			{/snippet}
		</EmptyState>
	</div>
{/if}
