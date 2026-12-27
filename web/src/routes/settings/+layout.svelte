<script lang="ts">
	import type { Snippet } from 'svelte';
	import { page } from '$app/state';
	import SettingsShell from '$lib/features/settings/shell/SettingsShell.svelte';
	let { children }: { children: Snippet } = $props();
</script>

<!-- Appearance is in the new design (UI-look): a page of its own, without today's list beside it. -->
{#if page.params.section === 'appearance'}
	{@render children()}
{:else}
	<SettingsShell>{@render children()}</SettingsShell>
{/if}
