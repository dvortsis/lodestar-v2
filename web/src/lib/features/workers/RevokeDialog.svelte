<script lang="ts">
	// Revoke a worker for good (§19.7, §10.10.7): says what happens to the leases it holds, focus
	// starts on Cancel, and the result is the server's (how many leases went back, how soon the
	// connection closes). The server asks no password for this one.
	import { tick, untrack } from 'svelte';
	import { m } from '$lib/paraglide/messages.js';
	import Dialog from '$lib/ui/overlays/Dialog.svelte';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import type { components } from '$lib/api/schema';
	import type { Worker } from './logic';
	import type { WorkersStore } from './store.svelte';
	import { failureWords } from './words';

	type Revoked = components['schemas']['WorkerRevoked'];

	interface Props {
		open?: boolean;
		store: WorkersStore;
		worker: Worker;
		name: string;
		/** The locale's count formatter, from the drawer (so this chunk needs none of its own). */
		count: (n: number) => string;
	}
	let { open = $bindable(false), store, worker: w, name, count }: Props = $props();

	const uid = $props.id();
	const cancelId = `${uid}-cancel`;
	// What the dialog asked about stays as it was when opened, even as the list polls.
	const leases = untrack(() => w.leases);

	let busy = $state(false);
	let problem = $state('');
	let done = $state.raw<Revoked | null>(null);

	async function revoke() {
		if (busy) return;
		busy = true;
		problem = '';
		try {
			done = await store.revoke(w.id);
			await tick();
			document.getElementById(cancelId)?.focus();
		} catch (err) {
			problem = failureWords(err, name);
		} finally {
			busy = false;
		}
	}
</script>

<Dialog
	bind:open
	title={m.workers_revoke_title({ name })}
	closeLabel={m.workers_close()}
	initialFocus={() => document.getElementById(cancelId)}
>
	<div class="flex flex-col gap-3" role="status" data-testid="revoke-body">
		{#if done}
			<Banner kind="success" live={false}>
				{done.gone_within_secs === 1
					? m.workers_revoked_one({ name })
					: m.workers_revoked({ name, secs: count(done.gone_within_secs) })}
				{#if done.leases_returned === 1}
					{m.workers_revoked_leases_one()}
				{:else if done.leases_returned > 1}
					{m.workers_revoked_leases({ count: count(done.leases_returned) })}
				{/if}
			</Banner>
		{:else}
			<p>{m.workers_revoke_body({ name })}</p>
			{#if leases === 1}
				<p>{m.workers_revoke_leases_one()}</p>
			{:else if leases > 1}
				<p>{m.workers_revoke_leases({ count: count(leases) })}</p>
			{/if}
			<p data-testid="revoke-purge-first">{m.workers_revoke_purge_first({ name })}</p>
			{#if problem}<Banner kind="error" live={false}>{problem}</Banner>{/if}
		{/if}
	</div>
	{#snippet footer()}
		{#if done}
			<Button id={cancelId} onclick={() => (open = false)} data-testid="revoke-close"
				>{m.workers_close()}</Button
			>
		{:else}
			<Button id={cancelId} onclick={() => (open = false)}>{m.workers_cancel()}</Button>
			<Button variant="danger" loading={busy} onclick={revoke} data-testid="revoke-confirm"
				>{m.workers_revoke_confirm({ name })}</Button
			>
		{/if}
	{/snippet}
</Dialog>
