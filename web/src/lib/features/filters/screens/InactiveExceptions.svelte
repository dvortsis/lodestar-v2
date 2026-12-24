<script lang="ts">
	// With `rule`: the mark of that rule's exception that doesn't apply, with a pack rule's reason.
	// With `o`: why child-safety rules' exceptions don't, and that some entries wait for a torrent's
	// whole file list. Loaded only when the server reports one of them.
	import { m } from '$lib/paraglide/messages.js';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Badge from '$lib/ui/labels/Badge.svelte';
	import type { Overview } from './model.svelte';

	let { rule, o }: { rule?: string; o?: Overview } = $props();
	const core = (r: string) => r.startsWith('CS-');
</script>

{#if rule}
	<Badge variant="warning">{m.filters_exception_inactive()}</Badge>
	{#if !core(rule)}
		<span class="text-muted-text">{m.filters_exception_inactive_common()}</span>
	{/if}
{/if}
{#if o?.entries_wait_for_files}
	<p class="text-muted-text" data-testid="entries-wait">{m.filters_entries_wait()}</p>
{/if}
{#if o?.exceptions.some((x) => x.never_applies && core(x.rule))}
	<div data-testid="exceptions-inactive">
		<Banner kind="warning" title={m.filters_exceptions_inactive_title()}>
			{m.filters_exceptions_inactive_help()}
		</Banner>
	</div>
{/if}
