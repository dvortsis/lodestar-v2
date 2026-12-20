<script lang="ts">
	// The webhook's signing secret (X-notify-dispatch-b): the server makes it, and this shows it
	// once, right after Generate, to copy into the receiver. Afterwards only "Set" shows: it's
	// never sent to the page again. Regenerate asks first, since the old one stops verifying at once.
	import { ApiError, api } from '$lib/api/client';
	import { m } from '$lib/paraglide/messages.js';
	import Button from '$lib/ui/controls/Button.svelte';
	import Input from '$lib/ui/fields/Input.svelte';
	import { copyText } from '$lib/util/clipboard';
	import IconSet from '~icons/ph/check-circle-bold';
	import IconUnset from '~icons/ph/circle-dashed-bold';
	import type { WidgetProps } from '../form/widgets';

	let { form, key, controlProps, dense = false }: WidgetProps = $props();
	const f = $derived(form.field(key));

	let busy = $state(false);
	let confirming = $state(false);
	let made = $state<string | null>(null);
	let note = $state('');
	const set = $derived(f.secretSet || made !== null);
	const url = $derived(form.field('notifications.webhook_url'));
	// The secret belongs to one receiver: saving a new address clears it (said before the save),
	// so one is made only for an address that's saved and unchanged.
	const clears = $derived(set && url.dirty);
	const ready = $derived(url.source !== 'default' && !url.dirty);
	// Cleared on the server (a new address saved): the one shown here is dead.
	let seenSet = false;
	$effect(() => {
		if (f.secretSet) seenSet = true;
		else if (seenSet) {
			seenSet = false;
			made = null;
			confirming = false;
		}
	});

	async function generate() {
		// Replacing asks first, here: the old secret stops verifying at once.
		if (set && !confirming) {
			confirming = true;
			return;
		}
		confirming = false;
		busy = true;
		note = '';
		try {
			const r = await api.post('/settings/notifications/webhook-secret', {
				body: { replace: set }
			});
			made = r.secret;
			// The form's saved state (the routes' notices read it) follows at once, without waiting
			// for the settings event. Silent: this change is the user's own, not one made elsewhere.
			// A failed re-read is caught by the form and leaves this widget's own "Set" as it is.
			void form.refetch('notifications', true);
		} catch (e) {
			note = e instanceof ApiError && e.message ? e.message : m.settings_screen_secret_failed();
		}
		busy = false;
	}

	async function copy() {
		if (made === null) return;
		note =
			(await copyText(made)) === 'copied'
				? m.settings_screen_secret_copied()
				: m.settings_screen_secret_copy_manual();
	}
</script>

<div class="flex flex-col gap-2">
	<div class="flex flex-wrap items-center gap-2">
		<span class="inline-flex items-center gap-1 text-body" data-testid="secret-status">
			{#if set}
				<IconSet class="size-(--icon-size-row) shrink-0 text-success" aria-hidden="true" />
			{:else}
				<IconUnset class="size-(--icon-size-row) shrink-0 text-muted-text" aria-hidden="true" />
			{/if}
			{set ? m.settings_form_secret_set() : m.settings_form_secret_not_set()}
		</span>
		<!-- Read-only to the form (only the server makes it): locked only by the environment. -->
		{#if f.env === null}
			{#if confirming}
				<Button {dense} variant="danger" loading={busy} disabled={!ready} onclick={generate}>
					{m.settings_screen_secret_replace()}
				</Button>
				<Button {dense} onclick={() => (confirming = false)}>{m.settings_form_cancel()}</Button>
			{:else}
				<Button
					{dense}
					loading={busy}
					disabled={!ready}
					onclick={generate}
					data-testid="webhook-secret-generate"
				>
					{set ? m.settings_screen_secret_regenerate() : m.settings_screen_secret_generate()}
				</Button>
			{/if}
		{/if}
	</div>
	{#if !ready && !clears}
		<p class="text-small text-muted-text">{m.settings_screen_secret_needs_address()}</p>
	{/if}
	{#if clears}
		<p class="text-small text-warning" data-testid="webhook-secret-clears">
			{m.settings_screen_secret_clears()}
		</p>
	{/if}
	{#if confirming}
		<p class="text-small text-warning">{m.settings_screen_secret_replace_body()}</p>
	{/if}
	{#if made !== null}
		<p class="text-small">{m.settings_screen_secret_once()}</p>
		<div class="flex flex-wrap items-center gap-2">
			<Input
				{...controlProps}
				aria-labelledby={undefined}
				aria-label={m.settings_screen_secret_new()}
				{dense}
				class="font-mono"
				readonly
				spellcheck={false}
				value={made}
				data-testid="webhook-secret-value"
				onfocus={(e) => e.currentTarget.select()}
			/>
			<Button {dense} onclick={copy}>{m.settings_screen_secret_copy()}</Button>
		</div>
	{/if}
	<p role="status" class="text-small">{note}</p>
</div>
