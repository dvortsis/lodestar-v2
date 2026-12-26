<script lang="ts">
	import {
		PAGE_ACTIONS,
		PAGE_BODY,
		PAGE_FRAME,
		PAGE_H1,
		PAGE_HEADER
	} from '$lib/ui/layout/classes';
	// /t/{hash} as a full page (a direct link, or "Open full page"). From Search it is a drawer
	// instead (features/detail/DetailHost). The page is the shared frame (ui/layout); from 64 rem the summary stands beside the rest (page.css).
	import { onMount, untrack } from 'svelte';
	import { afterNavigate } from '$app/navigation';
	import { resolve } from '$app/paths';
	import { showBidi } from '$lib/util/bidi';
	import { m } from '$lib/paraglide/messages.js';
	import DetailActions from '$lib/features/detail/DetailActions.svelte';
	import DetailView from '$lib/features/detail/DetailView.svelte';
	import { setDrawerTarget } from '$lib/features/detail/target';
	import { DetailModel } from '$lib/features/detail/model.svelte';
	import '$lib/features/detail/detail.css';
	import '$lib/features/detail/page.css';
	import { pageTitle } from '$lib/shell/page-title.svelte';

	let { data } = $props();
	const model = new DetailModel();

	$effect(() => {
		untrack(() => model.load(data.hash));
		setDrawerTarget(data.hash);
		return () => {
			model.destroy();
			setDrawerTarget(null);
		};
	});
	// Back to Search keeps the Search's own address: the drawer's /t URL carries the query and filters
	// (its `?…`), so the link is /search with them. A direct link has none, so it is plain /search.
	let search = $state('');
	afterNavigate(({ from }) => {
		const url = from?.url; // can be absent on a reload-like entry
		search = url?.pathname === '/search' ? url.search : '';
	});
	// The page of a torrent that isn't in the index loads only then; null when it can't, and
	// DetailView says it.
	const missing = $derived(model.error?.code === 'torrent_not_found');
	let Missing = $state.raw<
		typeof import('$lib/features/detail/MissingTorrent.svelte').default | null
	>();
	$effect(() => {
		if (missing)
			void import('$lib/features/detail/MissingTorrent.svelte').then(
				(mod) => (Missing = mod.default),
				() => (Missing = null)
			);
	});
	onMount(
		() =>
			void import('$lib/features/detail/commands').then(
				(mod) => mod.registerDetailCommands(),
				() => {}
			)
	);

	// Here, not in MissingTorrent: a title set there would stay on the next torrent's page.
	pageTitle(() => (missing ? m.detail_not_found_title() : showBidi(model.title) || m.torrent()));
</script>

{#if missing && Missing !== null}
	{#if Missing}<Missing back={resolve('/search') + search} />{/if}
{:else}
	<div class={PAGE_FRAME} data-page-frame="">
		<div class={PAGE_BODY}>
			<div class="ls-detail-page flex w-full flex-col gap-4">
				<!-- eslint-disable svelte/no-navigation-without-resolve -- resolve('/search') plus the page's own query string -->
				<a
					class="ls-focus target w-fit text-primary underline"
					href={resolve('/search') + search}
					data-testid="detail-back-search">{m.detail_back_search()}</a
				>
				<!-- eslint-enable svelte/no-navigation-without-resolve -->
				<header class={PAGE_HEADER}>
					<h1 class={PAGE_H1} tabindex="-1">{showBidi(model.title) || m.torrent()}</h1>
					<div class="{PAGE_ACTIONS} ls-detail-page-actions">
						<DetailActions detail={model.detail} mode="page" />
						<a
							class="link ls-focus target w-fit justify-start text-small"
							href="{resolve('/help')}/torrent">{m.help_link_torrent()}</a
						>
					</div>
				</header>
				<DetailView {model} mode="page" />
			</div>
		</div>
	</div>
{/if}
