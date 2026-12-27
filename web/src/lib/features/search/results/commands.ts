// The results' keys (§10.16), in the page's `search` scope: j/k move through the torrents (Enter
// opens one: VirtualList's own). `c` and `o` belong to S-detail (`registerDetailCommands`): they act
// on the row this list hands to `setCommandTarget`, so they are not registered here.
import type { keys as Keys } from '$lib/keys';
import { m } from '$lib/paraglide/messages.js';
import { SEARCH_SCOPE } from '../query/commands';

export function registerResultsCommands(
	keys: typeof Keys,
	move: { next: () => void; previous: () => void; select: () => void }
): () => void {
	const offs = [
		keys.register({
			id: 'results.next',
			title: () => m.search_results_next(),
			section: () => m.search_page_title(),
			scope: SEARCH_SCOPE,
			run: move.next
		}),
		keys.register({
			id: 'results.previous',
			title: () => m.search_results_previous(),
			section: () => m.search_page_title(),
			scope: SEARCH_SCOPE,
			run: move.previous
		}),
		// `x` selects the active row (S-search-5; the default key is `results.select`).
		keys.register({
			id: 'results.select',
			title: () => m.search_bulk_mode(),
			section: () => m.search_page_title(),
			scope: SEARCH_SCOPE,
			run: move.select
		}),
		keys.register({
			id: 'results.details',
			title: () => m.look_details(),
			section: () => m.search_page_title(),
			scope: SEARCH_SCOPE,
			keys: ['i'],
			run: () => void dispatchEvent(new Event('look-details'))
		})
	];
	return () => offs.forEach((off) => off());
}

/**
 * The page scrolls the rows under the sticky query bar and toolbar, and over the bulk bar
 * (results.css). What they cover is the results' own scroll margin, so a row brought into view (the
 * arrows, Tab, the drawer closing) is never under one, and where the toolbar, rail and drawer stick.
 * Not the page's scroll padding: the browser would then scroll the page for focus or typing in the
 * bars themselves. On the page's frame, not the root: applying a theme clears the root's own
 * properties. Here, with what loads after the first rows: nothing is pinned before the page scrolls.
 */
export function pinBars(panel: HTMLElement) {
	const frame = panel.closest<HTMLElement>('[data-page-frame]')?.style;
	const header = document.querySelector('.top-bar');
	const bar = document.querySelector('.page-bar[data-fixed]');
	const results = panel.parentElement!;
	/** Around the results and the filters, whose button is above the rows on a narrow window. */
	const page = results.parentElement!;
	const height = (el: Element | null) =>
		el && getComputedStyle(el).position === 'sticky' ? (el as HTMLElement).offsetHeight : 0;
	let above = 0;
	let below = 0;
	/**
	 * Scrolls what has focus in the results, or their toolbar, out from under what is pinned. By
	 * itself: Chrome 141's scrolling leaves what is on screen, whatever its margin. When something
	 * has just been pinned, `was` is where the bars ended: only what was in sight below that moves,
	 * and nothing taller than the room, such as the results as a whole (after "N hidden · Show").
	 */
	const clear = (was?: number) => {
		const el = document.activeElement!;
		// Not what is pinned itself. The toolbar is on wide windows, and under the query bar on others.
		if (
			!el.closest('#results, #search-rail') ||
			height(el.closest('.tb, .lv-banner, .bb, .sticky, #search-rail'))
		)
			return;
		const { top, bottom } = el.getBoundingClientRect();
		if (bottom <= (was ?? 0) || top >= innerHeight) return;
		if (was !== undefined && bottom - top > innerHeight - above - below) return;
		const up = top - above;
		const by = up < 0 ? up : Math.min(up, Math.max(0, bottom - innerHeight + below));
		if (by) scrollBy(0, by);
	};
	const measure = () => {
		const first = height(header) + height(bar);
		// "Details couldn't load" (routes/search) lies over the toolbar.
		const over = height(document.querySelector('#results > .sticky'));
		const top = first + Math.max(over, height(document.querySelector('.tb')));
		const bulk = document.querySelector('.bb');
		const [was, under] = [above, below];
		// "N new results" waits under them, over the rows alone.
		above = top + height(document.querySelector('.lv-banner'));
		below = bulk ? height(bulk) + (parseFloat(getComputedStyle(bulk).bottom) || 0) : 0;
		frame?.setProperty('--pin-bar', `${first}px`);
		frame?.setProperty('--pin-top', `${top}px`);
		frame?.setProperty('--clear-top', `${above}px`);
		frame?.setProperty('--clear-bottom', `${below}px`);
		// In the next frame: the list first makes up for the room the banner took above it.
		// The bulk bar comes for the row just selected. For the keyboard alone, as `focused` below.
		const covers = below > under && document.activeElement?.matches(':focus-visible');
		if (above > was || covers) requestAnimationFrame(() => clear(was));
	};
	// The keyboard's focus alone: a press must not move what it is on before it ends.
	const focused = (e: FocusEvent) => {
		if ((e.target as Element).matches(':focus-visible')) requestAnimationFrame(() => clear());
	};
	// The toolbar and the bulk bar come and go inside #results, which resizes with them.
	const observer = new ResizeObserver(measure);
	for (const el of [results, header, bar]) if (el) observer.observe(el);
	addEventListener('resize', measure); // a short window pins nothing
	page.addEventListener('focusin', focused);
	return {
		clear,
		stop() {
			observer.disconnect();
			removeEventListener('resize', measure);
			page.removeEventListener('focusin', focused);
		}
	};
}
