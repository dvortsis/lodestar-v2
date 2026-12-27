<script lang="ts">
	// X-source-says-listener: a source on this computer whose program runs under an account Lodestar
	// doesn't trust. Its row says why nothing is sent, and leads to the approval a connection test
	// offers (the same step, password and rules). The server names who listens, at the source's saved
	// address. While the source gets through, only the approval in force shows, to take it back.
	import { resolve } from '$app/paths';
	import { api } from '$lib/api/client';
	import { m } from '$lib/paraglide/messages.js';
	import Button from '$lib/ui/controls/Button.svelte';
	import ListenerSteps from '../settings/screens2/ListenerSteps.svelte';
	import { approvals, portOf } from '../settings/screens2/listeners.svelte';
	import type { Source } from './sources';

	let { source: s }: { source: Source } = $props();

	const code = $derived(s.health.running ? s.health.last_failure : null);
	const untrusted = $derived(code === 'listener_untrusted');
	// A source with no address of its own is the download client's: its approval is Integrations'.
	const url = $derived(s.endpoints.length === 1 ? s.endpoints[0] : undefined);
	let steps = $state<ReturnType<typeof ListenerSteps>>();
	let busy = $state(false);
	let said = $state('');
	// The approval made here: the refusal still shown is the one from before it.
	let approved = $state(false);
	const inForce = $derived(url !== undefined && approvals.at(portOf(url)) !== undefined);

	async function name() {
		busy = true;
		said = '';
		approved = false;
		// The step from before goes, so one named again starts clear.
		steps?.take(null, () => {});
		try {
			const { listener } = await api.post('/sources/{id}/listener', { path: { id: s.id } });
			steps?.take({ ok: false, version: null, api_version: null, error: null, listener }, () => {
				approved = true;
				said = '';
			});
			if (listener)
				said = m.sources_listener_found({
					port: String(listener.port)
				});
			else {
				// Nobody left to approve there: the approval in force covers who listens now.
				await approvals.refresh();
				if (inForce) approved = true;
				else said = m.sources_listener_none();
			}
		} catch (e) {
			said = e instanceof Error && e.message ? e.message : m.sources_error_network();
		} finally {
			busy = false;
		}
	}
</script>

<div class="flex w-full flex-col items-start gap-2 text-small" data-testid="source-{s.id}-listener">
	{#if code === 'listener_unverified'}
		<p>{m.settings_screen_listener_unverified()}</p>
	{:else if untrusted && url === undefined}
		<p>{m.sources_listener_client()}</p>
		<a class="link ls-focus" href={resolve('/settings/[section]', { section: 'integrations' })}
			>{m.sources_listener_client_link()}</a
		>
	{:else if untrusted && !(approved && inForce)}
		<p>{m.sources_listener_untrusted()}</p>
		<!-- Its saved address isn't the one refused until a restart. -->
		{#if !s.restart_required}
			<Button dense onclick={name} loading={busy} data-testid="source-{s.id}-listener-see"
				>{m.sources_listener_see()}<span class="sr-only"> {s.name}</span></Button
			>
		{/if}
	{/if}
	{#if url !== undefined}
		<!-- Always in the page, so what it says is announced. -->
		<p class="wrap-anywhere" role="status">
			{untrusted && approved && inForce ? m.sources_listener_retry() : said}
		</p>
		<ListenerSteps
			bind:this={steps}
			{url}
			label={m.sources_listener_approve()}
			expired={m.sources_listener_expired()}
		/>
	{/if}
</div>
