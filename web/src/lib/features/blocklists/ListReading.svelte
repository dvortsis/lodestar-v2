<script lang="ts">
	// How a list's versions read: why one was held back, and the lines skipped and entries left out
	// of the held version and of the one in use. Loaded only when a list has any of it to show.
	import { m } from '$lib/paraglide/messages.js';
	import { formatCount } from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import type { ConnectedList } from './lists';

	let { c }: { c: ConnectedList } = $props();
	const s = $derived(c.subscription);
	const n = (v: number) => ({ count: formatCount(v, currentLocale()) });
</script>

{#if c.held}
	<p class="text-small" data-testid="list-{s.id}-held-text">{m.blocklists_held_text()}</p>
{/if}
{#if c.held && s.status === 'held' && s.error}
	<p class="text-small" data-testid="list-{s.id}-held-why">
		{m.blocklists_held_why({ reason: s.error })}
	</p>
{/if}
{#if c.held && c.held_cut_entries}
	<p class="text-small" data-testid="list-{s.id}-held-cut">
		{m.blocklists_held_cut(n(c.held_cut_entries))}
	</p>
{/if}
{#if c.held && c.held_skipped_lines}
	<p class="text-small" data-testid="list-{s.id}-held-skipped">
		{m.blocklists_held_skipped(n(c.held_skipped_lines))}
	</p>
{/if}
{#if s.cut_entries}
	<Banner kind="warning" live={false}>
		<span data-testid="list-{s.id}-cut">{m.blocklists_list_cut(n(s.cut_entries))}</span>
	</Banner>
{/if}
{#if s.skipped_lines}
	<p class="text-small text-muted-text" data-testid="list-{s.id}-skipped">
		{m.blocklists_list_skipped(n(s.skipped_lines))}
	</p>
{/if}
