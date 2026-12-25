<script lang="ts">
	// Whom the web login of a companion Lodestar looks after is asked of (X-sec-S6-05-b). Asking
	// fewer people says what that lets in and takes the admin password, in the shared dialog; going
	// back takes none. For a login you made there and lost the password of, Lodestar's own takes
	// its place.
	import { onDestroy, untrack } from 'svelte';
	import { ApiError } from '$lib/api/client';
	import { m } from '$lib/paraglide/messages.js';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Radio from '$lib/ui/fields/Radio.svelte';
	import { ask as question } from '../form/dialogs';
	import { passwordRefusal } from './egress';
	import { failureWords, wordsFor, type Companion } from './logic';
	import type { CompanionsStore } from './store.svelte';

	interface Props {
		store: CompanionsStore;
		c: Companion;
		/** Done: the sentence the row shows once this panel closes. */
		ondone: (note: string) => void;
	}
	let { store, c, ondone }: Props = $props();
	const name = $derived(c.name);
	const saved = $derived(c.login?.ask ?? 'always');
	let choice = $state<string>(untrack(() => saved));
	// The server's choice changed while this is open: an untouched form follows it.
	let filled = untrack(() => saved);
	$effect(() => {
		const next = saved;
		untrack(() => {
			if (choice === filled) choice = next;
			filled = next;
		});
	});
	let busy = $state(false);
	let error = $state('');

	type Flows = typeof import('../security/confirm');
	let flows: Flows | undefined;
	onDestroy(() => flows?.dismissPasswordDialogs());

	const warnings = $derived([
		m.settings_companions_ask_local_who({ name }),
		m.settings_companions_ask_local_proxy({ name })
	]);

	async function save(e: Event) {
		e.preventDefault();
		if (busy) return;
		busy = true;
		error = '';
		try {
			let applied: boolean;
			if (choice === 'not_local') {
				flows ??= await import('../security/confirm');
				const r = await flows.confirmWithPassword<{ applied: boolean } | { refused: unknown }>({
					title: m.settings_companions_ask_confirm({ name }),
					body: [...warnings, m.settings_companions_ask_local_passes({ name })],
					action: m.settings_companions_ask_save(),
					send: async (password) => {
						try {
							return { applied: await store.setLoginAsk(c.id, 'not_local', password) };
						} catch (x) {
							// Password refusals stay in the dialog, in this screen's words; the rest close it.
							if (passwordRefusal(x)) {
								const a = x as ApiError;
								throw new ApiError(a.status, a.code, wordsFor(a.code), {
									retryAfter: a.retryAfter
								});
							}
							return { refused: x };
						}
					}
				});
				if (r === null) return;
				if ('refused' in r) throw r.refused;
				applied = r.applied;
			} else {
				applied = await store.setLoginAsk(c.id, 'always');
			}
			ondone(
				applied
					? m.settings_companions_ask_saved({ name })
					: m.settings_companions_ask_saved_later({ name })
			);
		} catch (x) {
			const code = (x as { code?: string }).code;
			error =
				code === 'login_restart_failed'
					? m.settings_companions_ask_failed({ name })
					: code === 'login_not_saved'
						? m.settings_companions_ask_unsaved({ name })
						: failureWords(x);
		} finally {
			busy = false;
		}
	}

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

<form class="flex flex-col gap-3" data-login-ask={saved} onsubmit={save}>
	<fieldset class="flex flex-col gap-3">
		<legend class="pb-2 text-small font-semibold">{m.settings_companions_ask_title()}</legend>
		<div>
			<Radio
				name="{c.id}-ask"
				value="always"
				bind:group={choice}
				label={m.settings_companions_ask_always()}
				aria-describedby="{c.id}-ask-always"
			/>
			<p class="ps-8 text-small text-muted-text" id="{c.id}-ask-always">
				{m.settings_companions_ask_always_who()}
			</p>
		</div>
		<div>
			<Radio
				name="{c.id}-ask"
				value="not_local"
				bind:group={choice}
				label={m.settings_companions_ask_local()}
				aria-describedby="{c.id}-ask-local"
			/>
			<p class="ps-8 text-small text-muted-text" id="{c.id}-ask-local">{warnings[0]}</p>
		</div>
	</fieldset>
	{#if choice === 'not_local'}
		<Banner kind="warning">
			<p>{warnings[1]}</p>
			<p>{m.settings_companions_ask_local_alone({ name })}</p>
		</Banner>
	{/if}
	<div class="flex flex-wrap gap-2">
		<Button type="submit" variant="primary" loading={busy}
			>{m.settings_companions_ask_save()}</Button
		>
		{#if c.login && !c.login.user}
			<Button disabled={busy} onclick={useLodestars}>{m.settings_companions_own_action()}</Button>
		{/if}
	</div>
	{#if error}<Banner kind="error">{error}</Banner>{/if}
</form>
