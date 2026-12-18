<script lang="ts">
	// A companion Lodestar holds stopped because the sandbox here is below the level its install was
	// confirmed at (X-companion-sandbox-start): both levels, the warning for the level now, and the
	// install's own checkbox. "Start at this level" sends the level shown; the server records it
	// and restarts, or refuses when this computer has gone lower since (the row is read again).
	import { m } from '$lib/paraglide/messages.js';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Checkbox from '$lib/ui/fields/Checkbox.svelte';
	import { ApiError } from '$lib/api/client';
	import { failureWords, type Companion, type SandboxLevel as Level } from './logic';
	import type { CompanionsStore } from './store.svelte';

	let {
		store,
		c,
		now,
		onstarted
	}: { store: CompanionsStore; c: Companion; now: Level; onstarted: () => void } = $props();

	const WORDS: Record<Level, () => string> = {
		full: m.settings_companions_sandbox_full,
		partial: m.settings_companions_sandbox_partial,
		none: m.settings_companions_sandbox_none
	};
	let accepted = $state(false);
	/** A new level here (the row read again) starts with the box unticked. */
	let seen: Level | null = null;
	$effect(() => {
		if (seen !== null && now !== seen) accepted = false;
		seen = now;
	});
	let busy = $state(false);
	let error = $state('');

	async function start() {
		if (!accepted) return;
		busy = true;
		error = '';
		try {
			await store.restart(c.id, now);
			onstarted();
		} catch (e) {
			// Its own sentence lives here, with the only button that can be refused for it.
			error =
				e instanceof ApiError && e.code === 'sandbox_level_dropped'
					? m.settings_companions_code_sandbox_level_dropped()
					: failureWords(e);
			// The row was read again: a fresh level starts unticked.
			accepted = false;
		} finally {
			busy = false;
		}
	}
</script>

<Banner kind="warning" title={m.settings_companions_held_title()}>
	<div class="flex flex-col gap-3" data-testid="row-held" data-sandbox-level={now}>
		<dl class="grid grid-cols-1 gap-1 large:grid-cols-2">
			<dt class="text-muted-text">{m.settings_companions_held_confirmed()}</dt>
			<dd data-testid="held-confirmed">
				{c.sandbox_confirmed
					? WORDS[c.sandbox_confirmed]()
					: m.settings_companions_held_unreadable()}
			</dd>
			<dt class="text-muted-text">{m.settings_companions_held_now()}</dt>
			<dd data-testid="held-now">{WORDS[now]()}</dd>
		</dl>
		<p>
			{now === 'full'
				? m.settings_companions_held_full()
				: now === 'none'
					? m.settings_companions_sandbox_warning_none()
					: m.settings_companions_sandbox_warning_partial()}
		</p>
		<Checkbox
			label={now === 'full'
				? m.settings_companions_held_confirm()
				: m.settings_companions_sandbox_acknowledge()}
			bind:checked={accepted}
			data-testid="held-accept"
		/>
		<div>
			<Button dense variant="primary" loading={busy} disabled={!accepted} onclick={start}
				>{m.settings_companions_held_start()}</Button
			>
		</div>
		{#if error}<p class="text-small" role="alert">{error}</p>{/if}
	</div>
</Banner>
