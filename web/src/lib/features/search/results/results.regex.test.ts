import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { Ast } from '$lib/state/search.svelte';
import { page } from './fixtures';

const post = vi.hoisted(() => vi.fn());
vi.mock('$lib/api/client', async (original) => ({
	...(await original<typeof import('$lib/api/client')>()),
	api: { post }
}));

const { createResults } = await import('./results.svelte');

const query = (value: string) => ({
	ast: { op: 'term', value } as unknown as Ast,
	sort: 'relevance',
	hidden: false,
	exact: false
});

beforeEach(() => post.mockReset());

// RX-2: a `/…/` term that ran out of its time budget (the API's `stopped`).
describe('a stopped regex search', () => {
	it('keeps the budget for the banner and shows the count with ≈', async () => {
		post.mockResolvedValueOnce({ ...page([1, 2]), stopped: true, stopped_after_secs: 2 });
		const r = createResults();
		await r.load(query('/movie/'));
		expect(r.stoppedAfter).toBe(2);
		expect(r.totalApprox).toBe(true);
	});

	it('is not stopped when the search finished, and stays exact', async () => {
		post.mockResolvedValueOnce({ ...page([1]), stopped: false });
		const r = createResults();
		await r.load(query('/movie/'));
		expect(r.stoppedAfter).toBe(0);
		expect(r.totalApprox).toBe(false);
	});

	it('forgets the stop with the next query, and without one', async () => {
		post.mockResolvedValueOnce({ ...page([1]), stopped: true, stopped_after_secs: 2 });
		const r = createResults();
		await r.load(query('/a/'));
		post.mockResolvedValueOnce({ ...page([1]), stopped: false });
		await r.load(query('/b/'));
		expect(r.stoppedAfter).toBe(0);
		post.mockResolvedValueOnce({ ...page([1]), stopped: true, stopped_after_secs: 2 });
		await r.load(query('/c/'));
		await r.load({ ...query('x'), ast: null });
		expect(r.stoppedAfter).toBe(0);
		r.forget();
		expect(r.stoppedAfter).toBe(0);
	});
});
