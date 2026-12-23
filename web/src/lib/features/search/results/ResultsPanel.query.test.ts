// The panel with a query: its polite announcement, and what a remount asks for. W5's search state
// is a fixed stand-in (the query already parsed), the API a mock.
import { render, screen, waitFor } from '@testing-library/svelte';
import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { stubLayout } from '$lib/ui/lists/testing/layout';
import { page } from './fixtures';

// Waits are conditions with a 10 s deadline (CLAUDE.md); the test's own limit must exceed it.
vi.setConfig({ testTimeout: 20_000 });
const WAIT = { timeout: 10_000 };

vi.mock('$app/state', async () => ({
	page: (await import('../query/testing.svelte')).testPage
}));
vi.mock('$app/navigation', () => ({ goto: vi.fn(), replaceState: vi.fn(), pushState: vi.fn() }));
vi.mock('$lib/state/search.svelte', () => ({
	search: {
		q: 'lantern',
		queryReady: true,
		ast: { op: 'word', field: 'any', word: 'lantern' },
		sort: 'relevance',
		hidden: false,
		exact: false
	}
}));
const api = vi.hoisted(() => ({ get: vi.fn(), post: vi.fn() }));
vi.mock('$lib/api/client', async (original) => ({
	...(await original<typeof import('$lib/api/client')>()),
	api
}));
vi.mock('$lib/shell/status.svelte', async () => ({
	shellStatus: (await import('./testing.svelte')).testStatus
}));
vi.mock('$lib/keys', () => ({ keys: { register: () => () => {} } }));
vi.mock('$lib/features/detail/commands', () => ({ registerDetailCommands: async () => {} }));

const { default: ResultsPanel } = await import('./ResultsPanel.svelte');
const { results } = await import('./results.svelte');

beforeAll(() => stubLayout(600, 1000));
// The row actions, key commands and detail module load lazily from mount, rows and hover: let
// them land before the file ends, or the environment can be torn down mid-import.
afterAll(async () => {
	await Promise.all([
		import('./RowActions.svelte'),
		import('./commands'),
		import('$lib/keys'),
		import('$lib/features/detail/open')
	]);
});
beforeEach(() => {
	api.get.mockReset();
	api.post.mockReset();
	api.get.mockRejectedValue(new Error('no figures in this test'));
});

/** Every text the polite region has held, in order (an announcement is "", then its text). */
function said() {
	const region = screen.getByTestId('results-announce');
	const seen: string[] = [];
	new MutationObserver(() => seen.push(region.textContent ?? '')).observe(region, {
		childList: true,
		characterData: true,
		subtree: true
	});
	return seen;
}

describe('ResultsPanel with a query', () => {
	it('a words-only zero-result query says to try other words, with no filter lead', async () => {
		// The server counted a reduced query, so the recovery chunk loads: the path that used to
		// show the filter lead for a query with no filters.
		api.post.mockResolvedValue({
			...page([], { total: 0 }),
			recovery: {
				skipped: 0,
				clauses: [{ clause: 'lantern', total: 3, total_approx: false, without: { op: 'all' } }]
			}
		});
		const { unmount } = render(ResultsPanel, { focusBar: () => {} });
		await screen.findByTestId('results-none', {}, WAIT);
		expect(await screen.findByTestId('results-recover', {}, WAIT)).toBeTruthy();
		// The hint waits for the rescue to settle (X-zero-rescue), so it is a condition, not an instant.
		expect(await screen.findByText('Try fewer or different words.', {}, WAIT)).toBeTruthy();
		expect(screen.queryByText('Remove a filter to widen the search:')).toBeNull();
		unmount();
	});

	it('announces the count once per answered query, not again for a new page', async () => {
		api.post
			.mockResolvedValueOnce(page([1, 2], { total: 60, next_cursor: 'c1' }))
			.mockResolvedValueOnce(page([3, 4]));
		const { unmount } = render(ResultsPanel, { focusBar: () => {} });
		const seen = said();
		await waitFor(() => expect(seen).toContain('60 torrents'), WAIT);
		const before = seen.length;
		await results.loadMore();
		await waitFor(() => expect(results.hits).toHaveLength(4), WAIT);
		await new Promise(requestAnimationFrame); // an announcement would have landed by now
		expect(seen.slice(before)).toEqual([]);
		unmount();
	});

	it('Load more asks for the next page once, keeps focus, and hands it to the first new row', async () => {
		let answer!: (r: unknown) => void;
		api.post
			.mockResolvedValueOnce(page([1, 2], { total: 3, next_cursor: 'c1' }))
			.mockImplementationOnce(() => new Promise((r) => (answer = r)));
		render(ResultsPanel, { focusBar: () => {} });
		const more = await screen.findByRole('button', { name: 'Load more torrents' }, WAIT);
		more.focus();
		more.click(); // the sentinel may have asked already: either way, one request
		more.click();
		await waitFor(() => expect(api.post).toHaveBeenCalledTimes(2), WAIT);
		expect(more.getAttribute('aria-busy')).toBe('true');
		expect(document.activeElement).toBe(more);
		answer(page([3]));
		await screen.findByTestId('results-end', {}, WAIT);
		// The third torrent, not the end line past it.
		await waitFor(
			() => expect((document.activeElement as HTMLElement).dataset.index).toBe('2'),
			WAIT
		);
		expect(screen.queryByRole('button', { name: 'Load more torrents' })).toBeNull();
		expect(api.post).toHaveBeenCalledTimes(2);
	});

	it('a failed page moves focus to Retry, and Retry back to Load more', async () => {
		const { ApiError } = await import('$lib/api/client');
		let answer!: (r: unknown) => void;
		api.post
			.mockResolvedValueOnce(page([1, 2], { total: 9, next_cursor: 'c1' }))
			.mockRejectedValueOnce(new ApiError(503, 'unavailable', 'down'))
			.mockImplementationOnce(() => new Promise((r) => (answer = r)));
		render(ResultsPanel, { focusBar: () => {} });
		const more = await screen.findByRole('button', { name: 'Load more torrents' }, WAIT);
		more.focus();
		more.click();
		const retry = await screen.findByRole('button', { name: 'Retry' }, WAIT);
		await waitFor(() => expect(document.activeElement).toBe(retry), WAIT);
		retry.click();
		await waitFor(
			() =>
				expect(document.activeElement).toBe(
					screen.getByRole('button', { name: 'Load more torrents' })
				),
			WAIT
		);
		answer(page([3], { next_cursor: 'c2' }));
		await waitFor(() => expect(results.hits).toHaveLength(3), WAIT);
	});

	// X-results-regex-off-settle: pattern searches turned off after the first page. The footer says so
	// as the results banner would, offers no Retry (it would fail again), and focus moves to the words.
	it('a page refused because pattern searches are off says so, with no Retry', async () => {
		const { ApiError } = await import('$lib/api/client');
		api.post
			.mockResolvedValueOnce(page([1, 2], { total: 9, next_cursor: 'c1' }))
			.mockRejectedValueOnce(
				new ApiError(400, 'query_syntax', 'Anything.', { reason: 'regex_off' })
			);
		render(ResultsPanel, { focusBar: () => {} });
		const more = await screen.findByRole('button', { name: 'Load more torrents' }, WAIT);
		more.focus();
		more.click();
		const words = await screen.findByText(/^Pattern searches are turned off/, {}, WAIT);
		expect(words.closest('[role="alert"]')!.querySelector('button')).toBeNull();
		expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull();
		expect(screen.queryByText("Couldn't load more torrents")).toBeNull();
		await waitFor(() => expect(document.activeElement).toBe(words), WAIT);
		expect(screen.getAllByRole('row')).toHaveLength(2);
	});

	it('drops the old rows on unmount: a failed request after a remount shows none of them', async () => {
		api.post.mockResolvedValue(page([1, 2]));
		const first = render(ResultsPanel, { focusBar: () => {} });
		await waitFor(() => expect(screen.getAllByRole('row')).toHaveLength(2), WAIT);
		first.unmount();
		expect(results.hits).toEqual([]);
		// e.g. "Show adult content" was turned off meanwhile, and the new request fails.
		const { ApiError } = await import('$lib/api/client');
		api.post.mockRejectedValue(new ApiError(503, 'unavailable', 'down'));
		render(ResultsPanel, { focusBar: () => {} });
		await waitFor(() => expect(screen.getByTestId('results-error')).toBeTruthy(), WAIT);
		expect(screen.queryAllByRole('row')).toHaveLength(0);
		expect(results.status).toBe('error');
	});

	it('asks again after a remount: answers from before it may be stale', async () => {
		api.post.mockResolvedValue(page([1]));
		const first = render(ResultsPanel, { focusBar: () => {} });
		await waitFor(() => expect(api.post).toHaveBeenCalledTimes(1), WAIT);
		await waitFor(() => expect(results.status).toBe('ready'), WAIT);
		first.unmount();
		api.post.mockResolvedValue(page([9]));
		render(ResultsPanel, { focusBar: () => {} });
		await waitFor(() => expect(api.post).toHaveBeenCalledTimes(2), WAIT);
		await waitFor(() => expect(results.hits.map((h) => h.id)).toEqual([9]), WAIT);
	});

	it('says a search that ran out of time is too broad, and a busy server when it was busy', async () => {
		const { ApiError } = await import('$lib/api/client');
		api.post.mockRejectedValue(
			new ApiError(503, 'search_timeout', 'The search took too long.', { field: 'q' })
		);
		const first = render(ResultsPanel, { focusBar: () => {} });
		await waitFor(
			() =>
				expect(screen.getByTestId('results-error').textContent).toBe(
					'This search took too long. Narrow it, then try again.'
				),
			WAIT
		);
		first.unmount();
		api.post.mockRejectedValue(
			new ApiError(503, 'search_busy', 'Too many searches.', { retryAfter: 2 })
		);
		render(ResultsPanel, { focusBar: () => {} });
		await waitFor(
			() =>
				expect(screen.getByTestId('results-error').textContent).toBe(
					'Lodestar is busy. Try again in 2 s.'
				),
			WAIT
		);
	});

	// X-trigram-switch: with `search.trigram` off the API refuses a `/…/` term as `query_syntax`
	// with reason `regex_off`; the panel names the setting from that code, not the English message.
	it('says pattern searches are off, and where, when the trigram index is off', async () => {
		const { ApiError } = await import('$lib/api/client');
		api.post.mockRejectedValue(
			new ApiError(400, 'query_syntax', 'Anything the server says.', {
				field: 'q',
				reason: 'regex_off'
			})
		);
		const first = render(ResultsPanel, { focusBar: () => {} });
		await waitFor(
			() =>
				expect(screen.getByTestId('results-error').textContent).toBe(
					'Pattern searches are turned off in Settings → Search & ranking (Advanced → Trigram index). Other searches still work.'
				),
			WAIT
		);
		// The error banner's role, its kind in words and its icon, as every other refusal.
		const banner = screen.getByTestId('results-error').closest('[role="alert"]')!;
		expect(banner.textContent).toMatch(/error/i);
		expect(banner.querySelector('svg[aria-hidden="true"]')).toBeTruthy();
		first.unmount();
		// Any other syntax refusal, or another reason, keeps the generic advice.
		for (const reason of [undefined, 'something_else']) {
			api.post.mockRejectedValue(
				new ApiError(400, 'query_syntax', 'Unexpected end of query.', { field: 'q', reason })
			);
			const again = render(ResultsPanel, { focusBar: () => {} });
			await waitFor(
				() =>
					expect(screen.getByTestId('results-error').textContent).toBe(
						"Lodestar couldn't run this search. Change the query, then try again."
					),
				WAIT
			);
			again.unmount();
		}
	});

	// X-results-retry-regex-off: Retry can only fail again until the setting changes, so the banner
	// offers it for every refusal but this one, with or without rows kept from the last query.
	it('offers no Retry when pattern searches are off, and Retry for every other error', async () => {
		const { ApiError } = await import('$lib/api/client');
		const off = () => new ApiError(400, 'query_syntax', 'Anything.', { reason: 'regex_off' });
		const banner = () => screen.getByTestId('results-error').closest('[role="alert"]')!;
		const pattern = /^Pattern searches are turned off/;
		// No rows: the refusal alone.
		api.post.mockRejectedValue(off());
		const first = render(ResultsPanel, { focusBar: () => {} });
		await waitFor(
			() => expect(screen.getByTestId('results-error').textContent).toMatch(pattern),
			WAIT
		);
		expect(banner().querySelector('button')).toBeNull();
		expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull();
		first.unmount();
		for (const err of [
			new ApiError(400, 'query_syntax', 'Unexpected end of query.', { field: 'q' }),
			new ApiError(400, 'query_syntax', 'x', { reason: 'something_else' }),
			new ApiError(503, 'unavailable', 'down')
		]) {
			api.post.mockRejectedValue(err);
			const again = render(ResultsPanel, { focusBar: () => {} });
			await waitFor(() => expect(screen.getByTestId('results-error')).toBeTruthy(), WAIT);
			expect(banner().querySelector('button')?.textContent?.trim()).toBe('Retry');
			again.unmount();
		}
		// Rows kept from the last answer: the same banner above them, still without Retry.
		api.post.mockResolvedValue(page([1, 2]));
		render(ResultsPanel, { focusBar: () => {} });
		await waitFor(() => expect(screen.getAllByRole('row')).toHaveLength(2), WAIT);
		api.post.mockRejectedValue(off());
		void results.reload();
		await waitFor(
			() => expect(screen.getByTestId('results-error').textContent).toMatch(pattern),
			WAIT
		);
		expect(screen.getAllByRole('row')).toHaveLength(2);
		expect(banner().querySelector('button')).toBeNull();
		api.post.mockRejectedValue(new ApiError(503, 'unavailable', 'down'));
		void results.reload();
		await waitFor(
			() => expect(banner().querySelector('button')?.textContent?.trim()).toBe('Retry'),
			WAIT
		);
		expect(screen.getAllByRole('row')).toHaveLength(2);
	});
});
