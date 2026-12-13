// The host against stand-ins for W5 and the results store: what asks `/facets` again after a
// refusal, and what the bottom sheet's "Show N results" counts.
import { fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { tick } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ApiError } from '$lib/api/client';
import type { Ast } from '$lib/state/search.svelte';
import { response } from './fixtures';

const WAIT = { timeout: 10_000 };

vi.mock('$lib/state/search.svelte', async (original) => ({
	...(await original<typeof import('$lib/state/search.svelte')>()),
	search: (await import('./FacetsHost.test-double.svelte')).hostSearch
}));
vi.mock('../results/results.svelte', async () => ({
	results: (await import('./FacetsHost.test-double.svelte')).hostResults
}));
vi.mock('../query/path', () => ({ ensureSearchPath: () => {} }));
const post = vi.hoisted(() => vi.fn());
vi.mock('$lib/api/client', async (original) => ({
	...(await original<typeof import('$lib/api/client')>()),
	api: { post }
}));

const { answered, parsed } = await import('./FacetsHost.test-double.svelte');
const { default: FacetsHost } = await import('./FacetsHost.svelte');

const word = (w: string) => ({ op: 'word', field: 'any', word: w }) as unknown as Ast;
const off = () => new ApiError(400, 'query_syntax', 'Anything.', { reason: 'regex_off' });
const bodies = () => post.mock.calls.map(([, opts]) => opts.body);

beforeEach(() => {
	post.mockReset();
	parsed(word('lantern'), 'lantern');
	answered(word('lantern'));
});
afterEach(() => vi.unstubAllGlobals());

describe('FacetsHost: the x-large rail after a refusal (pattern searches off)', () => {
	// The rows were answered, then the setting went off and Show more was refused: the rail is empty.
	async function refusedShowMore() {
		post.mockResolvedValueOnce(response());
		render(FacetsHost);
		await waitFor(() => expect(screen.getByTestId('facet-ext-more')).toBeTruthy(), WAIT);
		post.mockRejectedValueOnce(off());
		await fireEvent.click(screen.getByTestId('facet-ext-more'));
		await waitFor(() => expect(screen.queryByTestId('facet-type-movie-count')).toBeNull(), WAIT);
		expect(post).toHaveBeenCalledTimes(2);
	}

	it('asks again when the same query is submitted again, with the same limits', async () => {
		await refusedShowMore();
		post.mockResolvedValueOnce(response());
		parsed(word('lantern'), 'lantern'); // a resubmit: W5 parses the same text into a new AST
		await waitFor(() => expect(screen.getByTestId('facet-type-movie-count')).toBeTruthy(), WAIT);
		expect(post).toHaveBeenCalledTimes(3);
		expect(bodies()[2]).toMatchObject({ ast: word('lantern'), lease: 'L1', limits: { ext: 100 } });
		// Answered: a later resubmit asks nothing (the counts are fine).
		parsed(word('lantern'), 'lantern');
		await tick();
		await tick();
		expect(post).toHaveBeenCalledTimes(3);
	});

	it('asks once per resubmit while still refused, and not for another query', async () => {
		await refusedShowMore();
		post.mockRejectedValueOnce(off());
		parsed(word('lantern'), 'lantern');
		await waitFor(() => expect(post).toHaveBeenCalledTimes(3), WAIT);
		// The refusal comes back: nothing asks again on its own (no loop).
		await tick();
		await tick();
		expect(post).toHaveBeenCalledTimes(3);
		expect(screen.queryByTestId('facet-type-movie-count')).toBeNull();
		// W5 holds another query whose rows haven't answered: no request for the shown one.
		parsed(word('harbour'), 'harbour');
		await tick();
		await tick();
		expect(post).toHaveBeenCalledTimes(3);
	});

	it('asks nothing on a resubmit while the counts are fine, or after another error', async () => {
		post.mockResolvedValueOnce(response());
		render(FacetsHost);
		await waitFor(() => expect(screen.getByTestId('facet-ext-more')).toBeTruthy(), WAIT);
		parsed(word('lantern'), 'lantern');
		await tick();
		await tick();
		expect(post).toHaveBeenCalledTimes(1);
		// Another error keeps its Retry, and a resubmit leaves it to that, as the store does.
		post.mockRejectedValueOnce(new ApiError(503, 'unavailable', 'down'));
		await fireEvent.click(screen.getByTestId('facet-ext-more'));
		await waitFor(() => expect(screen.getByTestId('facet-error')).toBeTruthy(), WAIT);
		parsed(word('lantern'), 'lantern');
		await tick();
		await tick();
		expect(post).toHaveBeenCalledTimes(2);
	});
});

describe('FacetsHost: the bottom sheet’s Show N results', () => {
	// Below the large breakpoint: the bottom sheet, which stages its clicks.
	const narrow = () =>
		vi.stubGlobal('matchMedia', (query: string) => ({
			matches: false,
			media: query,
			addEventListener: () => {},
			removeEventListener: () => {}
		}));

	it('shows no count for a staged query that was refused, not the last staged one’s', async () => {
		narrow();
		post.mockResolvedValueOnce(response());
		render(FacetsHost);
		await fireEvent.click(screen.getByTestId('facet-open'));
		await waitFor(() => expect(screen.getByLabelText('Movie')).toBeTruthy(), WAIT);
		await waitFor(
			() => expect(screen.getByTestId('facet-show').textContent).toContain('1,284'),
			WAIT
		);
		post.mockResolvedValueOnce(response({ total: 884 }));
		await fireEvent.click(screen.getByLabelText('Movie'));
		await waitFor(
			() => expect(screen.getByTestId('facet-show').textContent?.trim()).toBe('Show 884 results'),
			WAIT
		);
		// The next staged query is refused: its count is unknown, and 884 was the last one's.
		post.mockRejectedValueOnce(off());
		await fireEvent.click(screen.getByLabelText('TV'));
		await waitFor(() => expect(post).toHaveBeenCalledTimes(3), WAIT);
		await waitFor(
			() => expect(screen.getByTestId('facet-show').textContent?.trim()).toBe('Show … results'),
			WAIT
		);
		expect(bodies()[2].ast).not.toEqual(bodies()[1].ast);
	});

	it.each([
		[
			'were refused (pattern searches off)',
			off,
			() => expect(screen.queryByTestId('facet-type-movie-count')).toBeNull()
		],
		[
			'failed (a 503)',
			() => new ApiError(503, 'unavailable', 'down'),
			() => expect(screen.getByTestId('facet-error')).toBeTruthy()
		]
	])(
		'shows no count when the shown query’s counts %s, not the last query’s',
		async (_, failure, landed) => {
			narrow();
			post.mockResolvedValueOnce(response());
			render(FacetsHost);
			await fireEvent.click(screen.getByTestId('facet-open'));
			await waitFor(
				() =>
					expect(screen.getByTestId('facet-show').textContent?.trim()).toBe('Show 1,284 results'),
				WAIT
			);
			await fireEvent.click(screen.getByRole('button', { name: 'Close filters' }));
			// A new query's rows answered; its counts fail on the next open. The live store still holds
			// the last query's (1,284).
			parsed(word('harbour'), 'harbour');
			answered(word('harbour'), 'L2');
			post.mockRejectedValueOnce(failure());
			await fireEvent.click(screen.getByTestId('facet-open'));
			await waitFor(() => expect(post).toHaveBeenCalledTimes(2), WAIT);
			expect(bodies()[1]).toMatchObject({ ast: word('harbour'), lease: 'L2' });
			// The failure has landed (not just the loading placeholder) before the label is read.
			await waitFor(landed, WAIT);
			await waitFor(
				() => expect(screen.getByTestId('facet-show').textContent?.trim()).toBe('Show … results'),
				WAIT
			);
			// Silent: the live region speaks only for a staged query's count.
			expect(document.querySelector('[aria-live="polite"]')?.textContent).toBe('');
		}
	);

	it('shows the shown query’s count once its counts are in', async () => {
		narrow();
		post.mockResolvedValueOnce(response({ total: 884 }));
		render(FacetsHost);
		await fireEvent.click(screen.getByTestId('facet-open'));
		await waitFor(
			() => expect(screen.getByTestId('facet-show').textContent?.trim()).toBe('Show 884 results'),
			WAIT
		);
		expect(document.querySelector('[aria-live="polite"]')?.textContent).toBe('');
		// After a failure, a Retry that answers brings the count back.
		await fireEvent.click(screen.getByRole('button', { name: 'Close filters' }));
		parsed(word('harbour'), 'harbour');
		answered(word('harbour'), 'L2');
		post.mockRejectedValueOnce(new ApiError(503, 'unavailable', 'down'));
		await fireEvent.click(screen.getByTestId('facet-open'));
		await waitFor(() => expect(screen.getByTestId('facet-error')).toBeTruthy(), WAIT);
		post.mockResolvedValueOnce(response({ total: 42 }));
		await fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
		await waitFor(
			() => expect(screen.getByTestId('facet-show').textContent?.trim()).toBe('Show 42 results'),
			WAIT
		);
	});
});
