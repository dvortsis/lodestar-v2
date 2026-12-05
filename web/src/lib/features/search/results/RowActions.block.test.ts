// After "Block this…" applies, the list keeps its rows and focus moves to the row that took the
// blocked row's place (or to the heading when none is left).
import { expect, it, vi } from 'vitest';
import { render, screen } from '@testing-library/svelte';
import { hit, page } from './fixtures';
import type { components } from '$lib/api/schema';
import BlockStub from './BlockDialog.test-double.svelte';

vi.setConfig({ testTimeout: 20_000 });
const post = vi.hoisted(() => vi.fn());
vi.mock('$lib/api/client', async (original) => ({
	...(await original<typeof import('$lib/api/client')>()),
	api: { post }
}));
vi.mock('$lib/features/filters/flows-door', async () => ({
	load: async () => ({
		BlockThisDialog: (await import('./BlockDialog.test-double.svelte')).default
	})
}));
vi.mock('$lib/features/detail/send', () => ({ sendLabel: async () => null, sendHash: vi.fn() }));

const { results } = await import('./results.svelte');
const { default: RowActions } = await import('./RowActions.svelte');
void BlockStub;

type Page = components['schemas']['SearchResponse'];

const query = {
	ast: { op: 'term', value: 'x' } as never,
	sort: 'relevance',
	hidden: false,
	exact: false
};

let searches = 0;

async function blockRow(
	shown: number[],
	after: number[],
	blocked: number,
	totals: { before?: Partial<Page>; after?: Partial<Page> | Error | Promise<Page> } = {}
) {
	post.mockReset();
	post.mockResolvedValueOnce(page(shown, totals.before));
	// A query of its own, so the load isn't skipped as the one already shown.
	await results.load({ ...query, ast: { op: 'term', value: `x${++searches}` } as never });
	document.body.innerHTML = '';
	const heading = document.body.appendChild(document.createElement('h2'));
	heading.id = 'rp-label';
	heading.tabIndex = -1;
	// The DOM stands for the list after the reload (the real one re-renders on the new rows).
	for (const [i, h] of after.map((n) => hit(n)).entries()) {
		const row = document.body.appendChild(document.createElement('div'));
		row.dataset.index = String(i);
		row.tabIndex = -1;
		row.innerHTML = `<div data-hash="${h.hash}"></div>`;
	}
	if (totals.after instanceof Error) post.mockRejectedValueOnce(totals.after);
	else if (totals.after instanceof Promise) post.mockReturnValueOnce(totals.after);
	else post.mockResolvedValueOnce(page(after, totals.after));
	// Each test's note is its own: the store is shared by the whole file.
	results.note = '';
	render(RowActions, {
		hit: hit(blocked),
		density: 'comfortable',
		testid: 'r'
	});
	(await screen.findByTestId('r-more')).click();
	(await screen.findByRole('menuitem', { name: /block/i }, { timeout: 10_000 })).click();
	(await screen.findByTestId('stub-apply', {}, { timeout: 10_000 })).click();
	// The reload has been asked for: what the note says next is this block's.
	await vi.waitFor(() => expect(post).toHaveBeenCalledTimes(2), { timeout: 10_000 });
	return heading;
}

it('focuses the row that took the blocked row’s place and announces it', async () => {
	await blockRow([1, 2, 3], [1, 3], 2);
	await vi.waitFor(() => expect(document.activeElement?.getAttribute('data-index')).toBe('1'), {
		timeout: 10_000
	});
	expect(results.note).toBe('Blocked. 1 result removed.');
});

it('focuses the heading when nothing is left', async () => {
	const heading = await blockRow([1], [], 1);
	await vi.waitFor(() => expect(document.activeElement).toBe(heading), { timeout: 10_000 });
});

it('announces how many went from the server totals, however many rows were shown', async () => {
	// 3 rows shown of 10,000: the rule hid 120 more than the rows on screen.
	await blockRow([1, 2, 3], [1, 3, 4], 2, {
		before: { total: 10_000 },
		after: { total: 9_880 }
	});
	await vi.waitFor(() => expect(results.note).toBe('Blocked. 120 results removed.'), {
		timeout: 10_000
	});
});

it('announces no number when either total is approximate', async () => {
	await blockRow([1, 2, 3], [1, 3], 2, {
		before: { total: 250_000, total_approx: true },
		after: { total: 240_000, total_approx: true }
	});
	await vi.waitFor(
		() => expect(results.note).toBe('Blocked. Results that matched the rule were removed.'),
		{ timeout: 10_000 }
	);
});

it('announces no number when only one total is approximate', async () => {
	await blockRow([1, 2, 3], [1, 3], 2, {
		before: { total: 150_000, total_approx: true },
		after: { total: 149_000 }
	});
	await vi.waitFor(
		() => expect(results.note).toBe('Blocked. Results that matched the rule were removed.'),
		{ timeout: 10_000 }
	);
});

it('still announces the block when arrivals left the exact total no lower', async () => {
	await blockRow([1, 2, 3], [1, 3, 4], 2, { before: { total: 40 }, after: { total: 41 } });
	await vi.waitFor(
		() => expect(results.note).toBe('Blocked. Results that matched the rule were removed.'),
		{ timeout: 10_000 }
	);
});

it('leaves the note alone when the reload fails', async () => {
	const heading = await blockRow([1, 2, 3], [], 2, {
		before: { total: 40 },
		after: new Error('offline')
	});
	await vi.waitFor(() => expect(results.error).not.toBeNull(), { timeout: 10_000 });
	// Settled: focus moved after the failed reload (no row of the old list is on screen).
	await vi.waitFor(() => expect(document.activeElement).toBe(heading), { timeout: 10_000 });
	expect(results.note).toBe('');
});

it('leaves the note alone when a newer search overtakes the reload', async () => {
	let finish: (v: Page) => void = () => {};
	const reload = new Promise<Page>((resolve) => (finish = resolve));
	await blockRow([1, 2, 3], [1, 3], 2, { before: { total: 40 }, after: reload });
	// A new query while the reload is out: it stays in flight, so the list refines.
	post.mockReturnValueOnce(new Promise(() => {}));
	void results.load({ ...query, ast: { op: 'term', value: `x${++searches}` } as never });
	await vi.waitFor(() => expect(post).toHaveBeenCalledTimes(3), { timeout: 10_000 });
	finish(page([1, 3], { total: 39 }));
	// Settled: focus moved after the overtaken reload.
	await vi.waitFor(() => expect(document.activeElement).not.toBe(document.body), {
		timeout: 10_000
	});
	expect(results.note).toBe('');
});
