import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
	api,
	keepPage,
	onLoginRequired,
	onSessionOk,
	PAGE_WAIT_MS as WAIT_MS,
	pageFetch,
	pageValue
} from './client';

const KEY = 'lodestar.page';
const signedOut = (code = 'login_required') =>
	Response.json({ error: { code, message: '' } }, { status: 401 });

/** Each request's page value, answered in turn; a function runs when its request is out. */
function server(...answers: (() => Response | Promise<Response>)[]) {
	const sent: { url: string; page: string }[] = [];
	const fetch = vi.fn(async (url: string, init: { headers: Record<string, string> }) => {
		sent.push({ url, page: init.headers['X-Lodestar-Page']! });
		return answers[sent.length - 1]!();
	});
	vi.stubGlobal('fetch', fetch);
	return sent;
}

/** Another tab's write. */
const otherTab = (value: string) => localStorage.setItem(KEY, value);

beforeEach(() => keepPage(''));
afterEach(() => {
	vi.unstubAllGlobals();
	vi.restoreAllMocks();
	vi.useRealTimers();
	onLoginRequired(undefined);
});

describe('the value', () => {
	it('is kept by every request that signs in, before anything else is sent', async () => {
		const paths = ['/login', '/setup', '/password', '/sessions/revoke-others'] as const;
		for (const [i, path] of paths.entries()) {
			const sent = server(
				() => Response.json({ ok: true, page_value: `v${i}` }),
				() => Response.json({})
			);
			let next: Promise<unknown> | undefined;
			const off = onSessionOk(() => {
				off();
				next = api.get('/stats');
			});
			await api.post(path, { body: {} as never });
			expect(localStorage.getItem(KEY)).toBe(`v${i}`);
			expect(sent[1]?.page).toBe(`v${i}`);
			await next;
		}
	});

	it('goes with every request, and "none" says there is none', async () => {
		const sent = server(
			() => Response.json({}),
			() => Response.json({}),
			() => Response.json({ ok: true })
		);
		await api.get('/stats');
		localStorage.setItem(KEY, 'theirs'); // another tab signed in
		await api.get('/stats');
		await api.post('/logout', { body: {} });
		expect(sent.map((s) => s.page)).toEqual(['none', 'theirs', 'theirs']);
		expect(localStorage.getItem(KEY)).toBe('');
	});

	it('stays in memory when storage is blocked', () => {
		const blocked = () => {
			throw new DOMException('blocked', 'SecurityError');
		};
		vi.stubGlobal('localStorage', { getItem: blocked, setItem: blocked, removeItem: blocked });
		keepPage('mine');
		expect(pageValue()).toBe('mine');
		keepPage('');
		expect(pageValue()).toBe('');
	});
});

describe('storage that is full', () => {
	const full = () =>
		vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
			throw new DOMException('full', 'QuotaExceededError');
		});

	it("doesn't leave an older value in the new one's place", () => {
		keepPage('old');
		full();
		keepPage('new');
		expect(pageValue()).toBe('new');
	});

	it('still follows a value another tab stores later', () => {
		const setItem = full();
		keepPage('mine');
		setItem.mockRestore();
		otherTab('theirs');
		expect(pageValue()).toBe('theirs');
	});
});

describe('a 401', () => {
	it('is sent once more when another tab signed in meanwhile', async () => {
		keepPage('old');
		const sent = server(
			() => {
				otherTab('new');
				return signedOut();
			},
			() => Response.json({ n: 1 })
		);
		expect(await (await pageFetch('/x')).json()).toEqual({ n: 1 });
		expect(sent.map((s) => s.page)).toEqual(['old', 'new']);
	});

	it('is sent only once more', async () => {
		keepPage('old');
		const sent = server(
			() => {
				otherTab('new');
				return signedOut();
			},
			() => signedOut()
		);
		expect((await pageFetch('/x')).status).toBe(401);
		expect(sent).toHaveLength(2);
	});

	it("waits for the answer to this tab's own password change", async () => {
		keepPage('old');
		let answer!: (r: Response) => void;
		const sent = server(
			() => new Promise((resolve) => (answer = resolve)),
			() => signedOut(),
			() => Response.json({ n: 1 })
		);
		const change = api.post('/password', { body: { old: 'a', new: 'b' } as never });
		const other = pageFetch('/x');
		await vi.waitFor(() => expect(sent).toHaveLength(2), { timeout: 10_000 });
		answer(Response.json({ ok: true, page_value: 'new' }));
		await change;
		expect((await other).status).toBe(200);
		expect(sent.map((s) => s.page)).toEqual(['old', 'old', 'new']);
	});

	it("isn't sent again once it was dropped", async () => {
		keepPage('old');
		const drop = new AbortController();
		const sent = server(() => {
			otherTab('new');
			drop.abort();
			return signedOut();
		});
		expect((await pageFetch('/x', { signal: drop.signal })).status).toBe(401);
		expect(sent).toHaveLength(1);
	});

	it('stands after a second with no change, and the sign-in page opens', async () => {
		vi.useFakeTimers();
		keepPage('old');
		const login = vi.fn();
		onLoginRequired(login);
		const sent = server(() => signedOut());
		const asked = expect(api.get('/stats')).rejects.toMatchObject({ code: 'login_required' });
		await vi.advanceTimersByTimeAsync(WAIT_MS / 2);
		expect(login).not.toHaveBeenCalled();
		await vi.advanceTimersByTimeAsync(WAIT_MS);
		await asked;
		expect(login).toHaveBeenCalledOnce();
		expect(sent).toHaveLength(1);
	});

	it('stands at once with no value kept, a value forgotten meanwhile, or another code', async () => {
		let sent = server(() => signedOut());
		expect((await pageFetch('/x')).status).toBe(401);
		expect(sent).toHaveLength(1);

		keepPage('old');
		sent = server(() => {
			keepPage(''); // signed out in another tab
			return signedOut();
		});
		expect((await pageFetch('/x')).status).toBe(401);
		expect(sent).toHaveLength(1);

		keepPage('old');
		sent = server(() => {
			otherTab('new');
			return signedOut('bad_password');
		});
		const res = await pageFetch('/x');
		expect((await res.json()).error.code).toBe('bad_password');
		expect(sent).toHaveLength(1);
	});
});
