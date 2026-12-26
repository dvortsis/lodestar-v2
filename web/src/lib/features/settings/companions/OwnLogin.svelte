<script lang="ts">
	// For a login you made in a companion Lodestar looks after and lost the password of:
	// Lodestar's own takes its place, once you confirm.
	import { m } from '$lib/paraglide/messages.js';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import { ask as question } from '../form/dialogs';
	import { failureWords, type Companion } from './logic';
	import type { CompanionsStore } from './store.svelte';

	interface Props {
		store: CompanionsStore;
		c: Companion;
		/** Done: the sentence the row shows once this panel closes. */
		ondone: (note: string) => void;
	}
	let { store, c, ondone }: Props = $props();
	const name = $derived(c.name);
	let busy = $state(false);
	let error = $state('');

	async function useLodestars() {
		const a = await question(
			{
				title: m.settings_companions_own_title({ name }),
				body: [m.settings_companions_own_body({ name })],
				actions: [
					{ id: 'cancel', label: m.settings_companions_cancel() },
					{ id: 'go', label: m.settings_companions_own_action(), variant: 'danger' }
				],
				initial: 'cancel'
			},
			store.signal
		);
		if (a !== 'go') return;
		busy = true;
		error = '';
		try {
			await store.useLodestarLogin(c.id);
			ondone(m.settings_companions_own_done({ name }));
		} catch (x) {
			error =
				(x as { code?: string }).code === 'login_not_set'
					? m.settings_companions_own_failed({ name })
					: failureWords(x);
		} finally {
			busy = false;
		}
	}
</script>

<div class="flex flex-col items-start gap-3" data-own-login>
	<p class="text-small">{m.settings_companions_own_always({ name })}</p>
	<Button loading={busy} onclick={useLodestars}>{m.settings_companions_own_action()}</Button>
	{#if error}<Banner kind="error">{error}</Banner>{/if}
</div>
