<script lang="ts">
	// The mark of an exception that doesn't apply (`rule`: its row's), with a pack rule's reason; or,
	// without `rule`, the banner that says why child-safety rules' don't. Loaded only when the server
	// reports such an exception.
	import { m } from '$lib/paraglide/messages.js';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Badge from '$lib/ui/labels/Badge.svelte';

	let { rule }: { rule?: string } = $props();
</script>

{#if rule}
	<Badge variant="warning">{m.filters_exception_inactive()}</Badge>
	{#if !rule.startsWith('CS-')}
		<span class="text-muted-text">{m.filters_exception_inactive_common()}</span>
	{/if}
{:else}
	<div data-testid="exceptions-inactive">
		<Banner kind="warning" title={m.filters_exceptions_inactive_title()}>
			{m.filters_exceptions_inactive_help()}
		</Banner>
	</div>
{/if}
