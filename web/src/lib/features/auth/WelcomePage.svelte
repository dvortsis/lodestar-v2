<script lang="ts">
	import { onMount, tick } from 'svelte';
	import { m } from '$lib/paraglide/messages.js';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import WizardPage from '../wizard/WizardPage.svelte';
	import { api } from '$lib/api/client';
	import { checkAuth } from './gate';
	import { currentSession } from './session.svelte';
	import { toLoginFrom, toSetup } from './nav';

	// PROTOTYPE
	let Ask = $state.raw<typeof import('../wizard/VpnQuestion.svelte').default>();
	let start = $state.raw<{
		waiting: boolean;
		container: boolean;
		interfaces: { name: string; address: string | null; vpn: boolean }[];
	}>();
	let ready = $state(false);
	let failed = $state(false);
	let container = $state<HTMLElement>();
	let live = false;
	const signedIn = $derived(ready && currentSession() === 'signed_in');

	function isIdle() {
		const active = document.activeElement;
		return !active || active === document.body || active.id === 'main';
	}

	async function check() {
		failed = false;
		ready = false;
		const status = await checkAuth();
		if (!live) return;
		if (!status) {
			failed = true;
			await tick();
			if (live && isIdle()) container?.querySelector<HTMLElement>('button')?.focus();
			return;
		}
		if (status.setup_required) return toSetup();
		// Signed out, or the Legal Notice is pending: the sign-in page handles both and returns here.
		if (!status.logged_in || status.notice_required) return toLoginFrom('/welcome');
		// The step list is a row of text that reflows when Atkinson replaces the fallback face, which
		// is a layout shift. The wizard shows once the font is in (or after 2 s: it must not wait on a
		// font that never comes).
		await Promise.race([
			document.fonts?.load("600 14px 'Atkinson Hyperlegible Next'"),
			new Promise((done) => setTimeout(done, 2000))
		]).catch(() => {});
		start = (await api.get('/crawler/start' as never).catch(() => undefined)) as never;
		if (start?.waiting) Ask = (await import('../wizard/VpnQuestion.svelte')).default;
		if (!live) return;
		ready = true;
		await tick();
		if (!live) return;
		// Async auth must not steal focus from a control the visitor already chose.
		if (isIdle()) {
			const heading = container?.querySelector('h1');
			heading?.setAttribute('tabindex', '-1');
			heading?.focus();
		}
	}

	onMount(() => {
		live = true;
		void check();
		return () => {
			live = false;
		};
	});
</script>

<div bind:this={container} class="welcome">
	{#if signedIn && Ask && start}
		<Ask {start} answer={async () => {}} again={async () => {}} later={() => (Ask = undefined)} />
	{:else if signedIn}
		<WizardPage />
	{:else}
		<div class="mx-auto flex max-w-xl flex-col gap-4 px-4 py-8">
			<h1 class="w-fit max-w-full text-display font-semibold text-base-content">
				{m.auth_checking()}
			</h1>
			{#if failed}
				<Banner kind="error">{m.auth_error_network()}</Banner>
				<Button onclick={() => void check()}>{m.auth_welcome_retry()}</Button>
			{/if}
		</div>
	{/if}
</div>

<style>
	/* The heading takes focus on load; the ring hugs its text, like `.ins-heading`. */
	.welcome :global(h1:focus-visible) {
		outline: var(--focus-ring-width) solid var(--color-primary);
		outline-offset: var(--focus-ring-offset);
	}
</style>
