import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ApiError } from '$lib/api/client';
import type { Ast } from '$lib/state/search.svelte';
import { page } from './fixtures';

// Waits are conditions with a 10 s deadline (CLAUDE.md); the test's own limit must exceed it.
vi.setConfig({ testTimeout: 20_000 });

const post = vi.hoisted(() => vi.fn());
vi.mock('$lib/api/client', async (original) => ({
	...(await original<typeof import('$lib/api/client')>()),
	api: { post }
}));

const { createResults, PAGE } = await import('./results.svelte');

const term = (value: string) => ({ op: 'term', value }) as unknown as Ast;
const query = (value = 'lantern', over = {}) => ({
	ast: term(value),
	sort: 'relevance',
	hidden: false,
	exact: false,
	...over
});

/** A request the test answers by hand. */
function deferred<T>() {
	let resolve!: (v: T) => void;
	let reject!: (e: unknown) => void;
	const promise = new Promise<T>((res, rej) => {
		resolve = res;
		reject = rej;
	});
	return { promise, resolve, reject };
}

/** The body of the n-th request. */
const sent = (n: number) => post.mock.calls[n]![1].body;

beforeEach(() => post.mockReset());

describe('the results store', () => {
	it('names the query the rows answer, for the hidden count, and none without rows', async () => {
		post.mockResolvedValueOnce(page([1]));
		const r = createResults();
		expect(r.query).toBeNull();
		const q = query();
		await r.load(q);
		expect(r.query).toEqual(q);
		// A forced reload of the same query (a Block hid a row) names it afresh, so the hidden count
		// is asked again.
		const first = r.query;
		post.mockResolvedValueOnce(page([1]));
		await r.retry();
		expect(r.query).toEqual(q);
		expect(r.query).not.toBe(first);
		await r.load({ ...q, ast: null });
		expect(r.query).toBeNull();
	});

	it('browses match-all only when requested, with pagination and a distinct request identity', async () => {
		post.mockResolvedValueOnce(page([1, 2], { next_cursor: 'browse-next' }));
		const r = createResults();
		const q = { ...query(), ast: { op: 'all' } as Ast, browse: true };
		await r.load(q);
		expect(sent(0).ast).toEqual({ op: 'all' });
		expect(sent(0)).not.toHaveProperty('browse');
		expect(r.status).toBe('ready');
		post.mockResolvedValueOnce(page([3]));
		await r.loadMore();
		expect(sent(1).cursor).toBe('browse-next');
		expect(r.hits.map((h) => h.id)).toEqual([1, 2, 3]);
		await r.load({ ...q, browse: false });
		expect(r.status).toBe('empty');
		expect(r.hits).toEqual([]);
		post.mockResolvedValueOnce(page([4]));
		await r.load(q);
		expect(post).toHaveBeenCalledTimes(3);
	});

	it('is empty with no query or an empty one, and sends no request', async () => {
		const r = createResults();
		await r.load({ ...query(), ast: null });
		await r.load({ ...query(), ast: { op: 'all' } as unknown as Ast });
		expect(r.status).toBe('empty');
		expect(post).not.toHaveBeenCalled();
	});

	it('posts the query and shows the answer', async () => {
		post.mockResolvedValue(page([1, 2], { total: 1200, total_approx: true }));
		const r = createResults();
		const q = query('lantern', { sort: 'size', hidden: true });
		await r.load(q);
		const [path, opts] = post.mock.calls[0]!;
		expect(path).toBe('/search');
		expect(opts.body).toMatchObject({
			ast: q.ast,
			q: null,
			sort: 'size',
			limit: PAGE,
			cursor: null,
			hidden: true,
			exact: false
		});
		expect(r.status).toBe('ready');
		expect(r.hits.map((h) => h.id)).toEqual([1, 2]);
		expect(r.total).toBe(1200);
		expect(r.totalApprox).toBe(true);
		expect(r.showing(q)).toBe(true);
		expect(r.showing(query('other'))).toBe(false);
	});

	it('is loading with no rows to keep, refining with some', async () => {
		const r = createResults();
		const first = deferred();
		post.mockReturnValueOnce(first.promise);
		const p1 = r.load(query('a'));
		expect(r.status).toBe('loading');
		expect(r.refining).toBe(false);
		first.resolve(page([1]));
		await p1;

		const second = deferred();
		post.mockReturnValueOnce(second.promise);
		const p2 = r.load(query('b'));
		expect(r.refining).toBe(true);
		expect(r.status).toBe('ready');
		expect(r.hits.map((h) => h.id)).toEqual([1]);
		second.resolve(page([2]));
		await p2;
		expect(r.refining).toBe(false);
		expect(r.hits.map((h) => h.id)).toEqual([2]);
	});

	it('lets the latest query win when answers arrive out of order', async () => {
		const r = createResults();
		const older = deferred();
		const newer = deferred();
		post.mockReturnValueOnce(older.promise).mockReturnValueOnce(newer.promise);
		const p1 = r.load(query('a'));
		const p2 = r.load(query('b'));
		newer.resolve(page([2]));
		await p2;
		older.resolve(page([1]));
		await p1;
		expect(r.hits.map((h) => h.id)).toEqual([2]);
		expect(r.showing(query('b'))).toBe(true);
		expect(r.refining).toBe(false);
	});

	it('keeps the last rows on an error, and is an error with none', async () => {
		const r = createResults();
		post.mockRejectedValueOnce(new ApiError(503, 'unavailable', 'down'));
		await r.load(query('a'));
		expect(r.status).toBe('error');
		expect(r.error?.code).toBe('unavailable');

		post.mockResolvedValueOnce(page([1]));
		await r.retry();
		expect(r.status).toBe('ready');
		expect(r.error).toBeNull();

		post.mockRejectedValueOnce(new ApiError(500, 'internal', 'boom'));
		await r.load(query('b'));
		expect(r.status).toBe('ready');
		expect(r.error?.code).toBe('internal');
		expect(r.hits.map((h) => h.id)).toEqual([1]);
		expect(r.showing(query('b'))).toBe(false);
	});

	it('pages with the cursor and keeps the rows on a failed page', async () => {
		const r = createResults();
		post.mockResolvedValueOnce(page([1, 2], { next_cursor: 'c1' }));
		await r.load(query());
		expect(r.hasMore).toBe(true);

		post.mockResolvedValueOnce(page([3], { next_cursor: 'c2' }));
		await r.loadMore();
		expect(sent(1).cursor).toBe('c1');
		expect(r.hits.map((h) => h.id)).toEqual([1, 2, 3]);

		post.mockRejectedValueOnce(new ApiError(503, 'unavailable', 'down'));
		await r.loadMore();
		expect(r.moreError?.code).toBe('unavailable');
		expect(r.hasMore).toBe(false);
		expect(r.hits).toHaveLength(3);

		post.mockResolvedValueOnce(page([4]));
		await r.retry();
		expect(sent(3).cursor).toBe('c2');
		expect(r.hits.map((h) => h.id)).toEqual([1, 2, 3, 4]);
		expect(r.hasMore).toBe(false);
	});

	it('starts again from the top when the cursor expired', async () => {
		const r = createResults();
		post.mockResolvedValueOnce(page([1], { next_cursor: 'c1' }));
		await r.load(query());
		post.mockRejectedValueOnce(new ApiError(410, 'cursor_expired', 'gone'));
		post.mockResolvedValueOnce(page([7, 8]));
		await r.loadMore();
		expect(sent(2).cursor).toBeNull();
		expect(r.hits.map((h) => h.id)).toEqual([7, 8]);
		expect(r.moreError).toBeNull();
		expect(r.loadingMore).toBe(false);
		expect(r.expired).toBe(true);
		// The next query clears the notice.
		post.mockResolvedValueOnce(page([9]));
		await r.load(query('other'));
		expect(r.expired).toBe(false);
	});

	it('keeps the rows while an expired cursor reloads the query', async () => {
		const r = createResults();
		post.mockResolvedValueOnce(page([1], { next_cursor: 'c1' }));
		await r.load(query());
		const again = deferred();
		post.mockRejectedValueOnce(new ApiError(410, 'cursor_expired', 'gone'));
		post.mockReturnValueOnce(again.promise);
		const pm = r.loadMore();
		await vi.waitFor(() => expect(post).toHaveBeenCalledTimes(3), { timeout: 10_000 });
		expect(r.hits.map((h) => h.id)).toEqual([1]);
		expect(r.refining).toBe(true);
		again.resolve(page([5]));
		await pm;
		expect(r.hits.map((h) => h.id)).toEqual([5]);
	});

	it('does not ask again for the query in flight or the one shown', async () => {
		const r = createResults();
		const first = deferred();
		post.mockReturnValueOnce(first.promise);
		const p1 = r.load(query('a'));
		void r.load(query('a')); // W5's URL write right after its `ast`: an equal, new object
		first.resolve(page([1], { next_cursor: 'c1' }));
		await p1;
		post.mockResolvedValueOnce(page([2]));
		await r.loadMore();
		await r.load(query('a')); // a density change re-runs the effect: the pages stay
		expect(post).toHaveBeenCalledTimes(2);
		expect(r.hits.map((h) => h.id)).toEqual([1, 2]);
	});

	it('waits for Retry after a failure instead of asking again', async () => {
		const r = createResults();
		post.mockRejectedValueOnce(new ApiError(503, 'unavailable', 'down'));
		await r.load(query('a'));
		await r.load(query('a'));
		expect(post).toHaveBeenCalledTimes(1);
		post.mockResolvedValueOnce(page([1]));
		await r.retry();
		expect(post).toHaveBeenCalledTimes(2);
		expect(r.status).toBe('ready');
	});

	// X-results-regex-off-settle: the banner offers no Retry for a pattern search refused while
	// pattern searches are off, so submitting the same query again (once the setting is back on) runs
	// it again, with rows kept from an earlier answer or without.
	it('runs a query refused because pattern searches are off again when it comes again', async () => {
		const off = () => new ApiError(400, 'query_syntax', 'Anything.', { reason: 'regex_off' });
		const r = createResults();
		post.mockRejectedValueOnce(off());
		await r.load(query('/a/'));
		expect(r.status).toBe('error');
		post.mockRejectedValueOnce(off());
		await r.load(query('/a/')); // still off: refused again, and shown again
		expect(post).toHaveBeenCalledTimes(2);
		expect(r.error?.reason).toBe('regex_off');
		post.mockResolvedValueOnce(page([1]));
		await r.load(query('/a/')); // turned back on
		expect(post).toHaveBeenCalledTimes(3);
		expect(r.status).toBe('ready');
		expect(r.error).toBeNull();
		await r.load(query('/a/')); // answered: the same query again is no new request
		expect(post).toHaveBeenCalledTimes(3);
		// A reload of the rows shown, refused: the same query again runs, and the rows stay meanwhile.
		post.mockRejectedValueOnce(off());
		await r.reload();
		expect(r.hits.map((h) => h.id)).toEqual([1]);
		expect(r.error?.reason).toBe('regex_off');
		post.mockResolvedValueOnce(page([2]));
		await r.load(query('/a/'));
		expect(post).toHaveBeenCalledTimes(5);
		expect(r.hits.map((h) => h.id)).toEqual([2]);
	});

	// The load-more footer offers no Retry for that refusal either: the same query again starts over.
	it('runs the query again from the top after a page refused because pattern searches are off', async () => {
		const r = createResults();
		post.mockResolvedValueOnce(page([1], { next_cursor: 'c1' }));
		await r.load(query('/a/'));
		post.mockRejectedValueOnce(
			new ApiError(400, 'query_syntax', 'Anything.', { reason: 'regex_off' })
		);
		await r.loadMore();
		expect(r.moreError?.reason).toBe('regex_off');
		expect(r.hasMore).toBe(false);
		post.mockResolvedValueOnce(page([1, 2], { next_cursor: 'c2' }));
		await r.load(query('/a/'));
		expect(post).toHaveBeenCalledTimes(3);
		expect(sent(2).cursor).toBeNull();
		expect(r.moreError).toBeNull();
		expect(r.hits.map((h) => h.id)).toEqual([1, 2]);
		expect(r.hasMore).toBe(true);
		// Any other failed page still waits for its Retry.
		post.mockRejectedValueOnce(new ApiError(503, 'unavailable', 'down'));
		await r.loadMore();
		await r.load(query('/a/'));
		expect(post).toHaveBeenCalledTimes(4);
	});

	it('still waits for Retry after any other refusal of the query', async () => {
		for (const err of [
			new ApiError(400, 'query_syntax', 'Unexpected end of query.', { field: 'q' }),
			new ApiError(400, 'query_syntax', 'x', { reason: 'something_else' }),
			new ApiError(504, 'search_timeout', 'slow')
		]) {
			post.mockReset();
			const r = createResults();
			post.mockRejectedValueOnce(err);
			await r.load(query('/a/'));
			await r.load(query('/a/'));
			expect(post).toHaveBeenCalledTimes(1);
			expect(r.error).toBe(err);
		}
	});

	it('names the query the rows answer', async () => {
		const r = createResults();
		post.mockResolvedValueOnce(page([1]));
		await r.load(query('a'));
		const shown = r.shown;
		const later = deferred();
		post.mockReturnValueOnce(later.promise);
		const p2 = r.load(query('b'));
		expect(r.shown).toBe(shown); // refining: still the old rows
		later.resolve(page([2]));
		await p2;
		expect(r.shown).not.toBe(shown);
	});

	it('drops a page that answers an older query', async () => {
		const r = createResults();
		post.mockResolvedValueOnce(page([1], { next_cursor: 'c1' }));
		await r.load(query('a'));
		const more = deferred();
		post.mockReturnValueOnce(more.promise);
		const pm = r.loadMore();
		post.mockResolvedValueOnce(page([9]));
		await r.load(query('b'));
		more.resolve(page([2]));
		await pm;
		expect(r.hits.map((h) => h.id)).toEqual([9]);
	});

	it('passes the adult_hidden notice through', async () => {
		const r = createResults();
		post.mockResolvedValueOnce(page([], { notices: ['adult_hidden'] }));
		await r.load(query());
		expect(r.status).toBe('ready');
		expect(r.notices).toEqual(['adult_hidden']);
	});
});

describe('reload keeping the place', () => {
	it('refetches as many rows as were shown, across pages, and swaps them in one go', async () => {
		post.mockReset();
		post.mockResolvedValueOnce(page([1, 2], { next_cursor: 'c1' }));
		post.mockResolvedValueOnce(page([3, 4]));
		const r = createResults();
		await r.load(query());
		await r.loadMore();
		expect(r.hits).toHaveLength(4);
		// Row 2 is now blocked: the first page answers [1, 3], the second [4, 5].
		post.mockResolvedValueOnce(page([1, 3], { next_cursor: 'c2' }));
		post.mockResolvedValueOnce(page([4, 5]));
		await r.reload(4);
		expect(r.hits.map((h) => h.hash)).toEqual([1, 3, 4, 5].map((n) => page([n]).hits[0]!.hash));
		expect(post).toHaveBeenCalledTimes(4);
	});

	it('asks for the API’s largest pages, so 450 rows take three requests, not nine', async () => {
		post.mockReset();
		const ids = (from: number, n: number) => Array.from({ length: n }, (_, i) => from + i);
		post.mockResolvedValueOnce(page(ids(1, 50), { next_cursor: 'c1' }));
		const r = createResults();
		await r.load(query());
		for (const [from, cursor] of [
			[51, 'c2'],
			[101, 'c3'],
			[151, 'c4'],
			[201, 'c5'],
			[251, 'c6'],
			[301, 'c7'],
			[351, 'c8'],
			[401, null]
		] as const) {
			post.mockResolvedValueOnce(page(ids(from, 50), { next_cursor: cursor }));
			await r.loadMore();
		}
		expect(r.hits).toHaveLength(450);
		post.mockReset();
		post.mockResolvedValueOnce(page(ids(1, 200), { next_cursor: 'a' }));
		post.mockResolvedValueOnce(page(ids(201, 200), { next_cursor: 'b' }));
		post.mockResolvedValueOnce(page(ids(401, 49)));
		await r.reload(450);
		expect(r.hits).toHaveLength(449);
		expect(post).toHaveBeenCalledTimes(3);
		expect(post.mock.calls.map((c) => c[1].body.limit)).toEqual([200, 200, 200]);
	});
});

describe('grouping versions (GS-5)', () => {
	it('asks for groups only when grouping is on, as a query of its own', async () => {
		const r = createResults();
		post.mockResolvedValue(page([1]));
		await r.load(query());
		expect(sent(0)).not.toHaveProperty('collapse');
		await r.load(query('lantern', { collapse: true }));
		expect(sent(1).collapse).toBe('group');
		// The same query grouped again is not a new request.
		await r.load(query('lantern', { collapse: true }));
		expect(post).toHaveBeenCalledTimes(2);
	});

	it('keeps the answer’s grouping, pages grouped, and forgets it with the rows', async () => {
		const r = createResults();
		post.mockResolvedValueOnce(
			page([1, 2], { collapsed: true, groups: 2, groups_approx: false, next_cursor: 'c1' })
		);
		await r.load(query('lantern', { collapse: true }));
		expect(r.grouped).toEqual({
			collapsed: true,
			groups: 2,
			groups_approx: false,
			collapse_unavailable: undefined
		});
		// A query that leaves grouping out (the live banner's) matches the rows either way; one that
		// says otherwise doesn't.
		expect(r.showing(query('lantern'))).toBe(true);
		expect(r.showing(query('lantern', { collapse: false }))).toBe(false);
		post.mockResolvedValueOnce(page([3]));
		await r.loadMore();
		expect(sent(1).collapse).toBe('group');
		r.forget();
		expect(r.grouped).toEqual({});
	});

	it('says when the server could not group', async () => {
		const r = createResults();
		post.mockResolvedValueOnce(
			page([1], { collapsed: false, collapse_unavailable: 'group_key_not_ready' })
		);
		await r.load(query('lantern', { collapse: true }));
		expect(r.grouped.collapse_unavailable).toBe('group_key_not_ready');
		await r.load({ ...query(), ast: null });
		expect(r.grouped).toEqual({});
	});
});

// F-023: `time:` reads the hour in the request's `tz`, so the rows match the times the page shows.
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
	])('goes as tz with the first page and the next, %s', async (_, west, east) => {
		spy = zone(west);
		const r = createResults();
		post.mockResolvedValueOnce(page([1], { next_cursor: 'c1' }));
		await r.load(query());
		post.mockResolvedValueOnce(page([2]));
		await r.loadMore();
		expect(sent(0).tz).toBe(east);
		expect(sent(1).tz).toBe(east);
	});

	it('is read for each request, so a daylight-saving change applies to the next one', async () => {
		spy = zone(-60);
		const r = createResults();
		post.mockResolvedValue(page([1]));
		await r.load(query('lantern'));
		spy.mockReturnValue(-120);
		await r.load(query('harbour'));
		expect([sent(0).tz, sent(1).tz]).toEqual([60, 120]);
	});
});
