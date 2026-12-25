<script lang="ts">
	// An alert that was deleted, or never was. Loaded only then.
	import { m } from '$lib/paraglide/messages.js';
	import { ownTitle } from '$lib/shell/own-title';
	import StateScreen from '$lib/shell/StateScreen.svelte';
	import { alertsPath } from './api';

	$effect(() => ownTitle(`${m.alerts_not_found_title()} · Lodestar`));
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
