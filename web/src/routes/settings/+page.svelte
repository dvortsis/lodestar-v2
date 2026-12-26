<script lang="ts">
	import { PAGE_H1 } from '$lib/ui/layout/classes';
	import { onMount, type Component } from 'svelte';
	import { m } from '$lib/paraglide/messages.js';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Button from '$lib/ui/controls/Button.svelte';
	import { pageTitle } from '$lib/shell/page-title.svelte';

	// The Overview's code loads here, on demand, so no other Settings page carries it.
	let Overview = $state<Component>();
	let failed = $state(false);
	onMount(() => {
		void import('$lib/features/settings/overview/OverviewScreen.svelte').then(
			(mod) => (Overview = mod.default),
			() => (failed = true)
		);
	});

	pageTitle(() => m.settings_shell_title());
</script>

<h1 class={PAGE_H1} tabindex="-1">{m.settings_shell_overview()}</h1>
<p class="mb-4 text-muted-text">{m.settings_shell_overview_purpose()}</p>
{#if Overview}
	<Overview />
{:else if failed}
	<Banner kind="error">
		{m.settings_overview_failed()}
		{#snippet action()}
			<!-- A chunk that failed to load can't be retried; a reload fetches it afresh. -->
			<Button onclick={() => location.reload()}>{m.settings_overview_retry_reload()}</Button>
		{/snippet}
	</Banner>
{:else}
	<p role="status" class="text-muted-text">{m.settings_overview_loading()}</p>
{/if}
