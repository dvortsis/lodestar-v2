// The first-run setup token (architecture §12, §16 M2): 16 hex digits the server prints to its
// log grouped as XXXX-XXXX-XXXX-XXXX. People copy it out of a terminal, the Unraid log window or
// a log file, so the parser accepts whatever comes along with it and returns the canonical form
// the server compares against (it only trims and upper-cases).
import { ApiError } from '$lib/api/client';
import type { components } from '$lib/api/schema';

export const TOKEN_HINT = 'XXXX-XXXX-XXXX-XXXX';

const HEX = /^[0-9A-F]{16}$/;
/** Separators people (or terminals, or IMEs) put between the groups: spaces, dashes, dots. */
const SEPARATORS = /[\s\-‐-―−ー_.·]+/g;
/** Four groups of four inside surrounding text, e.g. a whole log line. */
const GROUPED =
	/(?<![0-9A-Z])([0-9A-F]{4})[-‐-―− ]([0-9A-F]{4})[-‐-―− ]([0-9A-F]{4})[-‐-―− ]([0-9A-F]{4})(?![0-9A-Z])/g;

const group = (hex: string) => hex.match(/.{4}/g)!.join('-');

/**
 * The canonical `XXXX-XXXX-XXXX-XXXX` token in `input`, or null when there is none or more than
 * one. Accepts any case, full-width characters, quotes, surrounding whitespace, any separators
 * between the groups (or none), and a pasted log line that contains the token.
 */
export function parseToken(input: string): string | null {
	// NFKC folds full-width digits and letters (a CJK input method) to ASCII.
	const text = input.normalize('NFKC').toUpperCase();
	const bare = text.replace(/["'`“”‘’「」]/g, '').replace(SEPARATORS, '');
	if (HEX.test(bare)) return group(bare);
	const found = new Set([...text.matchAll(GROUPED)].map((m) => m.slice(1, 5).join('-')));
	return found.size === 1 ? [...found][0]! : null;
}

type TokenCheck = components['schemas']['SetupTokenRequest'];

/**
 * Asks the server whether `token` is the pending setup token (`POST /setup/token`), so the setup
 * form can say a wrong one is wrong on Continue, before it asks for a password. Resolves when it
 * is; otherwise throws the `ApiError` (`bad_token`, `setup_done`, a 429 with its wait, `network`)
 * that `classify` reads. The server takes one of setup's own attempts per check.
 *
 * A plain `fetch`, not `api.post`: the client counts any success as proof of a live session
 * (`sessionOk`), which a right token is not.
 */
export async function checkSetupToken(token: string): Promise<void> {
	const body: TokenCheck = { token };
	let res: Response;
	try {
		res = await fetch('/api/v1/setup/token', {
			method: 'POST',
			headers: { Accept: 'application/json', 'Content-Type': 'application/json' },
			body: JSON.stringify(body),
			credentials: 'same-origin'
		});
	} catch {
		throw new ApiError(0, 'network', 'network error');
	}
	if (res.ok) return;
	// Only the code and the wait are read (`classify`), never the server's text. Not the client's
	// `errorFromResponse`: importing it here would grow the client chunk's exports on every page.
	const reply: { error?: { code?: unknown } } | null = await res.json().catch(() => null);
	const code = reply?.error?.code;
	// `Retry-After` read as a number of seconds: this server only ever writes whole seconds
	// (`limit::retry_after`), and its auth 429 sends none today (crates/api/src/auth/http.rs
	// `auth_error`), so the form waits its default 12 s. An HTTP-date, which only a proxy would
	// send, isn't a number, so it reads as no wait, with the same default. The client's
	// `parseRetryAfter` reads dates, but importing it adds an export to the shared client chunk on
	// every first load (§10.1), for a form nothing here sends.
	const wait = Number(res.headers.get('Retry-After'));
	throw new ApiError(res.status, typeof code == 'string' ? code : `http_${res.status}`, '', {
		retryAfter: wait > 0 ? wait : undefined
	});
}
