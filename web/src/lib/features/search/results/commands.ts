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
		})
	];
	return () => offs.forEach((off) => off());
}

/**
 * The page scrolls the rows under the sticky query bar and toolbar, and over the bulk bar
 * (results.css). Their heights are the page's scroll padding, so a row brought into view (the arrows,
 * Tab, the drawer closing) is never under one, and where the toolbar, rail and drawer stick. On the
 * page's frame, not the root: applying a theme clears the root's own properties. Here, with what
 * loads after the first rows: nothing is pinned before the page scrolls.
 */
export function pinBars(panel: HTMLElement): () => void {
	const root = document.documentElement.style;
	const frame = panel.closest<HTMLElement>('[data-page-frame]')?.style;
	const bar = document.querySelector('[data-search-bar]');
	const height = (el: Element | null) =>
		el && getComputedStyle(el).position === 'sticky' ? (el as HTMLElement).offsetHeight : 0;
	let pad = 0;
	/** What has just been pinned covers the focused row, which was in sight: the row is brought in. */
	const uncover = (was: number) => {
		const row = document.activeElement;
		if (!panel.contains(row) || !row?.closest('[data-index]')) return;
		const { top, bottom } = row.getBoundingClientRect();
		// Not scrollIntoView: Chrome 141 leaves a row that is on screen, whatever its scroll margin.
		if (top < pad && bottom > was) scrollBy(0, top - pad);
	};
	const measure = () => {
		const first = height(bar);
		// "Details couldn't load" (routes/search) lies over the toolbar.
		const over = height(document.querySelector('#results > .sticky'));
		const top = first + Math.max(over, height(document.querySelector('.tb')));
		frame?.setProperty('--pin-bar', `${first}px`);
		frame?.setProperty('--pin-top', `${top}px`);
		const bulk = document.querySelector('.bb');
		const under = bulk ? height(bulk) + (parseFloat(getComputedStyle(bulk).bottom) || 0) : 0;
		const was = pad;
		// The restart tray makes the same room at the page's end (RestartBanner), and keeps it.
		const tray = parseFloat(document.body.style.paddingBottom) || 0;
		root.scrollPadding = `${top}px 0 ${Math.max(under, tray)}px`;
		// "N new results" waits under them, over the rows alone: theirs to clear (results.css), or focus
		// going to the drawer or to its own Show would scroll the page.
		const live = height(document.querySelector('.lv-banner'));
		frame?.setProperty('--pin-over', `${live}px`);
		pad = top + live;
		// In the next frame: the list first makes up for the room the banner took above it.
		if (pad > was) requestAnimationFrame(() => uncover(was));
	};
	// The toolbar and the bulk bar come and go inside #results, which resizes with them.
	const observer = new ResizeObserver(measure);
	for (const el of [panel.parentElement, bar]) if (el) observer.observe(el);
	addEventListener('resize', measure); // a short window pins nothing
	return () => {
		observer.disconnect();
		removeEventListener('resize', measure);
		root.scrollPadding = '';
	};
}
