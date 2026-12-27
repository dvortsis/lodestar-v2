<script lang="ts">
	// The bottom bar: three facts from the crawler's own stream (docs/metrics.md) and one switch.
	import { ApiError, api } from '$lib/api/client';
	import { formatCompact, formatCount } from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import { toast } from '$lib/ui/feedback/toasts.svelte';
	import type { shellStatus } from './status.svelte';

	let { status }: { status: typeof shellStatus } = $props();
	const locale = $derived(currentLocale());
	const c = $derived(status.crawler);
	const facts = $derived(
		c
			? ([
					['searchable', m.look_foot_searchable(), c.searchable ?? null],
					['nodes', m.look_foot_nodes(), c.dht_nodes],
					['waiting', m.look_foot_waiting(), c.fetch_pending]
				] as const)
			: []
	);
	/** What was asked for, until the stream says it: the switch moves at once. */
	let asked = $state<boolean>();
	const paused = $derived(asked ?? c?.paused ?? false);
	$effect(() => {
		if (asked === c?.paused) asked = undefined;
	});
	async function toggle() {
		asked = !paused;
		try {
			await api.post(asked ? '/crawler/pause' : '/crawler/resume');
		} catch (e) {
			asked = undefined;
			if (!(e instanceof ApiError && e.status === 401))
				toast.push({ kind: 'error', text: m.look_pause_failed() });
		}
	}
	let open = $state(matchMedia('(min-width: 768px)').matches);
</script>

<footer class="status-footer">
	<details class="footer-summary" bind:open>
		<summary>{m.look_foot_summary()}</summary>
		{#each facts as [id, label, value] (id)}
			<span class="footer-item" title={value === null ? undefined : formatCount(value, locale)}
				><span class="muted">{label}</span>
				<b>{value === null ? '–' : formatCompact(value, locale)}</b></span
			>
		{/each}
	</details>
	{#if c && !c.waiting}
		<div class="footer-switches">
			<button
				type="button"
				class="switch-button"
				aria-pressed={paused}
				disabled={asked !== undefined}
				onclick={() => void toggle()}
				><span class="switch-track" aria-hidden="true"></span>{m.look_pause()}</button
			>
		</div>
	{/if}
</footer>
