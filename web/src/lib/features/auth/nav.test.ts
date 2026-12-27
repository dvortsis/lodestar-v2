import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const goto = vi.hoisted(() => vi.fn());
vi.mock('$app/navigation', () => ({ goto }));

import { afterSignIn, toNext } from './nav';

beforeEach(() => goto.mockReset());

describe('toNext', () => {
	it('navigates to next, replacing the sign-in entry', async () => {
		goto.mockResolvedValue(undefined);
		await toNext('/search?q=a');
		expect(goto).toHaveBeenCalledExactlyOnceWith('/search?q=a', { replaceState: true });
	});

	it('falls back to / when the router refuses next, so the page is never stranded', async () => {
		goto.mockRejectedValueOnce(new Error('goto: invalid URL')).mockResolvedValue(undefined);
		await expect(toNext('//evil.example')).resolves.toBeUndefined();
		expect(goto).toHaveBeenLastCalledWith('/', { replaceState: true });
	});
});

describe('afterSignIn', () => {
	const start = (body: object, status = 200) =>
		vi.stubGlobal(
			'fetch',
			vi.fn(
				async () =>
					new Response(JSON.stringify(body), {
						status,
						headers: { 'Content-Type': 'application/json' }
					})
			)
		);
	const calm = { waiting: false, restart_required: false, container: false, interfaces: [] };
	afterEach(() => vi.unstubAllGlobals());

	it.each([{ waiting: true }, { restart_required: true }])(
		'asks before going on while the first crawl waits: %o',
		async (over) => {
			goto.mockClear().mockResolvedValue(undefined);
			start({ ...calm, ...over });
			await afterSignIn('/search?q=a');
			expect(goto).toHaveBeenCalledExactlyOnceWith('/welcome?next=%2Fsearch%3Fq%3Da', {
				replaceState: true
			});
		}
	);

	it('goes straight on once it is answered, and when the server does not say', async () => {
		for (const status of [200, 500]) {
			goto.mockClear().mockResolvedValue(undefined);
			start(calm, status);
			await afterSignIn('/search?q=a');
			expect(goto).toHaveBeenCalledExactlyOnceWith('/search?q=a', { replaceState: true });
		}
	});

	it('leaves the asking to the page that asks', async () => {
		goto.mockClear().mockResolvedValue(undefined);
		start({ ...calm, waiting: true });
		await afterSignIn('/welcome');
		expect(goto).toHaveBeenCalledExactlyOnceWith('/welcome', { replaceState: true });
	});
});
