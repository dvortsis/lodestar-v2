// The one session check at boot (X-setup-token-boot, UI review I14): where the first load goes.
import { afterEach, describe, expect, it, vi } from 'vitest';
import { safeNext } from '$lib/features/auth/next';
import { _bootTarget, load } from './+layout';

const answer = (status: number, body: unknown) =>
	vi.fn(async () => new Response(JSON.stringify(body), { status })) as unknown as typeof fetch;
afterEach(() => {
	vi.restoreAllMocks();
	vi.unstubAllGlobals();
});

const status = (logged_in: boolean, setup_required: boolean, notice_required = false) => ({
	logged_in,
	notice_required,
	setup_required
});

describe('_bootTarget', () => {
	it('sends a fresh instance to setup', async () => {
		expect(await _bootTarget(answer(200, status(false, true)), '/search')).toBe('/setup');
	});

	it('sends a signed-out visitor to sign-in, returning to the page and its query', async () => {
		expect(await _bootTarget(answer(200, status(false, false)), '/alerts?x=1')).toBe(
			'/login?next=%2Falerts%3Fx%3D1'
		);
		expect(await _bootTarget(answer(200, status(false, false)), '/')).toBe('/login?next=%2F');
	});

	it('sends a session with the Legal Notice pending to sign-in, which shows it', async () => {
		expect(await _bootTarget(answer(200, status(true, false, true)), '/settings')).toBe(
			'/login?next=%2Fsettings'
		);
	});

	it('lets a signed-in visitor stay', async () => {
		expect(await _bootTarget(answer(200, status(true, false)), '/search')).toBeNull();
	});

	it('asks GET /auth once', async () => {
		const fetch = answer(200, status(true, false));
		await _bootTarget(fetch, '/search');
		const calls = (fetch as unknown as ReturnType<typeof vi.fn>).mock.calls;
		expect(calls).toHaveLength(1);
		expect(calls[0]![0]).toBe('/api/v1/auth');
		expect(calls[0]![1].headers).toEqual({ 'X-Lodestar-Page': 'none' });
	});

	it("sends the page's own value", async () => {
		localStorage.setItem('lodestar.page', 'mine');
		vi.resetModules();
		const fetch = answer(200, status(true, false));
		await (await import('./+layout'))._bootTarget(fetch, '/search');
		localStorage.removeItem('lodestar.page');
		const [call] = (fetch as unknown as ReturnType<typeof vi.fn>).mock.calls;
		expect(call![1].headers).toEqual({ 'X-Lodestar-Page': 'mine' });
	});

	const html = vi.fn(async () => new Response('<html>', { status: 200 }));
	const offline = vi.fn(() => Promise.reject(new TypeError('offline')));
	it.each([
		['an error status', answer(503, {})],
		['a body that is not an auth status', answer(200, { ok: true })],
		[
			'flags that are not booleans',
			answer(200, { logged_in: 0, notice_required: 0, setup_required: 1 })
		],
		['no JSON', html as unknown as typeof fetch],
		['an unreachable server', offline as unknown as typeof fetch]
	])('stays put on %s', async (_, fetch) => {
		expect(await _bootTarget(fetch, '/search')).toBeNull();
	});

	it('gives up on a server that never answers, and stays put', async () => {
		// The deadline is injected: AbortSignal.timeout hands back a signal this test fires, so it
		// checks the 5 s and runs at once, with no wait.
		const deadline = new AbortController();
		const timeout = vi.spyOn(AbortSignal, 'timeout').mockReturnValue(deadline.signal);
		const hang = vi.fn(
			(_: string, init: RequestInit) =>
				new Promise<Response>((_resolve, reject) =>
					init.signal!.addEventListener('abort', () => reject(init.signal!.reason))
				)
		);
		const target = _bootTarget(hang as unknown as typeof fetch, '/search');
		expect(timeout).toHaveBeenCalledWith(5000);
		expect((hang.mock.calls[0]![1] as RequestInit).signal).toBe(deadline.signal);
		deadline.abort(new DOMException('timed out', 'TimeoutError'));
		expect(await target).toBeNull();
	});
});

describe('the anchor on the way back from sign-in', () => {
	const O = 'http://localhost:8080';
	const back = (to: string | null) => safeNext(new URL(to!, O).searchParams.get('next'), O);

	it('keeps the anchor in next, and sign-in returns to it', async () => {
		const next = '/settings/crawler?tab=dht#crawler.intensity';
		const to = await _bootTarget(answer(200, status(false, false)), next);
		expect(to).toBe('/login?next=%2Fsettings%2Fcrawler%3Ftab%3Ddht%23crawler.intensity');
		expect(back(to)).toBe(next);
	});

	it.each([
		'https://evil.example/settings#x',
		'//evil.example/settings#x',
		'/\\evil.example/settings#x',
		'javascript:alert(1)#x'
	])('still refuses a next that leaves this origin: %s', async (next) => {
		// The boot check only encodes what it's given; sign-in is what follows it, and only to a
		// path on this origin.
		const to = await _bootTarget(answer(200, status(false, false)), next);
		expect(back(to)).toBe('/');
	});
});

describe('load', () => {
	it('passes the page, its query and its anchor to sign-in', async () => {
		const replace = vi.fn();
		vi.stubGlobal('location', {
			pathname: '/alerts',
			search: '?x=1',
			hash: '#a-7',
			replace
		});
		void load({ fetch: answer(200, status(false, false)) } as unknown as Parameters<
			typeof load
		>[0]);
		await vi.waitFor(() => expect(replace).toHaveBeenCalledOnce(), { timeout: 10_000 });
		expect(replace).toHaveBeenCalledWith('/login?next=%2Falerts%3Fx%3D1%23a-7');
	});
});
