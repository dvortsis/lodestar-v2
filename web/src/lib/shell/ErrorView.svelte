<script lang="ts">
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { m } from '$lib/paraglide/messages.js';
	import StateScreen from '$lib/shell/StateScreen.svelte';

	const notFound = $derived(page.status === 404);
	// One step back: the part of the app the address is in, or Search. Insights keeps its range. The
	// words are this view's own: sharing the navigation's would split them off the top bar's chunk.
	const PARTS: Record<string, () => string> = {
		discover: m.shell_state_to_discover,
		alerts: m.shell_state_to_alerts,
		insights: m.shell_state_to_insights,
		settings: m.shell_state_to_settings,
		help: m.shell_state_to_help
	};
	const part = $derived(page.url.pathname.split('/')[1]!);
	const known = $derived(notFound && Object.hasOwn(PARTS, part));
	const back = $derived(
		known ? `/${part}${part === 'insights' ? page.url.search : ''}` : '/search'
	);
</script>

<svelte:head
	><title>{notFound ? m.shell_state_not_found_title() : m.shell_state_error_title()}</title
	></svelte:head
>

<StateScreen
	title={notFound ? m.shell_state_not_found_title() : m.shell_state_error_title()}
	text={notFound ? m.shell_state_not_found_text() : m.shell_state_error_text()}
	code={notFound ? undefined : m.shell_state_error_code({ status: String(page.status) })}
	scene={notFound ? 'empty_state_explore' : undefined}
>
	{#snippet actions()}
		<a href={resolve(back as '/search')} class="btn btn-primary"
			>{known ? PARTS[part]!() : m.shell_state_home()}</a
		>
		{#if !notFound}
			<a href="{resolve('/help')}/problem" class="btn btn-ghost">{m.help_problem_link()}</a>
			<button
				type="button"
				class="btn btn-outline border-field-border"
				onclick={() => location.reload()}>{m.shell_state_retry()}</button
			>
		{/if}
	{/snippet}
</StateScreen>
