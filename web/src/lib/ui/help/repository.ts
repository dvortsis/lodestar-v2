// The build's repository, for the links from /help into the full guide on GitHub. It comes from
// GET /system, the server's own address, and the links open only when the user follows them (§1.2.3).
// Null when the request fails or the build names no plain https repository: help then shows text only.
import { api, isAbort } from '$lib/api/client';

/**
 * `https://host/owner/repo` when `repository` is a plain https URL, else null. The same rule as
 * About's `repoBase`, kept here so About's first view doesn't gain a shared chunk (size budget).
 */
function repoBase(repository: string | null | undefined): string | null {
	const raw = (repository ?? '')
		.trim()
		.replace(/\/+$/, '')
		.replace(/\.git$/, '');
	try {
		const url = new URL(raw);
		return url.protocol === 'https:' && !url.username && !url.search && !url.hash ? raw : null;
	} catch {
		return null;
	}
}

export async function loadRepository(): Promise<string | null> {
	try {
		return repoBase((await api.get('/system')).repository);
	} catch (e) {
		if (isAbort(e)) throw e;
		return null;
	}
}

/** A file (and `#section`) of the guide on the repository's default branch. */
export const guideUrl = (repo: string, guide: string): string =>
	`${repo}/blob/main/docs/user/${guide}`;
