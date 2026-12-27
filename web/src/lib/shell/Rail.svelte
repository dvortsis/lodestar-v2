<script lang="ts">
	// The sections, in three groups with a line between them. On a phone it's a drawer.
	import { afterNavigate } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import Icon from '$lib/kit/Icon.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import { DESTINATIONS, sectionOf, withDensity, type Route } from './nav';
	import { shell } from './shell-state.svelte';

	const here = $derived(sectionOf(page.url.pathname));
	afterNavigate(() => (shell.railOpen = false));
	function onkeydown(e: KeyboardEvent) {
		if (e.key !== 'Escape' || !shell.railOpen) return;
		shell.railOpen = false;
		document.getElementById('menu-button')?.focus();
	}
</script>

<svelte:window {onkeydown} />

{#if shell.railOpen}
	<!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
	<div class="rail-backdrop" onclick={() => (shell.railOpen = false)}></div>
{/if}
<nav class="nav-rail" aria-label={m.shell_nav_label()}>
	{#each [1, 2, 3] as group (group)}
		<div class="rail-group">
			{#each DESTINATIONS.filter((d) => d.group === group) as d (d.id)}
				<a
					href={resolve(withDensity(d.href, page.url.searchParams) as Route)}
					aria-current={d === here ? 'page' : undefined}
					title={shell.railCollapsed ? d.label() : undefined}
					data-testid="nav-{d.id}"
					><Icon name={d.icon} /><span class="rail-label">{d.label()}</span></a
				>
			{/each}
		</div>
	{/each}
	<button
		type="button"
		class="rail-collapse"
		aria-expanded={shell.railOpen || !shell.railCollapsed}
		onclick={() => shell.toggleRail()}
		><Icon name="panelLeft" /><span class="rail-label"
			>{shell.railOpen
				? m.look_rail_close()
				: shell.railCollapsed
					? m.look_rail_open()
					: m.look_rail_collapse()}</span
		></button
	>
</nav>
