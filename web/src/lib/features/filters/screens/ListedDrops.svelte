<script lang="ts">
	// The child-safety core's drops that were judged on a source's listing, by hash, rule and time:
	// no name is kept, and nothing here releases one. Adult holds are left out unless "Show adult
	// content" is on, as in the queue.
	import { onDestroy, onMount } from 'svelte';
	import { api, isAbort } from '$lib/api/client';
	import type { components } from '$lib/api/schema';
	import { formatCount, formatDateTime } from '$lib/format';
	import { currentLocale, displayTimeZone } from '$lib/i18n/locale.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Badge from '$lib/ui/labels/Badge.svelte';
	import Mono from '$lib/ui/labels/Mono.svelte';
	import type { Model } from './model.svelte';

	let { model }: { model: Model } = $props();

	let page = $state.raw<components['schemas']['Tombstones'] | null>(null);
	let failed = $state(false);
	let ctl: AbortController | undefined;

	async function load(cursor?: string) {
		ctl?.abort();
		const mine = (ctl = new AbortController());
		try {
			const next = await api.get('/filters/tombstones', {
				query: { listed: true, limit: 100, ...(cursor ? { cursor } : {}) },
				signal: mine.signal
			});
			page =
				cursor && page ? { ...next, tombstones: [...page.tombstones, ...next.tombstones] } : next;
			failed = false;
		} catch (e) {
			if (!isAbort(e)) failed = true;
		}
	}
	// A change can release one: read again with the overview, as the queue does.
	$effect(() => {
		void model.overview;
		void load();
	});
	onDestroy(() => ctl?.abort());
	// The press that loaded this took its own button away.
	let heading = $state<HTMLElement>();
	onMount(() => {
		if (!document.activeElement || document.activeElement === document.body) heading?.focus();
	});

	const rows = $derived(page?.tombstones.filter((t) => model.adult || !t.adult_hold) ?? []);
	const total = $derived((page?.total ?? 0) - (model.adult ? 0 : (page?.total_adult ?? 0)));
	// A page of nothing but what's left out reads on to the next, as the queue does.
	$effect(() => {
		if (page?.next_cursor && rows.length === 0) void load(page.next_cursor);
	});
	const when = (at: number) => formatDateTime(at, currentLocale(), { timeZone: displayTimeZone() });
</script>

<section class="flex flex-col gap-3" aria-labelledby="filters-listed-h" data-testid="listed-drops">
	<h3 id="filters-listed-h" class="text-body font-semibold" tabindex="-1" bind:this={heading}>
		{m.filters_listed_heading()}
	</h3>
	<p class="text-muted-text">{m.filters_listed_help()}</p>
	{#if failed}
		<Banner kind="error">
			{m.filters_listed_failed()}
			{#snippet action()}
				<Button onclick={() => load()}>{m.filters_retry()}</Button>
			{/snippet}
		</Banner>
	{:else if page === null}
		<p role="status" class="sr-only">{m.filters_loading()}</p>
	{:else}
		<p data-testid="listed-count">
			{total
				? m.filters_listed_count({ count: formatCount(total, currentLocale()) })
				: m.filters_listed_empty()}
		</p>
	{/if}
	<ul class="flex flex-col gap-2">
		{#each rows as t (t.hash)}
			<li class="flex flex-wrap items-center gap-3" data-testid="listed-{t.hash}">
				<Mono wrap>{t.hash}</Mono>
				<Badge>{t.rule}</Badge>
				<span class="text-muted-text">{when(t.at)}</span>
			</li>
		{/each}
	</ul>
	{#if page?.next_cursor && rows.length}
		<div>
			<Button onclick={() => load(page?.next_cursor ?? undefined)} data-testid="listed-more"
				>{m.filters_queue_more()}</Button
			>
		</div>
	{/if}
</section>
