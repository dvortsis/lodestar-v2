// What the shell fetches right after it mounts, with no interaction: the sign-in handlers, and what
// to do when a part of the page, or the shell's own, can't load. Those have to be here before
// they're needed, and outside the first load (§10.1).
import { m } from '$lib/paraglide/messages.js';
import { toasts } from '$lib/ui/feedback/toasts.svelte';
import { first } from '$lib/ui/part/Missing.svelte';
import '$lib/ui/part/words';
import { serverAnswers } from './reach';

export { installAuthHandlers } from '$lib/features/auth/session.svelte';

/** The static bar's menu picture, on screen where the links have no room (app.css, `top-bar`). */
const MENU = '#boot-header .x-large\\:hidden';

/** Pressed while the full header was still on its way: it answers once that has failed. */
let pressed = false;
let reload = () => void (pressed = true);
addEventListener('click', (e) => {
	if (e.target instanceof Element && e.target.closest(MENU)) reload();
});

let box: HTMLElement | undefined;
/**
 * The line under the header, in place of an earlier one, so that it's read again. In a `top-bar` of
 * its own, so that a line `x-large:hidden` shows exactly where the menu does.
 */
function show(boxClass: string, lineClass: string, alert: boolean): void {
	box?.remove();
	box = document.createElement('div');
	box.className = `top-bar ${boxClass}`;
	const line = document.createElement('p');
	if (alert) line.role = 'alert';
	line.className = `border-b border-base-300 bg-base-100 px-4 py-2 text-small text-muted-text ${lineClass}`;
	line.dataset.testid = 'shell-missing';
	line.textContent = m.search_query_part_failed();
	box.append(line);
	document.getElementById('main')?.prepend(box);
}

let watching = false;
/** Toasts can't show: an error's goes unseen, so the line says that something didn't load. */
export function noToaster(): void {
	if (watching) return;
	watching = true;
	let seen = 0;
	$effect.root(() => {
		$effect(() => {
			const last = toasts.items.findLast((t) => t.kind === 'error')?.id ?? 0;
			// On screen wherever the page is scrolled to: it answers a press.
			if (last > seen) show('sticky top-0 z-10', '', true);
			seen = Math.max(seen, last);
		});
	});
}

/**
 * The full header couldn't load. The static bar stays, with its links; where they have no room
 * they're behind a menu that is only a picture, so the line shows there. A press on that picture reloads the page if
 * the server answers: a reload without one loses the page, and `navigator.onLine` can't tell.
 * `asked`: such a press was what asked for the header.
 */
export function headerFailed(asked: boolean): void {
	const menu = document.querySelector<HTMLElement>(MENU);
	if (menu) show('', 'x-large:hidden', menu.offsetParent !== null && first());
	noToaster();
	reload = () => void serverAnswers().then((up) => up && location.reload());
	if (asked || pressed) reload();
}
