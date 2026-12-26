<script lang="ts">
	// The web login of a companion Lodestar installed and keeps asking everyone for one
	// (Prowlarr): who signs in and where the password is, and, until you've shown that password,
	// what Lodestar changed and why. For qBittorrent, whose login always asks everyone, only the
	// first. Above it, why its last start failed.
	import { m } from '$lib/paraglide/messages.js';
	import Failure from './Failure.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import type { Companion } from './logic';

	let { c }: { c: Companion } = $props();
	const { name, login, failure } = $derived(c);

	const WAS = {
		none: m.settings_companions_login_was_none,
		external: m.settings_companions_login_was_external,
		local: m.settings_companions_login_was_local
	};
	const user = $derived(login ? login.user : c.sign_in_as);
	const who = $derived(
		!user
			? m.settings_companions_login_yours({ name })
			: m.settings_companions_login_user({ name, user })
	);
</script>

{#if failure}
	<Failure {name} {failure} />
{/if}
{#if login?.changed}
	<Banner kind="info" title={m.settings_companions_login_changed({ name })}>
		<p data-login-changed={login.changed}>
			{WAS[login.changed]?.({ name })}
			{who}
		</p>
		<p>{m.settings_companions_login_managed({ name })}</p>
	</Banner>
{:else if login || user}
	<p class="text-small text-muted-text" data-login={user ?? 'yours'}>
		{login?.ask === 'not_local' ? m.settings_companions_ask_open() : who}
	</p>
{/if}
