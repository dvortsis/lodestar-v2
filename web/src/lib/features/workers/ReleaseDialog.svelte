<script lang="ts">
	// Release a quarantined worker (§19.7): it gets work again, so the server asks for the admin
	// password. Focus starts on Cancel (§10.10.7). The password lives only until the request returns.
	import { m } from '$lib/paraglide/messages.js';
	import Dialog from '$lib/ui/overlays/Dialog.svelte';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Field from '$lib/ui/fields/Field.svelte';
	import Input from '$lib/ui/fields/Input.svelte';
	import type { Worker } from './logic';
	import type { WorkersStore } from './store.svelte';
	import { failureWords, passwordWords } from './words';

	interface Props {
		open?: boolean;
		store: WorkersStore;
		worker: Worker;
		name: string;
	}
	let { open = $bindable(false), store, worker: w, name }: Props = $props();

	const uid = $props.id();
	const cancelId = `${uid}-cancel`;
	const formId = `${uid}-form`;

	let password = $state('');
	let passwordError = $state('');
	let problem = $state('');
	let busy = $state(false);

	async function submit(e: Event) {
		e.preventDefault();
		if (busy) return;
		if (password === '') {
			passwordError = m.workers_password_needed();
			return;
		}
		passwordError = '';
		problem = '';
		busy = true;
		const typed = password;
		password = '';
		try {
			await store.release(w.id, typed);
			open = false;
		} catch (err) {
			const words = passwordWords(err);
			if (words) passwordError = words;
			else problem = failureWords(err, name);
		} finally {
			busy = false;
		}
	}

	$effect(() => {
		if (!open) password = '';
	});
	$effect(() => () => {
		password = '';
	});
</script>

<Dialog
	bind:open
	title={m.workers_release_title({ name })}
	closeLabel={m.workers_close()}
	initialFocus={() => document.getElementById(cancelId)}
>
	<form id={formId} class="flex flex-col gap-4" onsubmit={submit} autocomplete="off" novalidate>
		<p>{m.workers_release_body()}</p>
		<Field label={m.workers_password()} error={passwordError} required>
			{#snippet children(c)}
				<Input
					{...c}
					type="password"
					bind:value={password}
					autocomplete="current-password"
					data-testid="release-password"
				/>
			{/snippet}
		</Field>
		{#if problem}<Banner kind="error">{problem}</Banner>{/if}
	</form>
	{#snippet footer()}
		<Button id={cancelId} onclick={() => (open = false)}>{m.workers_cancel()}</Button>
		<Button
			variant="danger"
			type="submit"
			form={formId}
			loading={busy}
			data-testid="release-confirm">{m.workers_release_confirm({ name })}</Button
		>
	{/snippet}
</Dialog>
