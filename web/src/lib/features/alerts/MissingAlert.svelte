<script lang="ts">
	// An alert that was deleted, or never was. Loaded only then.
	import { m } from '$lib/paraglide/messages.js';
	import StateScreen from '$lib/shell/StateScreen.svelte';
	import { alertsPath } from './api';
</script>

<svelte:head><title>{m.alerts_not_found_title()} · Lodestar</title></svelte:head>

<StateScreen
	title={m.alerts_not_found_title()}
	text={m.alerts_not_found_text()}
	scene="empty_state_explore"
>
	{#snippet actions()}
		<!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- alertsPath() resolves -->
		<a href={alertsPath()} class="btn btn-primary">{m.alerts_back()}</a>
	{/snippet}
</StateScreen>
