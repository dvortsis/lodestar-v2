// Every navigation the auth flows make. Static pages go through resolve(); `next` and the login
// URL carry the user's own path (safeNext's output), which is a URL, not a route id.
import { goto } from '$app/navigation';
import { resolve } from '$app/paths';
import { api } from '$lib/api/client';
import { loginUrl } from './next';

const replace = { replaceState: true };

export const toSetup = () => goto(resolve('/setup'), replace);
export const toLogin = () => goto(resolve('/login'), replace);
export const toWelcome = () => goto(resolve('/welcome'), replace);

/**
 * `next` must come from safeNext: a same-origin path that isn't an auth page. If the router still
 * refuses it, go home rather than leave the page stuck on its form or its load check.
 */
export const toNext = (next: string) =>
	// eslint-disable-next-line svelte/no-navigation-without-resolve
	goto(next, replace).catch(() => goto(resolve('/'), replace));

/**
 * After a sign-in: while the first crawl waits for its question ("Do you use a VPN?"), or for the
 * restart that applies the answer, that page comes first and then goes on to `next`. Asked at each
 * sign-in, never on a page that's only opened. Without an answer from the server, straight on.
 */
export async function afterSignIn(next: string) {
	if (next.startsWith('/welcome')) return toNext(next); // it asks by itself
	const start = await api.get('/crawler/start').catch(() => undefined);
	if (!start?.waiting && !start?.restart_required) return toNext(next);
	// eslint-disable-next-line svelte/no-navigation-without-resolve
	return goto(`${resolve('/welcome')}?next=${encodeURIComponent(next)}`, replace);
}

/** After a 401: the sign-in page, returning to `next` (pushes, so Back leaves the login). */
// eslint-disable-next-line svelte/no-navigation-without-resolve
export const toLoginFrom = (next: string) => goto(loginUrl(next));
