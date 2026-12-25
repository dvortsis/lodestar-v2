<script lang="ts">
	import type { Component } from 'svelte';
	import { m } from '$lib/paraglide/messages.js';
	import { pageTitle } from '$lib/shell/page-title.svelte';

	// The stage page loads as its own chunk, so this route's entry stays small (as /insights does).
	let { data } = $props();
	const stage = $derived(data.stage);
	let StagePage = $state.raw<Component<{ stage: typeof data.stage }>>();
	let failed = $state(false);
	$effect(() => {
		if (StagePage) return;
		failed = false;
		import('$lib/features/insights/stages/StagePage.svelte').then(
			(mod) => (StagePage = mod.default),
			() => (failed = true)
		);
	});

	pageTitle(() => m.insights_overview_title());
</script>

{#if StagePage}
	{#key stage}
		<StagePage {stage} />
	{/key}
{:else if failed}
	<div class="flex flex-col gap-4 p-6" role="alert" data-testid="insights-load-error">
		<p>{m.insights_overview_chunk_failed()}</p>
		<button type="button" class="btn btn-primary" onclick={() => location.reload()}
			>{m.insights_overview_retry()}</button
		>
	</div>
{/if}
