<script lang="ts" generics="T">
	// Virtualised listbox / grid / tree body with a roving tabindex (§10.13). It owns scrolling,
	// the active item, arrow/Home/End/PageUp/PageDown, typeahead and the "load more" sentinel.
	// Anything else (j/k, Space, tree arrows) is the caller's: `onKey` runs first and a
	// `preventDefault()` there skips the built-ins; the shortcut registry itself belongs to W9.
	import { createVirtualizer, type VirtualItem } from '@tanstack/svelte-virtual';
	import { tick, untrack, type Snippet } from 'svelte';
	import { defaultRowHeight } from '../overlays/motion';
	import type { PageScroll } from './page-scroll.svelte';
	import './lists.css';

	type Role = 'listbox' | 'grid' | 'tree' | 'treegrid';
	const ITEM_ROLE: Record<Role, string> = {
		listbox: 'option',
		grid: 'row',
		tree: 'treeitem',
		treegrid: 'row'
	};

	interface RowState {
		active: boolean;
	}
	interface Props {
		items: T[];
		getKey: (item: T, index: number) => string;
		/** Accessible name of the list. */
		label: string;
		role?: Role;
		/** Row height in px (fixed per density, §10.1). Defaults to `--row-height-compact`, or `--target-min` under a coarse pointer. */
		estimateSize?: number;
		/** Opt in to measuring each row (a ResizeObserver per row) when heights vary. */
		measureRows?: boolean;
		row: Snippet<[item: T, index: number, state: RowState]>;
		/** Sticky header rendered inside the scroller (a table's column headers). */
		header?: Snippet;
		/** Extra attributes per row (aria-selected, aria-level, ...). */
		itemAttrs?: (item: T, index: number) => Record<string, string | number | boolean | undefined>;
		multiselectable?: boolean;
		/** Total row count when `items` is a window of a larger set (aria-setsize / aria-rowcount). */
		totalCount?: number;
		/** Index of the active row (the one with tabindex 0). Survives prepends via its key. */
		activeIndex?: number;
		onActiveChange?: (index: number, item: T) => void;
		/** Enter, or a click on a row. */
		onActivate?: (index: number, item: T) => void;
		/** `onRow` is false when the key came from a control inside the row (a checkbox, a button). */
		onKey?: (event: KeyboardEvent, ctx: { index: number; item: T; onRow: boolean }) => void;
		/** Enables typeahead: the text a row is matched by. */
		getText?: (item: T) => string;
		/**
		 * Cursor paging: rendering the sentinel row calls `onLoadMore` once per `items.length`.
		 * A load that ends (`loadingMore` true→false) without new rows is requested again at once, so
		 * on an error the feature must clear `hasMore` (and show its error); otherwise a failing
		 * fetch is retried in a tight loop.
		 */
		hasMore?: boolean;
		loadingMore?: boolean;
		onLoadMore?: () => void;
		/** Text of the sentinel row (e.g. "Loading more…"); announced politely. */
		loadMoreLabel?: string;
		/**
		 * When this changes (new query, new sort) the list starts over: first row active, scrolled to
		 * top. A row that has focus through the change and is still in `items` stays the active one
		 * instead (scrolled into view), so j/k carry on from the focused row, as the arrows do.
		 * Only a row that has focus itself counts: a control inside a row (the cards' tiles) doesn't.
		 */
		resetKey?: unknown;
		/** `createPageScroll()`: the page scrolls the rows, not this list. Read once; no `header`. */
		pageScroll?: PageScroll;
		class?: string;
	}
	let {
		items,
		getKey,
		label,
		role = 'listbox',
		estimateSize: estimateProp,
		measureRows = false,
		row,
		header,
		itemAttrs,
		multiselectable = false,
		totalCount,
		activeIndex = $bindable(0),
		onActiveChange,
		onActivate,
		onKey,
		getText,
		hasMore = false,
		loadingMore = false,
		onLoadMore,
		loadMoreLabel = '',
		resetKey,
		pageScroll,
		class: className = ''
	}: Props = $props();

	const estimateSize = $derived(estimateProp ?? defaultRowHeight());
	let scroller = $state<HTMLElement>();
	let headerHeight = $state(0);
	/** Where the rows start in what scrolls. */
	const start = $derived(pageScroll?.top ?? headerHeight);
	$effect(() => (scroller ? pageScroll?.attach(scroller) : undefined));
	const isGrid = $derived(role === 'grid' || role === 'treegrid');
	const count = $derived(items.length + (hasMore ? 1 : 0));

	// --- active row, tracked by key so a prepend cannot move focus to another row -------------
	let activeKey = $state<string | null>(null);
	/** Index of the row with `key`: the active row's own slot first, then a scan. */
	function findIndex(key: string, hint: number): number | undefined {
		const at = items[hint];
		if (at !== undefined && getKey(at, hint) === key) return hint;
		for (let i = 0; i < items.length; i++) if (getKey(items[i] as T, i) === key) return i;
		return undefined;
	}
	$effect.pre(() => {
		// Items changed: re-resolve the active row by key; fall back to clamping the index.
		void items;
		untrack(() => {
			const k = activeKey;
			if (k !== null) {
				const at = findIndex(k, activeIndex);
				if (at !== undefined) activeIndex = at;
				else activeIndex = Math.min(activeIndex, Math.max(0, items.length - 1));
			} else activeIndex = Math.min(Math.max(activeIndex, 0), Math.max(0, items.length - 1));
			const item = items[activeIndex];
			if (item !== undefined) activeKey = getKey(item, activeIndex);
		});
	});

	const virt = createVirtualizer<HTMLElement, HTMLElement>({
		count: 0,
		getScrollElement: () => scroller ?? null,
		estimateSize: () => estimateSize,
		overscan: 6,
		...untrack(() => pageScroll?.options)
	});
	/** Scrolls row `i` into view; the active row stays the one it is. */
	export function reveal(i: number) {
		if (pageScroll) pageScroll.reveal($virt, i);
		else $virt.scrollToIndex(i, { align: 'auto' });
	}

	// Remembered after every render: the first visible row and how far into it the view is.
	let anchor: { key: string; delta: number } | null = null;
	let lastItems: T[] | undefined;
	/** The rows start over, so there is no place to keep; a row to bring in once they're drawn. */
	let fresh: number | true | undefined;
	let lastReset: unknown = untrack(() => resetKey);

	$effect.pre(() => {
		// Keep the active row mounted (so focus survives scrolling away from it) and keyed.
		const active = activeIndex;
		const list = items;
		const margin = start;
		const size = estimateSize;
		const resetKeyNow = resetKey;
		const total = count;
		void scroller; // re-run once the scroll element is bound so the virtualiser can attach
		// The store notifies on setOptions; read it untracked or this effect re-triggers itself.
		untrack(() => {
			$virt.setOptions({
				count: total,
				estimateSize: () => size,
				scrollMargin: margin,
				scrollPaddingStart: margin,
				getItemKey: (i) => (i < list.length ? getKey(list[i] as T, i) : '__load-more__'),
				rangeExtractor: (range) => {
					// eslint-disable-next-line svelte/prefer-svelte-reactivity -- local to this call
					const out = new Set<number>();
					for (let i = range.startIndex - range.overscan; i <= range.endIndex + range.overscan; i++)
						if (i >= 0 && i < range.count) out.add(i);
					if (active >= 0 && active < range.count) out.add(active);
					return [...out].sort((a, b) => a - b);
				}
			});
			// Rows appeared above the viewport (live inserts): keep what the user is looking at in place.
			const a = list !== lastItems ? anchor : null;
			const before = lastItems;
			lastItems = list;
			if (resetKeyNow !== lastReset) {
				lastReset = resetKeyNow;
				fresh = true;
				requestedAt = -1;
				// The DOM still shows the rows from before, so the focused row is found in `before`.
				const kept = focusedKey(before);
				const at = kept === undefined ? undefined : findIndex(kept, 0);
				if (kept !== undefined && at !== undefined) {
					activeKey = kept;
					activeIndex = at;
					if (pageScroll) fresh = at;
					else reveal(at);
				} else {
					activeKey = null;
					activeIndex = 0;
					if (pageScroll) pageScroll.reset();
					else $virt.scrollToOffset(0);
				}
			} else if (a && scroller && scroller.scrollTop > 0) {
				const at = findIndex(a.key, 0);
				const target = at === undefined ? undefined : $virt.getOffsetForIndex(at, 'start')?.[0];
				if (target !== undefined) $virt.scrollToOffset(target - margin + a.delta);
			}
		});
	});

	$effect(() => {
		const first = rows.find((v) => v.index < items.length);
		if (!first || !scroller) return;
		if (pageScroll) {
			const list = items;
			untrack(() => pageScroll.keep($virt, list, getKey, fresh !== undefined));
			if (typeof fresh === 'number') {
				const kept = fresh;
				untrack(() => reveal(kept));
				void tick().then(() => focusRow(kept)); // moving its element took the focus from it
			}
			fresh = undefined;
			return;
		}
		anchor = {
			key: getKey(items[first.index] as T, first.index),
			delta: scroller.scrollTop - (first.start - headerHeight)
		};
	});

	/** Key of the row that has focus itself (not a control inside it), in the rows `shown`. */
	function focusedKey(shown: T[] | undefined): string | undefined {
		const el = document.activeElement as HTMLElement | null;
		if (!shown || !el?.dataset.index || !scroller?.contains(el)) return undefined;
		const i = Number(el.dataset.index);
		const item = shown[i];
		return item === undefined ? undefined : getKey(item, i);
	}

	let requestedAt = -1;
	// --- load more ---------------------------------------------------------------------------
	let wasLoading = false;
	$effect(() => {
		// A page that ended without new rows failed or came back empty: allow asking again.
		if (wasLoading && !loadingMore && requestedAt === items.length) requestedAt = -1;
		wasLoading = loadingMore;
		if (!hasMore || loadingMore || !onLoadMore) return;
		const sentinelShown = $virt.getVirtualItems().some((v) => v.index >= items.length);
		if (sentinelShown && requestedAt !== items.length) {
			requestedAt = items.length;
			untrack(onLoadMore);
		}
	});

	// --- keyboard ----------------------------------------------------------------------------
	function setActive(index: number, focus = true) {
		if (!items.length) return;
		const i = Math.min(Math.max(index, 0), items.length - 1);
		const item = items[i] as T;
		activeIndex = i;
		activeKey = getKey(item, i);
		onActiveChange?.(i, item);
		reveal(i);
		if (focus) queueMicrotask(() => focusRow(i));
	}
	function focusRow(i: number) {
		const el = scroller?.querySelector<HTMLElement>(`[data-index="${i}"]`);
		el?.focus({ preventScroll: true });
	}
	export function focusActive() {
		focusRow(activeIndex);
	}
	export function move(delta: number) {
		setActive(activeIndex + delta);
	}
	export function moveTo(index: number, focus = true) {
		setActive(index, focus);
	}

	let typed = '';
	let typedAt = 0;
	function typeahead(char: string): boolean {
		if (!getText) return false;
		const now = Date.now();
		typed = now - typedAt > 700 ? char : typed + char;
		typedAt = now;
		const needle = typed.toLowerCase();
		const same = typed.length > 1 && [...typed].every((c) => c === typed[0]);
		const from = same ? activeIndex + 1 : activeIndex + (typed.length > 1 ? 0 : 1);
		const n = items.length;
		for (let step = 0; step < n; step++) {
			const i = (from + step) % n;
			const text = getText(items[i] as T).toLowerCase();
			if (text.startsWith(same ? needle[0]! : needle)) {
				setActive(i);
				return true;
			}
		}
		return false;
	}

	function pageSize() {
		return Math.max(
			1,
			Math.floor((pageScroll?.height() ?? scroller?.clientHeight ?? 0) / estimateSize) - 1
		);
	}

	function onkeydown(event: KeyboardEvent) {
		const rowEl = (event.target as HTMLElement).closest<HTMLElement>('[data-index]');
		if (!rowEl || !scroller?.contains(rowEl)) return;
		const index = Number(rowEl.dataset.index);
		const item = items[index];
		if (item === undefined) return;
		const onRow = event.target === rowEl;
		onKey?.(event, { index, item, onRow });
		if (event.defaultPrevented || !onRow) return;
		const k = event.key;
		const handled =
			k === 'ArrowDown'
				? (setActive(index + 1), true)
				: k === 'ArrowUp'
					? (setActive(index - 1), true)
					: k === 'Home'
						? (setActive(0), true)
						: k === 'End'
							? (setActive(items.length - 1), true)
							: k === 'PageDown'
								? (setActive(index + pageSize()), true)
								: k === 'PageUp'
									? (setActive(index - pageSize()), true)
									: k === 'Enter'
										? (onActivate?.(index, item), true)
										: k.length === 1 &&
											  !event.ctrlKey &&
											  !event.metaKey &&
											  !event.altKey &&
											  k !== ' '
											? typeahead(k)
											: false;
		if (handled) event.preventDefault();
	}

	function onclick(event: MouseEvent) {
		const target = event.target as HTMLElement;
		const rowEl = target.closest<HTMLElement>('[data-index]');
		if (!rowEl) return;
		const index = Number(rowEl.dataset.index);
		const item = items[index];
		if (item === undefined) return;
		// A click on a control inside the row (a checkbox) makes the row active and takes focus
		// back to it, so the arrow keys keep working; it does not activate the row.
		const onControl = target !== rowEl && !!target.closest('input,button,a,select,textarea');
		setActive(index, onControl);
		if (!onControl) onActivate?.(index, item);
	}

	function measure(node: HTMLElement) {
		if (measureRows) $virt.measureElement(node);
	}

	const total = $derived(totalCount ?? items.length);
	const rows = $derived($virt.getVirtualItems() as VirtualItem[]);
</script>

<div class="relative {pageScroll ? '' : 'h-full'} {className}">
	<div
		bind:this={scroller}
		{role}
		aria-label={label}
		aria-multiselectable={multiselectable || undefined}
		aria-rowcount={isGrid
			? hasMore && totalCount === undefined
				? -1
				: total + (header ? 1 : 0)
			: undefined}
		{onkeydown}
		{onclick}
		class={pageScroll ? undefined : 'h-full overflow-auto'}
	>
		{#if header}
			<div bind:offsetHeight={headerHeight} class="sticky top-0 z-10 bg-base-100">
				{@render header()}
			</div>
		{/if}
		<div role="presentation" class="relative w-full" style:height="{$virt.getTotalSize()}px">
			{#each rows as v (v.key)}
				{#if v.index < items.length}
					{@const item = items[v.index] as T}
					{@const active = v.index === activeIndex}
					<div
						use:measure
						data-index={v.index}
						role={ITEM_ROLE[role]}
						aria-posinset={isGrid ? undefined : v.index + 1}
						aria-setsize={isGrid ? undefined : total}
						aria-rowindex={isGrid ? v.index + 1 + (header ? 1 : 0) : undefined}
						{...itemAttrs?.(item, v.index)}
						{...{ tabindex: active ? 0 : -1 }}
						class="ls-row-focus absolute inset-x-0 top-0 w-full"
						style:height={measureRows ? undefined : `${v.size}px`}
						style:transform="translateY({v.start - start}px)"
					>
						{@render row(item, v.index, { active })}
					</div>
				{:else}
					<div
						use:measure
						data-index={v.index}
						role="presentation"
						aria-hidden="true"
						class="absolute inset-x-0 top-0 w-full p-2 text-center text-small text-muted-text"
						style:height={measureRows ? undefined : `${v.size}px`}
						style:transform="translateY({v.start - start}px)"
					>
						{loadingMore ? loadMoreLabel : ''}
					</div>
				{/if}
			{/each}
		</div>
	</div>
	<div role="status" class="sr-only">{loadingMore ? loadMoreLabel : ''}</div>
</div>
