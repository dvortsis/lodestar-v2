// One sign-in for the whole `fixture` project. The server rate-limits logins (a burst of 5 per
// address, then one every 12 s) and the limiter is left as it is, so the specs share the session
// this global setup stores under test-results/ (gitignored) instead of each logging in.
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { request, type BrowserContext } from '@playwright/test';

/** Where the signed-in storage state is written; a path a spec can pass as `storageState`. */
// Absolute, next to the config, so it does not depend on the working folder (Playwright clears
// test-results before the global setup runs, so a stale session is never reused).
export const FIXTURE_STATE = fileURLToPath(
	new URL('../../test-results/.auth/fixture.json', import.meta.url)
);

/** Puts the stored session on a context a spec made itself: its cookies and the page's own value. */
export async function fixtureSignIn(context: BrowserContext) {
	const state = JSON.parse(readFileSync(FIXTURE_STATE, 'utf8')) as Awaited<
		ReturnType<BrowserContext['storageState']>
	>;
	await context.addCookies(state.cookies);
	await context.addInitScript(
		(origins) => {
			const mine = origins.find((o) => o.origin === location.origin);
			// Only what isn't there: a later sign-in in the page wins.
			for (const { name, value } of mine?.localStorage ?? [])
				if (localStorage.getItem(name) === null) localStorage.setItem(name, value);
		},
		state.origins.map(({ origin, localStorage }) => ({ origin, localStorage }))
	);
}

/** The stored session's header, for a request a spec sends itself (`page.request` adds only cookies). */
export function fixtureHeaders(): Record<string, string> {
	const { origins } = JSON.parse(readFileSync(FIXTURE_STATE, 'utf8')) as Awaited<
		ReturnType<BrowserContext['storageState']>
	>;
	const kept = origins.flatMap((o) => o.localStorage).find((i) => i.name === 'lodestar.page');
	return { 'X-Lodestar-Page': kept?.value ?? 'none' };
}

export default async function globalSetup() {
	const url = process.env.E2E_FIXTURE_URL;
	const password = process.env.E2E_FIXTURE_PASSWORD ?? process.env.LODESTAR_FIXTURE_PASSWORD;
	// No server named: the specs skip themselves, as they always have.
	if (!url) return;
	if (!password)
		throw new Error(
			'E2E_FIXTURE_URL is set but not E2E_FIXTURE_PASSWORD (or LODESTAR_FIXTURE_PASSWORD): the fixture project cannot sign in'
		);
	const api = await request.newContext({ baseURL: url });
	try {
		// Wait for the server (a condition, not a fixed time): up to 60 s.
		const deadline = Date.now() + 60_000;
		for (;;) {
			const ok = await api
				.get('/healthz')
				.then((r) => r.ok())
				.catch(() => false);
			if (ok) break;
			if (Date.now() > deadline) throw new Error(`fixture server at ${url} not healthy in 60 s`);
			await new Promise((r) => setTimeout(r, 500));
		}
		const res = await api.post('/api/v1/login', { data: { password } });
		if (!res.ok())
			throw new Error(
				`fixture sign-in failed: HTTP ${res.status()} from ${url}/api/v1/login (wrong E2E_FIXTURE_PASSWORD, or the login limiter is still cooling down)`
			);
		mkdirSync(dirname(FIXTURE_STATE), { recursive: true });
		// The page's own value goes where the page keeps it.
		const { page_value: value } = (await res.json()) as { page_value?: string };
		const state = await api.storageState();
		if (value)
			state.origins.push({
				origin: new URL(url).origin,
				localStorage: [{ name: 'lodestar.page', value }]
			});
		writeFileSync(FIXTURE_STATE, JSON.stringify(state), { mode: 0o600 });
	} finally {
		await api.dispose();
	}
}
