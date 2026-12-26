// What the shell fetches right after it mounts, with no interaction: the sign-in handlers, and the
// words for a part of the page that can't load. Those have to be here before they're needed, and
// outside the first load (§10.1).
import { m } from '$lib/paraglide/messages.js';

import '$lib/ui/part/words';
export { installAuthHandlers } from '$lib/features/auth/session.svelte';

let line: HTMLElement | undefined;

/** Under the static header, once: a phone's menu couldn't load, and offline a reload can't help. */
export function headerFailed(header: HTMLElement): void {
	if (line?.isConnected) return;
	line = document.createElement('p');
	line.role = 'alert';
	line.className = 'border-b border-base-300 bg-base-100 px-4 py-2 text-small text-muted-text';
	line.textContent = m.search_query_part_failed();
	header.append(line);
}
