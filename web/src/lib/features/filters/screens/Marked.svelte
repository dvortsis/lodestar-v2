<script lang="ts">
	// The torrents you confirmed or reported as abuse, by hash (no name is kept), with what each
	// also refuses by its file sizes. "Take back" goes through the flow's dialog: the server's
	// warning and the password. It loads on demand and again whenever the overview does.
	import { onDestroy, onMount, tick } from 'svelte';
	import { api, isAbort } from '$lib/api/client';
	import type { components } from '$lib/api/schema';
	import { formatBytes, formatCount, formatDate } from '$lib/format';
	import { currentLocale, displayTimeZone } from '$lib/i18n/locale.svelte';
	import { m } from '$lib/paraglide/messages.js';
	import Button from '$lib/ui/controls/Button.svelte';
	import Banner from '$lib/ui/feedback/Banner.svelte';
	import Mono from '$lib/ui/labels/Mono.svelte';
	import { removeCs1 } from './ops';
	import type { Overview } from './model.svelte';
	import type { Ask } from './types';

	type Confirmed = components['schemas']['Confirmed'];
	let { o, ask }: { o: Overview; ask: Ask } = $props();

	let list = $state.raw<Confirmed | null>(null);
	let failed = $state(false);
	let ctl: AbortController | undefined;

	let heading = $state<HTMLElement>();
	let rows = $state<HTMLElement>();
	/** The row last acted on: when its button goes, focus goes to the row now in its place. */
	let at = 0;
	const next = () => rows?.querySelectorAll<HTMLElement>(':scope > li button')[at] ?? heading;
	const lost = () => !document.activeElement || document.activeElement === document.body;
	// The button that showed the list is gone, and focus with it.
	onMount(() => {
		if (lost()) heading?.focus();
	});

	async function load(cursor?: string) {
		ctl?.abort();
		const mine = (ctl = new AbortController());
		try {
			const page = await api.get('/filters/confirmed', {
				query: cursor ? { cursor } : {},
				signal: mine.signal
			});
			const had = !lost();
			list = cursor && list ? { ...page, entries: [...list.entries, ...page.entries] } : page;
			failed = false;
			await tick();
			if (had && lost()) next()?.focus();
		} catch (e) {
			if (!isAbort(e)) failed = true;
		}
	}
	$effect(() => {
		void o;
		void load();
	});
	onDestroy(() => ctl?.abort());

	const when = (at: number) => formatDate(at, currentLocale(), { timeZone: displayTimeZone() });
	/** What an entry refuses by file sizes. They aren't known for one from before they were kept. */
	const sizes = (s: Confirmed['entries'][number]['by_sizes'][number]) => {
		const count = formatCount(s.dropped, currentLocale());
		return s.files === null || s.bytes === null
			? m.filters_mine_sizes_unknown({ count })
			: m.filters_mine_sizes({
					files: formatCount(s.files, currentLocale()),
					size: formatBytes(s.bytes, currentLocale()),
					count
				});
	};
</script>

<section class="flex flex-col gap-3" aria-labelledby="filters-mine-h" data-testid="filters-mine">
	<h3 id="filters-mine-h" class="text-body font-semibold" tabindex="-1" bind:this={heading}>
		{m.filters_mine_heading()}
	</h3>
	<p class="text-muted-text">{m.filters_mine_help()}</p>
	{#if failed}
		<Banner kind="error">
			{m.filters_mine_failed()}
			{#snippet action()}
				<Button onclick={() => load()}>{m.filters_retry()}</Button>
			{/snippet}
		</Banner>
	{:else if list === null}
		<p role="status" class="sr-only">{m.filters_loading()}</p>
	{:else if list.entries.length === 0}
		<p class="text-muted-text" data-testid="mine-empty">{m.filters_mine_empty()}</p>
	{/if}
	<ul class="flex flex-col gap-4" bind:this={rows}>
		{#each list?.entries ?? [] as e, n (e.hashes[0])}
			<li class="flex flex-col items-start gap-1" data-testid="mine-{e.hashes[0]}">
				{#each e.hashes as h (h)}<Mono wrap>{h}</Mono>{/each}
				<span class="text-muted-text"
					>{e.reported
						? m.filters_mine_reported({ date: when(e.added_at) })
						: m.filters_mine_confirmed({ date: when(e.added_at) })}</span
				>
				{#each e.by_sizes as s, i (i)}
					<span data-testid="mine-sizes">{sizes(s)}</span>
					{#if s.shared}<span class="text-muted-text" data-testid="mine-shared"
							>{m.filters_mine_shared()}</span
						>{/if}
				{:else}
					<span>{m.filters_mine_exact()}</span>
				{/each}
				<Button
					dense
					variant="danger"
					aria-label={m.filters_mine_take_back_of({ hash: e.hashes[0] ?? '' })}
					onclick={() => {
						at = n;
						void ask(removeCs1(e.hashes), {
							title: m.filters_mine_title(),
							description: m.filters_mine_note(),
							danger: true,
							applyLabel: m.filters_mine_take_back(),
							back: next
						});
					}}
					data-testid="mine-take-back-{e.hashes[0]}">{m.filters_mine_take_back()}</Button
				>
			</li>
		{/each}
	</ul>
	{#if list?.next_cursor}
		<div>
			<Button
				onclick={() => {
					at = list?.entries.length ?? 0;
					void load(list?.next_cursor ?? undefined);
				}}
				data-testid="mine-more">{m.filters_queue_more()}</Button
			>
		</div>
	{/if}
</section>
