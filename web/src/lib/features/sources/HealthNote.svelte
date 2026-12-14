<script lang="ts">
	// SRC-06: a running source's own polls, in its row: until when it's held back (all of it, or
	// only some of its feeds), and why its last check gave nothing.
	import { formatDateTime } from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import { failureText } from './health-note';
	import type { Source } from './sources';

	let { health, testid }: { health: Source['health']; testid: string } = $props();
	const pacing = $derived(health.pacing);
	const held = $derived(pacing.state !== 'ready' && pacing.until !== null);
	const failure = $derived(failureText(health.last_failure));
	const message = $derived(
		pacing.state === 'blocked'
			? pacing.all
				? m.sources_pacing_blocked
				: m.sources_pacing_blocked_some
			: pacing.all
				? m.sources_pacing_backing_off
				: m.sources_pacing_backing_off_some
	);
</script>

{#if held}
	<p class="text-small" data-testid="{testid}-pacing">
		{message({ time: formatDateTime(pacing.until, currentLocale()) })}
	</p>
{/if}
{#if failure}
	<p class="text-small text-muted-text" data-testid="{testid}-last-failure">
		{m.sources_last_failure({ reason: failure })}
	</p>
{/if}
