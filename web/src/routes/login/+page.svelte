<script lang="ts">
	import { page } from '$app/state';
	import AuthGate from '$lib/features/auth/AuthGate.svelte';
	import AuthPage from '$lib/features/auth/AuthPage.svelte';
	import LoginForm from '$lib/features/auth/LoginForm.svelte';
	import NoticeGate from '$lib/features/auth/NoticeGate.svelte';
	import { safeNext } from '$lib/features/auth/next';
	import { m } from '$lib/paraglide/messages.js';

	const next = $derived(safeNext(page.url.searchParams.get('next'), page.url.origin));
	// Signed in, but the Legal Notice must be accepted first (owner decision §2.38).
	let notice = $state(false);
	// One step replaced the other: signing in found the notice pending, or the session ended on it.
	// Focus follows to the new one (not on first paint).
	let handover = $state(false);
	function hand(over: 'notice' | 'login') {
		handover = true;
		notice = over === 'notice';
	}
	const title = $derived(notice ? m.auth_notice_title() : m.auth_login_title());
</script>

<svelte:head><title>{title} · Lodestar</title></svelte:head>

<AuthPage {title} lead={notice ? m.auth_notice_lead() : m.auth_login_lead()}>
	<AuthGate page="login" {next} onstatus={(s) => (notice = s?.notice_required === true)}>
		{#if notice}
			<NoticeGate {next} focusOnLoad={handover} onsignedout={() => hand('login')} />
		{:else}
			<LoginForm {next} focusOnLoad={handover} onnotice={() => hand('notice')} />
		{/if}
	</AuthGate>
</AuthPage>
