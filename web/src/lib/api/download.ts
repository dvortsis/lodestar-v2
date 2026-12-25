// A download link: the browser fetches the file itself, so the page's value goes along as a
// ticket in the address, asked for on the click.
import { api, isAbort, ApiError } from './client';

/**
 * A download link's `onclick`. A plain click asks for a ticket and downloads with it; a click that
 * opens a tab or a window is the browser's.
 */
export async function ticketed(e: MouseEvent & { currentTarget: HTMLAnchorElement }) {
	if (e.defaultPrevented || e.button || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
	e.preventDefault();
	const link = e.currentTarget;
	const { origin, pathname, search } = new URL(link.href);
	const a = document.createElement('a');
	a.download = link.download;
	let url = pathname + search;
	try {
		url = (await api.post('/download-ticket', { body: { path: url } })).url;
	} catch (x) {
		// Signed out: the shell goes to the sign-in page.
		if (isAbort(x) || (x instanceof ApiError && x.code === 'login_required')) return;
		// The server refused: the plain address, opened as a page, whose answer says what's wrong and
		// leads back. With no answer at all it stays a download, which the browser says failed.
		if (x instanceof ApiError && x.status) {
			a.removeAttribute('download');
			a.rel = 'external';
		}
	}
	a.href = origin + url;
	document.body.append(a);
	a.click();
	a.remove();
}
