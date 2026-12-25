<script lang="ts">
	// A companion you run and added: where, and what Lodestar's checks see there, in our own words
	// (the server sends one of three states, never what the other side said). Remove address ends
	// the checks and deletes the address and what's saved for it.
	import { m } from '$lib/paraglide/messages.js';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import { api } from '$lib/api/client';
	import { ask } from '../form/dialogs';
	import { failureWords, type Companion } from './logic';
	import type { CompanionsStore } from './store.svelte';

	let {
		store,
		c,
		ondone
	}: { store: CompanionsStore; c: Companion; ondone: (note: string) => void } = $props();
	const name = $derived(c.name);
	const added = $derived(c.added!);

	const SEEN = {
		answers: m.settings_companions_added_answers,
		answers_otherwise: m.settings_companions_added_otherwise,
		no_answer: m.settings_companions_added_no_answer
	};
	const seen = $derived(
		((added.seen && SEEN[added.seen]) || m.settings_companions_added_unchecked)({ name })
	);
	// The checks go on while the screen is open: the row is read again as often, and sooner until
	// the first one has run.
	$effect(() => {
		const t = setInterval(() => void store.refresh(c.id), added.seen ? 30_000 : 3_000);
		return () => clearInterval(t);
	});
	let busy = $state(false);
	let error = $state('');

	async function remove() {
		error = '';
		const a = await ask(
			{
				title: m.settings_companions_added_remove_title({ name }),
				body: [
					m.settings_companions_added_remove_body({ name }),
					m.settings_companions_added_remove_password({ name })
				],
				actions: [
					{ id: 'cancel', label: m.settings_companions_cancel() },
					{ id: 'go', label: m.settings_companions_added_remove(), variant: 'danger' }
				],
				initial: 'cancel'
			},
			store.signal
		);
		if (a !== 'go') return;
		busy = true;
		try {
			await api.post('/companions/{id}/guided/forget', {
				path: { id: c.id },
				body: { confirm: c.id }
			});
			await store.refresh(c.id);
			ondone(m.settings_companions_added_removed());
		} catch (x) {
			error = failureWords(x);
		} finally {
			busy = false;
		}
	}
</script>

<div class="flex flex-col items-start gap-2" data-added={added.seen ?? 'unchecked'}>
	<p class="text-small">
		{m.settings_companions_added_at()}
		<span class="break-all font-mono text-caption" data-added-address>{added.address}</span>
	</p>
	<p class="text-small text-muted-text" role="status">{seen}</p>
	<Button dense loading={busy} onclick={remove}>{m.settings_companions_added_remove()}</Button>
	{#if error}<Banner kind="error">{error}</Banner>{/if}
</div>
