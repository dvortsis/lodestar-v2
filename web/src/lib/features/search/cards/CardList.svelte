<script lang="ts">
	// Cards density (§10.4): the results as rows of cards in the same virtual list. The panel loads
	// this when `density=cards` and keeps `active` as an index into the hits (j/k, `x`, the drawer
	// follow); here a list row is `cols` tiles, so the active tile is the roving one: arrows, j/k and
	// a click or focus on a tile all move `active`. Styles: cards.css.
	import { tick, untrack } from 'svelte';
	import { m } from '$lib/paraglide/messages.js';
	import { createPageScroll, pads } from '$lib/ui/lists/page-scroll.svelte';
	import VirtualList from '$lib/ui/lists/VirtualList.svelte';
	import { tokenPx } from '$lib/ui/overlays/motion';
	import type { SearchHit } from '../results/ResultRow.svelte';
	import { results } from '../results/results.svelte';
	import Card from './Card.svelte';
	import { chunk, observeColumns } from './cards';
	import './cards.css';
	// Search's row actions, the chunk the rows use; the panel fetches it with the first results. Static:
	// a dynamic import put that chunk's whole preload list in this one (about 0.6 kB).
	import Actions from '../results/RowActions.svelte';

	interface Props {
		open: (hit: SearchHit) => void;
		/** Index of the active hit (the panel's `j`/`k` and the drawer follow it). */
		active: number;
	}
	let { open, active = $bindable(0) }: Props = $props();

	let host = $state<HTMLElement>();
	let cols = $state(1);
	let at = $state(0);
	let vl = $state<{
		moveTo: (i: number, focus?: boolean) => void;
		reveal: (i: number) => void;
	}>();
	const rows = $derived(chunk(results.hits, cols));
	// Four comfortable rows tall: the title (two lines), the raw name (when it differs), the badges,
	// the facts (they wrap on a narrow tile) and the actions, which are 44 px under a coarse pointer.
	const height = tokenPx('--row-height-comfortable', 64) * 4;

	// One tab stop: the list gives its active row tabindex 0, but the roving item here is the tile.
	$effect(() => {
		if (!host) return;
		const el = host;
		const demote = () =>
			el
				.querySelectorAll('[role="row"][tabindex="0"]')
				.forEach((r) => r.setAttribute('tabindex', '-1'));
		demote();
		const mo = new MutationObserver(demote);
		mo.observe(el, {
			subtree: true,
			childList: true,
			attributes: true,
			attributeFilter: ['tabindex']
		});
		return () => mo.disconnect();
	});
	$effect(() => {
		const el = host?.closest<HTMLElement>('.rp-list');
		// The first count is the layout, not a change of it.
		return el ? observeColumns(el, (n) => ((was ??= n), (cols = n))) : undefined;
	});
	// The list row follows the active hit (and the other way, for a row focused by the list itself).
	$effect(() => {
		const r = Math.floor(active / cols);
		untrack(() => (at = r));
	});
	$effect(() => {
		const r = at;
		untrack(() => {
			if (Math.floor(active / cols) !== r) active = r * cols;
		});
	});

	async function go(index: number, focus: boolean) {
		const i = Math.min(Math.max(index, 0), results.hits.length - 1);
		if (i < 0) return;
		active = i;
		vl?.moveTo(Math.floor(i / cols), focus); // scrolls the row in (and focuses it)
		await tick();
		if (!focus) return;
		focusTile(i);
	}
	function focusTile(i: number) {
		host
			?.querySelector<HTMLElement>(`[data-hash="${CSS.escape(results.hits[i]?.hash ?? '')}"]`)
			?.focus({ preventScroll: true });
	}
	// The drawer, or the window's width, changes the columns and every row with them. What stays in
	// view is the active tile if it shows whole; else the first tile on screen, once the reader is down
	// in the rows. A tile that had focus gets it back, on screen or not.
	let was: number | undefined;
	let back: number | undefined;
	$effect.pre(() => {
		const now = cols;
		if (was === undefined || now === was || !host) return;
		was = now;
		const focused = host.contains(document.activeElement);
		const tiles = [...host.querySelectorAll<HTMLElement>('[data-hash]')];
		const at = (el?: Element) => el?.getBoundingClientRect() ?? new DOMRect();
		const own = at(tiles.find((t) => t.dataset.hash === results.hits[active]?.hash));
		const [above, below] = pads(host);
		const first = tiles.find((t) => at(t).top >= above)?.dataset.hash;
		const keep =
			own.height && own.top >= above && own.bottom <= innerHeight - below
				? active
				: at(host).top < above
					? results.hits.findIndex((h) => h.hash === first)
					: -1;
		void tick().then(async () => {
			if (keep >= 0) vl?.reveal(Math.floor(keep / now));
			if (back !== undefined) scrollTo(0, back); // last: the list has taken in the new layout
			back = undefined;
			await tick();
			if (focused) focusTile(active);
		});
	});
	export const reveal = (i: number) => vl?.reveal(Math.floor(i / cols));
	export const columns = () => cols;
	/** The columns are about to change back to what they were when the page was at `y`. */
	export const returnTo = (y?: number) => void (back = y);
	export const move = (delta: number) => go(active + delta, true);
	export const moveTo = (i: number) => go(i, true);

	/**
	 * Arrows move between tiles (up and down by a row); the list's own keys act on rows. A key a tile's
	 * control already took is its own: ArrowDown on the loaded More trigger opens its menu (Bits UI).
	 */
	function onKey(event: KeyboardEvent, ctx: { onRow: boolean }) {
		if (ctx.onRow || event.defaultPrevented) return;
		const step: Record<string, number> = {
			ArrowLeft: -1,
			ArrowRight: 1,
			ArrowUp: -cols,
			ArrowDown: cols
		};
		const by = step[event.key];
		if (by === undefined || (event.target as HTMLElement).closest('input,select,textarea')) return;
		event.preventDefault();
		void go(active + by, true);
	}
</script>

<div class="cd-host" bind:this={host}>
	<VirtualList
		bind:this={vl}
		items={rows}
		role="grid"
		getKey={(r) => r.key}
		label={m.search_cards_label()}
		estimateSize={height}
		resetKey={results.shown ?? ''}
		bind:activeIndex={at}
		{onKey}
		pageScroll={createPageScroll()}
		onActivate={(_i, r) =>
			open(r.items[Math.min(Math.max(active - r.start, 0), r.items.length - 1)]!)}
		hasMore={results.hasMore}
		loadingMore={results.loadingMore}
		onLoadMore={() => void results.loadMore()}
		loadMoreLabel={m.search_results_loading_more()}
	>
		{#snippet row(r)}
			<div class="cd-row" style:--cd-cols={cols} role="presentation">
				{#each r.items as hit, i (hit.hash)}
					<div role="gridcell" class="cd-cell">
						<Card
							{hit}
							testid="result-{hit.hash}"
							onopen={open}
							current={r.start + i === active}
							onfocusin={() => (active = r.start + i)}
						>
							{#snippet actions(h)}
								<Actions hit={h} density="comfortable" testid="result-{h.hash}" />
							{/snippet}
						</Card>
					</div>
				{/each}
			</div>
		{/snippet}
	</VirtualList>
</div>
