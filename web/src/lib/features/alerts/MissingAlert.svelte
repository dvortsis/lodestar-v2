<!-- No rune of its own is left here; without this it compiles in legacy mode and loads its helper. -->
<svelte:options runes />

<script lang="ts">
	// An alert that was deleted, or never was. Loaded only then.
	import { m } from '$lib/paraglide/messages.js';
	import { pageTitle } from '$lib/shell/page-title.svelte';
	import StateScreen from '$lib/shell/StateScreen.svelte';
	import { alertsPath } from './api';

	pageTitle(() => m.alerts_not_found_title());
</script>

<StateScreen
	title={m.alerts_not_found_title()}
	text={m.alerts_not_found_text()}
	scene="empty_state_explore"
	alert
>
	{#snippet actions()}
		<!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- alertsPath() resolves -->
		<a href={alertsPath()} class="btn btn-primary">{m.alerts_back()}</a>
	{/snippet}
</StateScreen>
