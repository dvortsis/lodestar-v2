<script lang="ts">
	// The full page of a torrent that isn't in the index. The drawer says it in place (ErrorState).
	import { m } from '$lib/paraglide/messages.js';
	import { ownTitle } from '$lib/shell/own-title';
	import StateScreen from '$lib/shell/StateScreen.svelte';

	/** Search as it was, when the reader came from there. */
	let { back }: { back: string } = $props();

	$effect(() => ownTitle(`${m.detail_not_found_title()} · Lodestar`, 'Lodestar'));
</script>

<StateScreen
	title={m.detail_not_found_title()}
	text={m.detail_not_found_body()}
	scene="empty_state_explore"
	alert
>
	{#snippet actions()}
		<!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the page resolves it -->
		<a href={back} class="btn btn-primary">{m.detail_back_search()}</a>
	{/snippet}
</StateScreen>
