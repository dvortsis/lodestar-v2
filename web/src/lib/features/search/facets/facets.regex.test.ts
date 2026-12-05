import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { Ast } from '$lib/state/search.svelte';
import { response, term } from './fixtures';

const post = vi.hoisted(() => vi.fn());
vi.mock('$lib/api/client', async (original) => ({
	...(await original<typeof import('$lib/api/client')>()),
	api: { post }
}));

const { createFacets } = await import('./facets.svelte');

const query = {
	ast: { op: 'regex', pattern: 'movie' } as unknown as Ast,
	sort: 'relevance',
	hidden: false,
	lease: 'L1'
};

beforeEach(() => post.mockReset());

// RX-2: counts made under a `/…/` term that ran out of time show with "≈"; `partial` is untouched.
describe('facets under a stopped regex', () => {
	it('marks the stopped facet, the histograms and the total approximate', async () => {
		post.mockResolvedValue(
			response({
				stopped: true,
				facets: {
					type: term([['movie', 3]], { stopped: true }),
					res: term([['1080p', 2]], { partial: true })
				}
			})
		);
		const f = createFacets();
		await f.load(query);
		const d = f.data!;
		expect(d.facets.type!.approx).toBe(true);
		expect(d.facets.type!.partial).toBe(false);
		// A facet counted in time stays exact, and a backfill stays a backfill.
		expect(d.facets.res!.approx).toBe(false);
		expect(d.facets.res!.partial).toBe(true);
		expect(Object.values(d.histograms).every((h) => h.approx)).toBe(true);
		expect(d.total_approx).toBe(true);
	});

	it('leaves everything exact when nothing stopped', async () => {
		post.mockResolvedValue(response({ facets: { type: term([['movie', 3]]) } }));
		const f = createFacets();
		await f.load(query);
		const d = f.data!;
		expect(d.facets.type!.approx).toBe(false);
		expect(Object.values(d.histograms).some((h) => h.approx)).toBe(false);
		expect(d.total_approx).toBe(false);
	});
});
