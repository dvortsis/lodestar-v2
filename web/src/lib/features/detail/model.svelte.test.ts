import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ApiError } from '$lib/api/client';
import { HASH, searchHit, torrentDetail } from './fixtures';
import { cacheDetail, cacheHit, cachedDetail, cachedHit, clearDetailCaches } from './cache';

const get = vi.hoisted(() => vi.fn());
const post = vi.hoisted(() => vi.fn());
vi.mock('$lib/api/client', async (original) => ({
	...(await original<typeof import('$lib/api/client')>()),
	api: { get, post }
}));
vi.mock('./visibility', () => ({ watchDetailVisibility: vi.fn() }));
const { DetailModel } = await import('./model.svelte');
const { prefetchDetail } = await import('./prefetch');
const flush = async () => {
	for (let i = 0; i < 20; i++) await Promise.resolve();
};
let model: InstanceType<typeof DetailModel>;
beforeEach(() => {
	clearDetailCaches(false);
	get.mockReset();
	post.mockReset().mockResolvedValue(undefined);
	model = new DetailModel();
});
afterEach(() => model.destroy());

describe('detail visibility', () => {
	it('revalidates on close/reopen and withholds both caches until success', async () => {
		cacheHit(HASH, searchHit());
		cacheDetail(HASH, torrentDetail());
		let finish!: (value: unknown) => void;
		get.mockImplementation(
			() =>
				new Promise((resolve) => {
					finish = resolve;
				})
		);
		model.load(HASH);
		expect(model.title).toBe('');
		expect(model.hit).toBeNull();
		expect(model.detail).toBeNull();
		finish(torrentDetail());
		await flush();
		expect(model.title).toBe('Show');
		model.destroy();
		model.load(HASH);
		expect(get).toHaveBeenCalledTimes(2);
		expect(model.title).toBe('');
		finish(torrentDetail());
		await flush();
		expect(model.title).toBe('Show');
	});

	it.each([401, 403, 404, 503, 0])(
		'withholds and purges caches on failed revalidation (%s)',
		async (status) => {
			cacheHit(HASH, searchHit());
			cacheDetail(HASH, torrentDetail());
			get.mockRejectedValue(new ApiError(status, 'unavailable', 'Unavailable'));
			model.load(HASH);
			await flush();
			expect(model.status).toBe('error');
			expect(model.title).toBe('');
			expect(cachedHit(HASH)).toBeUndefined();
			expect(cachedDetail(HASH)).toBeUndefined();
			expect(get).toHaveBeenCalledTimes(1);
		}
	);

	it('clears a mounted detail immediately and revalidates after visibility invalidation', async () => {
		cacheHit(HASH, searchHit());
		get.mockResolvedValue(torrentDetail());
		model.load(HASH);
		await flush();
		expect(model.title).toBe('Show');
		get.mockRejectedValue(new ApiError(404, 'adult_hidden', 'Hidden'));
		clearDetailCaches();
		expect(model.title).toBe('');
		expect(model.detail).toBeNull();
		await flush();
		expect(model.status).toBe('error');
	});

	it('drops a delayed hit response after invalidation even if abort loses the race', async () => {
		let finish!: (value: unknown) => void;
		let signal!: AbortSignal;
		get.mockImplementation((path: string, options: { signal: AbortSignal }) => {
			if (path === '/torrents/{hash}') return Promise.resolve(torrentDetail());
			signal = options.signal;
			return new Promise((resolve) => {
				finish = resolve;
			});
		});
		model.load(HASH);
		await flush();
		clearDetailCaches(false);
		expect(signal.aborted).toBe(true);
		finish({ hits: [searchHit()] });
		await flush();
		expect(model.title).toBe('');
		expect(cachedHit(HASH)).toBeUndefined();
		expect(cachedDetail(HASH)).toBeUndefined();
	});

	it.each(['invalidate', 'close'] as const)('drops a delayed detail after %s', async (action) => {
		let finish!: (value: unknown) => void;
		let signal!: AbortSignal;
		get.mockImplementation((_path: string, options: { signal: AbortSignal }) => {
			signal = options.signal;
			return new Promise((resolve) => {
				finish = resolve;
			});
		});
		model.load(HASH);
		if (action === 'close') model.destroy();
		else clearDetailCaches(false);
		expect(signal.aborted).toBe(true);
		finish(torrentDetail());
		await flush();
		expect(model.title).toBe('');
		expect(cachedDetail(HASH)).toBeUndefined();
	});
});

describe('hover prefetch', () => {
	const detailCalls = () => get.mock.calls.filter((c) => c[0] === '/torrents/{hash}').length;

	beforeEach(() => vi.useFakeTimers());
	afterEach(() => vi.useRealTimers());

	it('hover then open is one request, shown once it succeeded', async () => {
		cacheHit(HASH, searchHit());
		get.mockResolvedValue(torrentDetail());
		prefetchDetail(HASH);
		await vi.advanceTimersByTimeAsync(150);
		model.load(HASH);
		await flush();
		expect(detailCalls()).toBe(1);
		expect(model.status).toBe('ready');
		expect(model.title).toBe('Show');
	});

	it('opening while the hover request is in flight adopts it', async () => {
		cacheHit(HASH, searchHit());
		let finish!: (value: unknown) => void;
		get.mockImplementation(() => new Promise((resolve) => (finish = resolve)));
		prefetchDetail(HASH);
		await vi.advanceTimersByTimeAsync(150);
		model.load(HASH);
		expect(model.title).toBe('');
		finish(torrentDetail());
		await flush();
		expect(detailCalls()).toBe(1);
		expect(model.title).toBe('Show');
	});

	it('a visibility toggle between hover and open forces a fresh request', async () => {
		cacheHit(HASH, searchHit());
		get.mockResolvedValue(torrentDetail());
		prefetchDetail(HASH);
		await vi.advanceTimersByTimeAsync(150);
		await flush();
		clearDetailCaches(false);
		cacheHit(HASH, searchHit());
		let finish!: (value: unknown) => void;
		get.mockImplementation(() => new Promise((resolve) => (finish = resolve)));
		model.load(HASH);
		await flush();
		expect(detailCalls()).toBe(2);
		expect(model.detail).toBeNull();
		expect(model.title).toBe('');
		finish(torrentDetail());
		await flush();
		expect(model.title).toBe('Show');
	});
});

describe('telling the server a torrent was opened', () => {
	const loads = () => get.mock.calls.filter(([path]) => path === '/torrents/{hash}').length;
	const hashOf = (n: number) => n.toString(16).padStart(40, '0');

	it('says nothing for twenty rows the pointer rests on, and so once for the one opened', async () => {
		vi.useFakeTimers();
		get.mockResolvedValue(torrentDetail());
		for (let n = 1; n <= 20; n++) {
			prefetchDetail(hashOf(n));
			await vi.advanceTimersByTimeAsync(200);
		}
		vi.useRealTimers();
		expect(loads()).toBe(20);
		expect(post).not.toHaveBeenCalled();
		model.load(hashOf(20));
		// At once, not after the detail.
		expect(post.mock.calls).toEqual([['/torrents/{hash}/opened', { path: { hash: hashOf(20) } }]]);
		await flush();
		expect(loads()).toBe(20);
		model.retry();
		await flush();
		expect(post).toHaveBeenCalledTimes(1);
		model.destroy();
		model.load(hashOf(20));
		await flush();
		expect(post).toHaveBeenCalledTimes(2);
	});

	it('says so again on Retry while the torrent has not come up', async () => {
		// Neither request got through, or the server found the torrent hidden.
		get.mockRejectedValue(new ApiError(503, 'unavailable', 'Unavailable'));
		post.mockRejectedValue(new ApiError(503, 'unavailable', 'Unavailable'));
		model.load(HASH);
		await flush();
		expect(model.status).toBe('error');
		expect(post).toHaveBeenCalledTimes(1);
		get.mockResolvedValue(torrentDetail());
		model.retry();
		await flush();
		expect(model.status).toBe('ready');
		expect(post).toHaveBeenCalledTimes(2);
		// It has come up: reloading it is the same opening, also after a later error.
		clearDetailCaches();
		await flush();
		get.mockRejectedValue(new ApiError(503, 'unavailable', 'Unavailable'));
		clearDetailCaches();
		await flush();
		expect(model.status).toBe('error');
		model.retry();
		await flush();
		expect(post).toHaveBeenCalledTimes(2);
	});

	it('says so again when a hidden torrent becomes visible while it is open', async () => {
		get.mockRejectedValue(new ApiError(404, 'adult_hidden', 'Hidden'));
		model.load(HASH);
		await flush();
		expect(model.status).toBe('error');
		expect(post).toHaveBeenCalledTimes(1);
		get.mockResolvedValue(torrentDetail());
		clearDetailCaches();
		await flush();
		expect(model.status).toBe('ready');
		expect(post).toHaveBeenCalledTimes(2);
	});

	it('says so for each torrent the drawer moves to', async () => {
		get.mockResolvedValue(torrentDetail());
		model.load(hashOf(1));
		await flush();
		model.load(hashOf(2));
		await flush();
		model.load(hashOf(1));
		await flush();
		expect(post).toHaveBeenCalledTimes(3);
	});

	it('shows no failure and does not ask again', async () => {
		get.mockResolvedValue(torrentDetail());
		post.mockRejectedValue(new ApiError(503, 'unavailable', 'Unavailable'));
		model.load(HASH);
		await flush();
		expect(post).toHaveBeenCalledTimes(1);
		expect(model.status).toBe('ready');
	});
});
