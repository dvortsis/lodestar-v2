// What the Settings navigation loads once it shows: its icons, the scroll to the current screen's item
// and the `/` key. `/` focuses the Settings search box while a Settings page is open (§10.10.3). The key goes
// through the keys registry in a `settings` scope, so it shows in the shortcuts help and never
// shares the key with Search's own `/` (that one is in the `search` scope, which isn't active here).
import { keys } from '$lib/keys';
import { m } from '$lib/paraglide/messages.js';
export { NAV_ICONS } from './nav-icons';
export { checkAvailable } from './availability';

export const SETTINGS_SCOPE = 'settings';

/** Activates the `settings` scope and registers `settings.find`; returns the cleanup. */
export function registerFindKey(box: () => HTMLElement | undefined): () => void {
	const pop = keys.pushScope(SETTINGS_SCOPE);
	const off = keys.register({
		id: 'settings.find',
		title: () => m.settings_find_key(),
		section: () => m.settings_shell_title(),
		keys: ['/'],
		scope: SETTINGS_SCOPE,
		// Only where the box is on screen: below 1024 px it shows on the Overview alone.
		when: () => (box()?.getClientRects().length ?? 0) > 0,
		run: () => box()?.focus()
	});
	return () => {
		off();
		pop();
	};
}

/**
 * Fits the navigation to the window and brings the current screen's item into view in the list's
 * own box. Only that box scrolls: the page stays where it is, and so does the focus. What is above
 * the navigation (the top bar, a banner) comes off its height, now and when it changes, so its last
 * item is on screen at the top of the page too. No item stays half under its group's heading: not at
 * the end, and not where this scrolls to. Returns the cleanup.
 */
export function showCurrent(list?: HTMLElement): (() => void) | undefined {
	const nav = list?.parentElement;
	const frame = nav?.closest('[data-page-frame]');
	if (!list || !nav || !frame) return;
	/** The item half under the heading at the top, and how far the heading's end is into it. */
	const half = () => {
		const { top } = list.getBoundingClientRect();
		const line = [...list.querySelectorAll('h2')]
			.map((h) => h.getBoundingClientRect())
			.findLast((h) => h.top <= top + 1)?.bottom;
		if (line === undefined) return;
		const item = [...list.querySelectorAll('a')]
			.map((a) => a.getBoundingClientRect())
			.find((a) => a.top < line - 1 && a.bottom > line + 1);
		return item && { shown: item.bottom - line, hidden: line - item.top };
	};
	/** A line under a heading while items are beneath it. */
	const over = () => {
		for (const h of list.querySelectorAll('h2'))
			h.toggleAttribute(
				'data-over',
				h.nextElementSibling!.getBoundingClientRect().top < h.getBoundingClientRect().bottom - 1
			);
	};
	/** Room at the end, so that the list's end hides an item or shows it, whole. */
	const end = () => {
		const at = list.scrollTop;
		list.style.paddingBottom = '';
		list.scrollTop = list.scrollHeight;
		const item = half();
		if (item) list.style.paddingBottom = `calc(var(--spacing) + ${item.shown}px)`;
		list.scrollTop = at;
		over();
	};
	let was: number | undefined;
	const place = () => {
		const above = Math.round(nav.parentElement!.getBoundingClientRect().top + scrollY);
		if (above === was) return;
		was = above;
		nav.style.setProperty('--above', `${above}px`);
		const item = list.querySelector('[aria-current="page"]')?.getBoundingClientRect();
		const box = list.getBoundingClientRect();
		if (item && (item.top < box.top || item.bottom > box.bottom))
			list.scrollTop += item.top - box.top - (box.height - item.height) / 2;
		// At the end there is room for this; before it, a little back shows the whole item.
		if (list.scrollTop + list.clientHeight < list.scrollHeight - 1)
			list.scrollTop -= half()?.hidden ?? 0;
	};
	end();
	place();
	list.addEventListener('scroll', over, { passive: true });
	// A banner makes a short page's frame smaller, and a long page longer.
	const observer = new ResizeObserver(() => {
		place();
		end();
	});
	observer.observe(frame);
	observer.observe(document.body);
	observer.observe(list);
	return () => {
		observer.disconnect();
		list.removeEventListener('scroll', over);
	};
}

let arrival: AbortController | undefined;
/**
 * A Settings page opened, by a search result, a link, Back or Forward: goes to the part or field its
 * address names (find.ts `show`). Anything the person does ends it, so a page that loads slowly
 * never takes the focus or the scroll from them. They may have begun before this module loaded: `y`
 * is where the page was scrolled to when it opened, and `first` that the app opened here.
 */
export function arrive(first: boolean, y: number): void {
	arrival?.abort();
	const id = location.hash.slice(1);
	if (!id || scrollY !== y || (first && document.activeElement !== document.body)) return;
	const mine = (arrival = new AbortController());
	const { signal } = mine;
	for (const type of ['keydown', 'pointerdown', 'wheel', 'click', 'input'])
		addEventListener(type, () => mine.abort(), { signal, capture: true, passive: true });
	// In a timeout, because the router resets the focus and the scroll in one for an address with a
	// hash, set just before this.
	setTimeout(() => {
		import('./find').then((find) => find.show(decodeURIComponent(id), signal)).catch(() => {});
	});
}

let panel: Promise<typeof import('./FindPanel.svelte')> | undefined;
/** The results panel, loaded once (the shell asks when the box is first focused). */
export const loadPanel = () =>
	(panel ??= import('./FindPanel.svelte').catch((e: unknown) => {
		panel = undefined; // tried again the next time the box is focused
		throw e;
	}));
