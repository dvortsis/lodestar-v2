<script lang="ts">
	// The sign-in gate (owner decision §2.38): signed in, but this instance hasn't accepted the
	// current Legal Notice (set up before it existed, or its version was raised). Every other
	// request answers 409 notice_required until Continue records it; then on to `next`. The step
	// itself (summary, full text, box) is setup's. A session that ends meanwhile goes back to signing
	// in on this same page: the client's 401 redirect leaves the sign-in page's own requests alone.
	import { onDestroy, tick } from 'svelte';
	import Button from '$lib/ui/controls/Button.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import LegalStep from '../wizard/LegalStep.svelte';
	import { createAuthForm } from './form.svelte';
	import FormAlert from './FormAlert.svelte';
	import { noticeError } from './machine';
	import { acceptNotice, resetNoticeCache, type LegalNotice } from './notice';
	import { afterSignIn, toSetup } from './nav';
	import { setSession } from './session.svelte';

	interface Props {
		next: string;
		/** Move focus to the notice once it has loaded: after sign-in replaced the form. */
		focusOnLoad?: boolean;
		/** The session ended before the notice was confirmed: the page asks to sign in again. */
		onsignedout?: () => void;
	}

	let { next, focusOnLoad = false, onsignedout }: Props = $props();

	const form = createAuthForm();
	onDestroy(form.destroy);
	let notice = $state<LegalNotice | null>(null);
	let read = $state(false);
	let root = $state<HTMLFormElement>();
	/** Counts the notices asked about: a newer one starts the step again, with focus on it. */
	let asked = $state(0);

	async function onsubmit(event: SubmitEvent) {
		event.preventDefault();
		if (!notice || form.busy) return;
		if (!read) {
			form.invalid({ kind: 'invalid', field: 'notice', reason: 'notice_unchecked' });
			await tick();
			root?.querySelector<HTMLInputElement>('input[name="notice"]')?.focus();
			return;
		}
		const version = notice.version;
		if (await form.submit(() => acceptNotice(version))) {
			await afterSignIn(next);
			return;
		}
		const failure = form.state.name === 'error' ? form.state.failure.kind : undefined;
		if (failure === 'signed_out') {
			// The notice may change before they're back: ask for it again then.
			resetNoticeCache();
			setSession('signed_out');
			onsignedout?.();
		} else if (failure === 'not_set_up') {
			setSession('setup_required');
			await toSetup();
		} else if (failure === 'notice_required') {
			// A newer build is serving: show its notice instead, and ask again.
			resetNoticeCache();
			notice = null;
			read = false;
			asked++;
		}
	}
</script>

<form bind:this={root} method="post" novalidate {onsubmit} data-testid="notice-gate">
	{#key asked}
		<LegalStep
			bind:notice
			bind:read
			error={noticeError(form.state)}
			focusOnLoad={focusOnLoad || asked > 0}
			level={2}
			onchange={() => form.edit()}
		>
			<FormAlert {form} />
			<Button
				type="submit"
				variant="primary"
				loading={form.busy}
				aria-disabled={!notice || form.busy || undefined}
			>
				{m.auth_token_next()}
			</Button>
		</LegalStep>
	{/key}
</form>
