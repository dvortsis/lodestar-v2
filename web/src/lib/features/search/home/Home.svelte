<script lang="ts">
	// The Search empty state, the home screen (§10.3, §10.4; UI review P6, D11): what Lodestar is,
	// what to type, whether it is working, and the person's recent searches (kept in this browser
	// only). Its own chunk, loaded with the results panel, so it is there in the first frame.
	// Everything that arrives late (the health sentence, saved searches) comes after the static
	// text, so nothing moves.
	import { resolve } from '$app/paths';
	import { formatCount } from '$lib/format';
	import { currentLocale } from '$lib/i18n/locale.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import { shellStatus } from '$lib/shell/status.svelte';
	import Button from '$lib/ui/controls/Button.svelte';
	import { clearRecent, loadRecent } from '../assist/recent';
	import { EXAMPLES } from '../query/examples';
	import { searchHref } from '../results/links';
	import type { components } from '$lib/api/schema';

	interface Props {
		/** Focus the query bar. */
		focusBar: () => void;
		/** Searchable torrents; null while unknown. */
		count: number | null;
		saved: components['schemas']['SavedSearchView'][];
	}
	let { focusBar, count, saved }: Props = $props();

	const locale = $derived(currentLocale());
	let recent = $state(loadRecent());

	let title = $state<HTMLElement>();
	const kind = $derived(shellStatus.pill.kind);
	// Working and ready are good news; the rest says where to look.
	const healthLinks = $derived(
		kind === 'paused' || kind === 'stalled' || kind === 'failed' || kind === 'restart'
	);
	const health = $derived(
		kind === 'crawling'
			? m.search_home_health_working()
			: kind === 'idle'
				? m.search_home_health_ready()
				: kind === 'paused'
					? m.search_home_health_paused()
					: kind === 'restart'
						? m.search_home_health_restart()
						: kind === 'stalled' || kind === 'failed'
							? m.search_home_health_attention()
							: ''
	);
</script>

<div class="rp-empty" data-home="" data-testid="results-empty">
	<p class="rp-empty-title" data-testid="results-empty-title" tabindex="-1" bind:this={title}>
		{count !== null
			? m.search_home_title({ count: formatCount(count, locale) })
			: m.search_home_title_unknown()}
	</p>
	<p>{m.search_home_lead()}</p>
	<ul class="rp-examples">
		{#each EXAMPLES.slice(0, 3) as ex (ex.query)}
			<li>
				<!-- The query last on its line: the mono font arrives late, and growing text there moves
				     nothing after it. -->
				{ex.goal()} ·
				<!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- searchHref() resolves -->
				<a class="rp-link" href={searchHref(ex.query)}><code>{ex.query}</code></a>
			</li>
		{/each}
	</ul>
	<Button onclick={focusBar}>{m.search_results_empty_focus()}</Button>
	<!-- Help for a first visit (X-help's follow-up): a plain anchor in this lazy chunk, so the Search
	     route's first load doesn't grow (X-help ruling B). Static text, above the recent and saved
	     lists, so nothing moves. `target`: a standalone link, 44 px under a coarse pointer. -->
	<p>
		<a class="rp-link target" href={resolve('/help')}>{m.search_home_help()}</a>
	</p>
	<!-- The health sentence: always there, at its own height, because the status arrives after the
	     first frame. After the static text, so the examples follow the lead's "try one of these:" at
	     the paragraph step and an empty line is no band inside it (DR-a-12); its reserved height
	     still keeps the recent and saved lists below it from moving. -->
	<p class="rp-health" data-testid="home-health">
		{#if kind === 'waiting'}
			{@const restarts = shellStatus.pill.waits === 'restart'}
			{restarts ? m.search_home_health_waiting_restart() : m.search_home_health_waiting()}
			<a class="rp-link" href="{resolve('/welcome')}?next=/search"
				>{restarts ? m.search_home_health_how() : m.search_home_health_answer()}</a
			>{:else if health && healthLinks}<a
				class="rp-link"
				href={resolve(kind === 'restart' ? '/settings' : '/insights')}>{health}</a
			>{:else}{health}{/if}
	</p>
	{#if recent.length}
		<h3 class="rp-empty-sub">{m.search_home_recent()}</h3>
		<ul class="rp-examples" data-testid="home-recent">
			{#each recent as q (q)}
				<!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- searchHref() resolves -->
				<li><a class="rp-link wrap-anywhere" href={searchHref(q)}>{q}</a></li>
			{/each}
		</ul>
		<p class="rp-empty-note">
			{m.search_home_recent_note()}
			<Button
				variant="quiet"
				data-testid="home-recent-clear"
				onclick={() => (clearRecent(), (recent = []), title?.focus())}
				>{m.search_home_recent_clear()}</Button
			>
		</p>
	{/if}
	<!-- Last: the list arrives with its request, after the rest has painted, and must not push
	     anything down (a layout shift). -->
	{#if saved.length}
		<h3 class="rp-empty-sub">{m.search_home_saved()}</h3>
		<ul class="rp-examples" data-testid="results-saved">
			{#each saved as s (s.id)}
				<!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- searchHref() resolves -->
				<li><a class="rp-link" href={searchHref(s.q, s.sort)}>{s.name}</a></li>
			{/each}
		</ul>
	{/if}
</div>
