// Page scroll for VirtualList: the page scrolls the rows, not a box inside it, so what follows the
// list on the page follows its last row. The rows stay virtualised, against the window. Its own
// module, passed as VirtualList's `pageScroll`, so a list that scrolls itself (Logs, a file tree)
// doesn't carry it.
//
// Rows brought into view stay clear of the list's own `scroll-margin`, which a page with sticky bars
// sets, and of the root's `scroll-padding` (the restart tray's room). The list keeps the reader's
// place itself, as not every browser anchors scrolling.
import { observeWindowOffset, observeWindowRect, type Virtualizer } from '@tanstack/svelte-virtual';

type Whole = Virtualizer<HTMLElement, HTMLElement>;
type Virtual = Pick<Whole, 'options' | 'getTotalSize' | 'getVirtualItems' | 'measurementsCache'>;
/** What covers the window's top and bottom for `el`: the page's scroll padding and its own margin. */
export function pads(el: Element = document.documentElement) {
	const page = getComputedStyle(document.documentElement);
	const own = getComputedStyle(el);
	const px = (v: string) => parseFloat(v) || 0; // `auto`, by default
	return [
		px(page.scrollPaddingTop) + px(own.scrollMarginTop),
		px(page.scrollPaddingBottom) + px(own.scrollMarginBottom)
	] as const;
}
/** Any of `el` is in sight: focus may move on from it without pulling the reader back. */
export function onScreen(el: Element) {
	const [above, below] = pads(el);
	const { top, bottom } = el.getBoundingClientRect();
	return top <= innerHeight - below && bottom >= above;
}
const near = (a: number, b: number) => Math.abs(a - b) < 1;

export function createPageScroll() {
	let el: HTMLElement | undefined;
	/** Where the list starts in the page. */
	let top = $state(0);
	/** The page's scroll position when the list was last seen at `top`. */
	let seen = 0;
	/** The first row on screen and its place in the list, and the rows it was read from. */
	let anchor: { key: string; at: number } | undefined;
	let shown: unknown;

	const topNow = () => (el?.getBoundingClientRect().top ?? 0) + scrollY;
	/**
	 * Something above the list grew or shrank, or `by` px of rows came in above the ones on screen:
	 * while the reader is in the rows, they stay put. From the last settled position, not the current
	 * one, which the browser may have clamped (a shorter page) or Back restored for the new layout
	 * already: either way the move is made once.
	 */
	function place(by = 0) {
		const now = topNow();
		if (by || !near(now, top)) {
			// Also a reader at the first row, when it would go up under what is pinned.
			if (seen > top || (now < top && seen > now - pads(el)[0])) scrollTo(0, seen + now - top + by);
			top = now;
		}
		seen = scrollY;
	}

	return {
		get top() {
			return top;
		},
		/** The virtualiser's options that make the window its scroller. */
		options: {
			getScrollElement: () => (el ? window : null),
			observeElementRect: observeWindowRect,
			observeElementOffset: observeWindowOffset,
			initialOffset: () => scrollY
		} as unknown as Partial<Whole['options']>,
		attach(list: HTMLElement) {
			el = list;
			top = topNow();
			seen = scrollY;
			const onscroll = () => {
				if (near(topNow(), top)) seen = scrollY;
			};
			// The browser's own anchoring would move the page a second time.
			const root = document.documentElement.style;
			root.overflowAnchor = 'none';
			// Whatever moves the list (a banner, a wrapped toolbar) also resizes the page.
			const observer = new ResizeObserver(() => place());
			observer.observe(document.body);
			addEventListener('scroll', onscroll, { passive: true });
			return () => {
				observer.disconnect();
				removeEventListener('scroll', onscroll);
				root.overflowAnchor = '';
			};
		},
		/**
		 * Row `i` into view, clear of what is pinned, by the least scrolling. Not the virtualiser's own:
		 * the window's end is the page's, which can be far under the last row.
		 */
		reveal(virt: Virtual, i: number) {
			place();
			virt.getTotalSize(); // brings the rows' places up to date
			const row = virt.measurementsCache[i];
			if (!row) return;
			const [above, below] = pads(el);
			const from = row.start - virt.options.scrollMargin + top - above;
			const to = from + above + row.size + below - innerHeight;
			// A row taller than the room shows its start.
			const y = Math.min(from, Math.max(to, scrollY));
			if (!near(y, scrollY)) scrollTo(0, y);
			seen = scrollY;
		},
		/** A new list: back to its first row, unless what is above the list is on screen. */
		reset() {
			const first = Math.max(0, top - pads(el)[0]);
			if (scrollY > first) scrollTo(0, first);
			seen = scrollY; // else `place` would take the reader back to where they were
		},
		/** After every render: rows that came in above the reader move the page by as much. */
		keep<T>(virt: Virtual, items: T[], keyOf: (item: T, index: number) => string, fresh: boolean) {
			virt.getTotalSize(); // brings the rows' places up to date
			if (items !== shown && anchor && !fresh && seen > top) {
				const i = items.findIndex((item, i) => keyOf(item, i) === anchor!.key);
				const row = virt.measurementsCache[i];
				if (row) place(row.start - virt.options.scrollMargin - anchor.at);
			}
			shown = items;
			const row = virt.getVirtualItems().find((v) => v.end > scrollY && v.index < items.length);
			anchor = row && {
				key: keyOf(items[row.index]!, row.index),
				at: row.start - virt.options.scrollMargin
			};
		},
		/** The height rows show in. */
		height: () => innerHeight - pads(el)[0] - pads(el)[1]
	};
}
export type PageScroll = ReturnType<typeof createPageScroll>;
