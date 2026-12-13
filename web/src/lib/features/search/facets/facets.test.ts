import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ApiError } from '$lib/api/client';
import type { Ast } from '$lib/state/search.svelte';
import { response, term } from './fixtures';

const post = vi.hoisted(() => vi.fn());
vi.mock('$lib/api/client', async (original) => ({
	...(await original<typeof import('$lib/api/client')>()),
	api: { post }
}));

const { createFacets } = await import('./facets.svelte');
const { groupText, resetGroupLabels } = await import('../query/group-labels.svelte');

const word = (w: string) => ({ op: 'word', field: 'any', word: w }) as unknown as Ast;
const query = (w = 'lantern', over = {}) => ({
	ast: word(w),
	sort: 'relevance',
	hidden: false,
	lease: 'L1',
	...over
});
function deferred<T>() {
	let resolve!: (v: T) => void;
	const promise = new Promise<T>((res) => (resolve = res));
	return { promise, resolve };
}

beforeEach(() => post.mockReset());

describe('the facets store', () => {
	it('counts explicit match-all browsing on the results lease, then clears on reset', async () => {
		post.mockResolvedValue(response());
		const f = createFacets();
		const q = { ...query(), ast: { op: 'all' } as Ast, browse: true };
		await f.load(q);
		expect(post.mock.calls[0]![1].body).toMatchObject({ ast: { op: 'all' }, lease: 'L1' });
		expect(post.mock.calls[0]![1].body).not.toHaveProperty('browse');
		expect(f.data).not.toBeNull();
		await f.load({ ...q, browse: false });
		expect(f.data).toBeNull();
		expect(post).toHaveBeenCalledTimes(1);
	});

	it('posts the results’ query with their lease and the limits', async () => {
		post.mockResolvedValue(response());
		const f = createFacets();
		await f.load(query('lantern', { limits: { ext: 100 } }));
		const [path, opts] = post.mock.calls[0]!;
		expect(path).toBe('/facets');
		expect(opts.body).toMatchObject({
			ast: word('lantern'),
			q: null,
			sort: 'relevance',
			hidden: false,
			lease: 'L1',
			limits: { ext: 100 }
		});
		expect(f.data?.total).toBe(1284);
	});

	it('asks nothing for an empty query, and forgets the counts', async () => {
		post.mockResolvedValue(response());
		const f = createFacets();
		await f.load(query());
		await f.load({ ...query(), ast: null });
		expect(f.data).toBeNull();
		expect(post).toHaveBeenCalledTimes(1);
	});

	it('keeps the last counts while a newer request is out, and lets the latest win', async () => {
		const f = createFacets();
		post.mockResolvedValueOnce(response({ total: 1 }));
		await f.load(query('a'));
		const older = deferred();
		const newer = deferred();
		post.mockReturnValueOnce(older.promise).mockReturnValueOnce(newer.promise);
		const p1 = f.load(query('b'));
		expect(f.loading).toBe(true);
		expect(f.data?.total).toBe(1);
		const p2 = f.load(query('c'));
		newer.resolve(response({ total: 3 }));
		await p2;
		older.resolve(response({ total: 2 }));
		await p1;
		expect(f.data?.total).toBe(3);
		expect(f.loading).toBe(false);
	});

	it('never sends the same request twice; Retry does', async () => {
		const f = createFacets();
		post.mockRejectedValueOnce(new ApiError(503, 'unavailable', 'down'));
		await f.load(query());
		await f.load(query());
		expect(post).toHaveBeenCalledTimes(1);
		expect(f.error?.code).toBe('unavailable');
		post.mockResolvedValueOnce(response());
		await f.retry();
		expect(post).toHaveBeenCalledTimes(2);
		expect(f.error).toBeNull();
		await f.load(query());
		expect(post).toHaveBeenCalledTimes(2);
		await f.load(query('lantern', { lease: 'L2' })); // a new snapshot: counted again
		expect(post).toHaveBeenCalledTimes(3);
	});
});

describe('a pattern search refused because pattern searches are off (X-facets-regex-off-settle)', () => {
	const off = () => new ApiError(400, 'query_syntax', 'Anything.', { reason: 'regex_off' });

	it('is not settled: the next request for the same query runs again', async () => {
		const f = createFacets();
		post.mockRejectedValueOnce(off());
		await f.load(query());
		expect(f.error?.reason).toBe('regex_off');
		// Still off: asked again, refused again.
		post.mockRejectedValueOnce(off());
		await f.load(query());
		expect(post).toHaveBeenCalledTimes(2);
		expect(f.error?.reason).toBe('regex_off');
		// The setting is back on: the same query is counted.
		post.mockResolvedValueOnce(response({ total: 5 }));
		await f.load(query());
		expect(post).toHaveBeenCalledTimes(3);
		expect(f.error).toBeNull();
		expect(f.data?.total).toBe(5);
		// Once answered, it is settled again.
		await f.load(query());
		expect(post).toHaveBeenCalledTimes(3);
	});

	it('runs again after a refused Show more, with the same limits', async () => {
		const f = createFacets();
		post.mockResolvedValueOnce(response({ total: 1 }));
		await f.load(query());
		post.mockRejectedValueOnce(off());
		const more = query('lantern', { limits: { ext: 100 } });
		await f.load(more);
		expect(f.error?.reason).toBe('regex_off');
		post.mockResolvedValueOnce(response({ total: 2 }));
		await f.load(more);
		expect(post).toHaveBeenCalledTimes(3);
		expect(post.mock.calls[2]![1].body.limits).toEqual({ ext: 100 });
		expect(f.error).toBeNull();
		expect(f.data?.total).toBe(2);
	});

	it.each([
		['query_syntax with no reason', () => new ApiError(400, 'query_syntax', 'x', { field: 'q' })],
		['another reason', () => new ApiError(400, 'query_syntax', 'x', { reason: 'something_else' })],
		['a 503', () => new ApiError(503, 'unavailable', 'down')]
	])('still waits for Retry after %s', async (_, err) => {
		const f = createFacets();
		post.mockRejectedValueOnce(err());
		await f.load(query());
		await f.load(query());
		expect(post).toHaveBeenCalledTimes(1);
		post.mockResolvedValueOnce(response());
		await f.retry();
		expect(post).toHaveBeenCalledTimes(2);
		expect(f.error).toBeNull();
	});
});

describe('group labels (X-group-chip-label)', () => {
	it('keeps each response’s passing group labels for the chips, past the next response', async () => {
		resetGroupLabels();
		const group = term([
			['rarbg', 9, 'selected'],
			['yts', 3]
		]);
		group.values[0]!.label = 'RARBG';
		group.values[1]!.label = 'YIFY'; // not a re-casing of `yts`: dropped
		post.mockResolvedValueOnce(response({ facets: { group } }));
		const f = createFacets();
		await f.load(query());
		expect(groupText('rarbg')).toBe('RARBG');
		expect(groupText('yts')).toBe('yts');
		// A later response without the group facet replaces the rail's data, not the labels.
		post.mockResolvedValueOnce(response({ facets: {} }));
		await f.load(query('other'));
		expect(groupText('rarbg')).toBe('RARBG');
	});
});

describe('a stale lease', () => {
	it.each(['cursor_expired', 'bad_cursor'])(
		'on %s counts the index serving now instead',
		async (code) => {
			post.mockReset();
			post
				.mockRejectedValueOnce(new ApiError(410, code, 'gone'))
				.mockResolvedValueOnce(response({ total: 7 }));
			const f = createFacets();
			await f.load(query());
			expect(post).toHaveBeenCalledTimes(2);
			expect(post.mock.calls[1]![1].body.lease).toBeNull();
			expect(f.error).toBeNull();
			expect(f.data?.total).toBe(7);
			expect(f.loading).toBe(false);
		}
	);

	it('is not asked again: a reload or Retry sends none until a new lease comes', async () => {
		post.mockReset();
		post
			.mockRejectedValueOnce(new ApiError(410, 'cursor_expired', 'gone'))
			.mockResolvedValue(response({ total: 7 }));
		const f = createFacets();
		await f.load(query());
		await f.load(query('lantern', { limits: { ext: 100 } })); // the same lease, new limits
		await f.retry();
		expect(post.mock.calls.map((c) => c[1].body.lease)).toEqual(['L1', null, null, null]);
		await f.load(query('lantern', { lease: 'L2' }));
		expect(post.mock.calls.at(-1)![1].body.lease).toBe('L2');
	});
});

// F-023: `time:` counts the hours in the request's `tz`, as the results' rows do.
describe('the browser’s UTC offset', () => {
	/** `getTimezoneOffset()` is minutes WEST of UTC; the API's `tz` is minutes east. */
	const zone = (west: number) =>
		vi.spyOn(Date.prototype, 'getTimezoneOffset').mockReturnValue(west);
	let spy: ReturnType<typeof zone> | undefined;
	afterEach(() => spy?.mockRestore());

	it.each([
		['east of UTC (UTC+1)', -60, 60],
		['west of UTC (UTC-5)', 300, -300],
		['at UTC', 0, 0]
	])('goes as tz with the counts, %s', async (_, west, east) => {
		spy = zone(west);
		post.mockResolvedValue(response());
		await createFacets().load(query());
		expect(post.mock.calls[0]![1].body.tz).toBe(east);
	});

	it('is read for each request, so a daylight-saving change applies to the next one', async () => {
		spy = zone(-60);
		post.mockResolvedValue(response());
		const f = createFacets();
		await f.load(query('lantern'));
		spy.mockReturnValue(-120);
		await f.load(query('harbour'));
		expect(post.mock.calls.map((c) => c[1].body.tz)).toEqual([60, 120]);
	});
});
