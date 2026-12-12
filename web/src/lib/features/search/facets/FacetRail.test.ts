import { describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen } from '@testing-library/svelte';
import { tick } from 'svelte';
import type { Ast } from '$lib/state/search.svelte';
import FacetRail from './FacetRail.svelte';
import { response, term } from './fixtures';

const word = (w: string): Ast => ({ op: 'word', field: 'any', word: w });
const props = (over: Record<string, unknown> = {}) => ({
	data: response(),
	ast: word('lantern'),
	error: null,
	more: new Set<string>(),
	onmore: vi.fn(),
	onchange: vi.fn(),
	onretry: vi.fn(),
	...over
});

describe('FacetRail: Adult facets (§20.9)', () => {
	it('names the adult subtypes the server lists, in words', () => {
		const data = response({
			facets: {
				type: term([['adult', 40]]),
				adult: term([
					['scene', 25],
					['vr', 5]
				])
			}
		});
		render(FacetRail, props({ data }));
		expect(screen.getAllByLabelText('Adult').length).toBeGreaterThan(0);
		expect(screen.getByLabelText('Scene')).toBeTruthy();
		expect(screen.getByLabelText('VR')).toBeTruthy();
	});

	it('shows nothing adult when the server lists nothing adult (18+ off)', () => {
		const data = response({ facets: { type: term([['movie', 812]]) } });
		render(FacetRail, props({ data }));
		expect(screen.queryByTestId('facet-adult')).toBeNull();
		expect(screen.queryByLabelText('Adult')).toBeNull();
		expect(screen.queryByLabelText('Scene')).toBeNull();
	});
});

describe('FacetRail', () => {
	it('shows the server’s counts with a test id each, and labels types', () => {
		render(FacetRail, props());
		expect(screen.getByTestId('facet-type-movie-count').textContent).toContain('812');
		expect(screen.getByLabelText('Movie')).toBeTruthy();
		expect(screen.getByTestId('facet-res-480p-count').textContent).toContain('33');
		expect(screen.getByTestId('facet-ext-other').textContent).toContain('220');
	});

	it('labels values in plain words; the value stays the code (X-labels)', () => {
		const data = response({
			facets: {
				codec: term([['h264', 9]]),
				audio: term([['dts-hd-ma', 4]]),
				hdr: term([['dv', 3]]),
				lang: term([['fr', 7]]),
				group: term([['RARBG', 2]])
			}
		});
		render(FacetRail, props({ data }));
		expect(screen.getByLabelText('H.264')).toBeTruthy();
		expect(screen.getByLabelText('DTS-HD MA')).toBeTruthy();
		expect(screen.getByLabelText('Dolby Vision')).toBeTruthy();
		expect(screen.getByLabelText('French')).toBeTruthy();
		expect(screen.getByLabelText('RARBG')).toBeTruthy();
		expect(screen.getByTestId('facet-codec-h264-count').textContent).toContain('9');
	});

	it('marks estimated counts with ≈, and says so once', () => {
		const data = response({
			sampled: true,
			facets: { type: term([['movie', 812_000]], { approx: true }) }
		});
		render(FacetRail, props({ data }));
		expect(screen.getByTestId('facet-type-movie-count').textContent).toContain('≈');
		expect(screen.getAllByTestId('facet-sampled')).toHaveLength(1);
	});

	it('hands every click to onchange as an AST edit', async () => {
		const onchange = vi.fn();
		render(FacetRail, props({ onchange }));
		await fireEvent.click(screen.getByTestId('facet-res-2160p'));
		expect(onchange).toHaveBeenLastCalledWith({
			op: 'and',
			of: [word('lantern'), { op: 'tag', key: 'res', any: ['2160p'] }]
		});
		await fireEvent.click(screen.getByTestId('facet-res-480p-exclude'));
		expect(onchange).toHaveBeenLastCalledWith({
			op: 'and',
			of: [word('lantern'), { op: 'not', of: { op: 'tag', key: 'res', any: ['480p'] } }]
		});
		await fireEvent.click(screen.getByTestId('facet-discovered-86400'));
		expect(onchange).toHaveBeenLastCalledWith({
			op: 'and',
			of: [word('lantern'), { op: 'date', field: 'discovered', from: { ago: 86_400 }, to: null }]
		});
	});

	it('disables the values only the query text can change, and says why', () => {
		// -(res:480p & res:1080p): un-excluding one of them by a click would change the logic.
		const not = (of: Ast): Ast => ({ op: 'not', of });
		const res = (v: string): Ast => ({ op: 'tag', key: 'res', any: [v] });
		const ast: Ast = {
			op: 'and',
			of: [word('lantern'), not({ op: 'and', of: [res('480p'), res('1080p')] })]
		};
		const data = response({
			facets: {
				res: term([
					['1080p', 640],
					['480p', 33],
					['2160p', 12]
				])
			}
		});
		const onchange = vi.fn();
		render(FacetRail, props({ data, ast, onchange }));
		const note = screen.getByTestId('facet-res-fixed');
		expect(note.textContent).toContain('Set by your query: edit it in the search box.');
		for (const v of ['480p', '1080p']) {
			const box = screen.getByTestId(`facet-res-${v}`) as HTMLInputElement;
			const minus = screen.getByTestId(`facet-res-${v}-exclude`) as HTMLButtonElement;
			expect(box.disabled).toBe(true);
			expect(minus.disabled).toBe(true);
			expect(box.getAttribute('aria-describedby')).toBe(note.id);
			expect(minus.getAttribute('aria-describedby')).toBe(note.id);
		}
		const free = screen.getByTestId('facet-res-2160p') as HTMLInputElement;
		expect(free.disabled).toBe(false);
		expect(free.getAttribute('aria-describedby')).toBeNull();
		expect(screen.queryByTestId('facet-type-fixed')).toBeNull();
	});

	it('shows a selected value checked, in medium weight, with a Clear', () => {
		const data = response({ facets: { res: term([['1080p', 640, 'selected']]) } });
		render(FacetRail, props({ data }));
		const box = screen.getByTestId('facet-res-1080p') as HTMLInputElement;
		expect(box.checked).toBe(true);
		expect(box.closest('li')?.classList.contains('fr-selected')).toBe(true);
		expect(screen.getByTestId('facet-res-clear')).toBeTruthy();
	});

	it('offers no exclusion on a yes/no flag', () => {
		render(FacetRail, props());
		expect(screen.queryByTestId('facet-private-yes-exclude')).toBeNull();
		expect(screen.getByLabelText('Yes')).toBeTruthy();
	});

	describe('the swarm groups', () => {
		it('offer the presets without counts before swarm indexing, never zeros', async () => {
			const onchange = vi.fn();
			render(FacetRail, props({ onchange }));
			for (const name of ['seeders', 'trackers']) {
				expect(screen.queryByTestId(`facet-${name}-unavailable`)).toBeNull();
				expect(screen.queryByTestId(`facet-${name}-1-count`)).toBeNull();
				expect(screen.getByTestId(`facet-${name}-1`)).toBeTruthy();
			}
			for (const n of [1, 5, 50]) expect(screen.getByTestId(`facet-seeders-${n}`)).toBeTruthy();
			expect(screen.queryByTestId('facet-trackers-5')).toBeNull();
			await fireEvent.click(screen.getByTestId('facet-seeders-50'));
			expect(onchange).toHaveBeenLastCalledWith({
				op: 'and',
				of: [word('lantern'), { op: 'range', field: 'seeders', lo: 50, hi: null }]
			});
		});

		it('offer the presets with the server’s counts once it sends them', async () => {
			const onchange = vi.fn();
			const seeders = term([
				['≥1', 900],
				['≥5', 500],
				['≥50', 40],
				['never_scraped', 384]
			]);
			const data = response({ buckets: { seeders, trackers: null } });
			render(FacetRail, props({ data, onchange }));
			expect(screen.getByTestId('facet-seeders-5-count').textContent).toBe('500');
			expect(screen.queryByTestId('facet-seeders-unavailable')).toBeNull();
			await fireEvent.click(screen.getByTestId('facet-seeders-5'));
			expect(onchange).toHaveBeenLastCalledWith({
				op: 'and',
				of: [word('lantern'), { op: 'range', field: 'seeders', lo: 5, hi: null }]
			});
		});
	});

	it('says a group the index can’t serve is unavailable', () => {
		const data = response({ unavailable: ['seeders', 'trackers', 'codec'] });
		render(FacetRail, props({ data }));
		expect(screen.getByTestId('facet-codec-unavailable')).toBeTruthy();
	});

	it('says nothing for a facet with no values for this query', () => {
		const data = response({ facets: { ...response().facets, hdr: term([]) } });
		render(FacetRail, props({ data }));
		expect(screen.queryByTestId('facet-hdr')).toBeNull();
		expect(screen.queryByText('No extension matches')).toBeNull();
	});

	it('keeps the exclude button’s name and says “excluded” in the value’s own name', () => {
		const data = response({ facets: { res: term([['480p', 33, 'excluded']]) } });
		render(FacetRail, props({ data }));
		const button = screen.getByTestId('facet-res-480p-exclude');
		expect(button.getAttribute('aria-label')).toBe('Exclude 480p');
		expect(button.getAttribute('aria-pressed')).toBe('true');
		expect(screen.getByLabelText('480p (excluded)')).toBeTruthy();
	});

	it('lists the release year under More filters, as a range', async () => {
		const onchange = vi.fn();
		const data = response({
			histograms: {
				...response().histograms,
				year: {
					approx: false,
					missing: 12,
					unit: 'year',
					bins: [
						{ lo: 2019, hi: 2020, count: 4, backfill: false },
						{ lo: 2020, hi: 2021, count: 6, backfill: false }
					]
				}
			}
		});
		render(FacetRail, props({ data, onchange }));
		expect(screen.getByTestId('facet-more').querySelector('[data-testid="facet-year"]')).toBeNull();
		expect(screen.getByTestId('facet-year')).toBeTruthy();
		expect(screen.getByTestId('facet-year-missing').textContent).toContain('12');
	});

	it('says a histogram the index can’t serve is unavailable', () => {
		const histograms = { ...response().histograms };
		delete histograms.size;
		const data = response({ histograms, unavailable: ['seeders', 'trackers', 'size'] });
		render(FacetRail, props({ data }));
		expect(screen.getByTestId('facet-size-unavailable')).toBeTruthy();
	});

	it('offers Retry when the counts fail', async () => {
		const onretry = vi.fn();
		const { ApiError } = await import('$lib/api/client');
		render(FacetRail, props({ data: null, error: new ApiError(503, 'unavailable', 'x'), onretry }));
		await fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
		expect(onretry).toHaveBeenCalled();
	});

	// X-results-retry-regex-off: the results banner names the setting and offers no Retry, which
	// could only fail again, so the rail adds no second banner for this refusal (runner, option 2).
	it('shows no error banner when pattern searches are off, and one for every other error', async () => {
		const { ApiError } = await import('$lib/api/client');
		const off = new ApiError(400, 'query_syntax', 'Anything.', { reason: 'regex_off' });
		const first = render(FacetRail, props({ data: null, error: off }));
		expect(screen.queryByTestId('facet-error')).toBeNull();
		expect(screen.queryByRole('alert')).toBeNull();
		expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull();
		first.unmount();
		for (const err of [
			new ApiError(400, 'query_syntax', 'Unexpected end of query.', { field: 'q' }),
			new ApiError(400, 'query_syntax', 'x', { reason: 'something_else' }),
			new ApiError(400, 'bad_request', 'x', { reason: 'regex_off' })
		]) {
			const again = render(FacetRail, props({ data: null, error: err }));
			expect(screen.getByTestId('facet-error')).toBeTruthy();
			expect(screen.getByRole('button', { name: 'Retry' })).toBeTruthy();
			again.unmount();
		}
	});

	// X-results-regex-off-settle: the counts the rail still holds are the last query's, so for this
	// refusal it shows none of them; every other error keeps them under its banner.
	it('shows no counts when pattern searches are off, and keeps them for every other error', async () => {
		const { ApiError } = await import('$lib/api/client');
		const off = new ApiError(400, 'query_syntax', 'Anything.', { reason: 'regex_off' });
		const first = render(FacetRail, props({ error: off }));
		expect(screen.queryByTestId('facet-type-movie-count')).toBeNull();
		expect(screen.queryByTestId('facet-more')).toBeNull();
		expect(screen.getByTestId('facet-rail').textContent?.trim()).toBe('');
		first.unmount();
		for (const err of [
			null,
			new ApiError(400, 'query_syntax', 'Unexpected end of query.', { field: 'q' }),
			new ApiError(400, 'query_syntax', 'x', { reason: 'something_else' }),
			new ApiError(400, 'bad_request', 'x', { reason: 'regex_off' }),
			new ApiError(503, 'unavailable', 'down')
		]) {
			const again = render(FacetRail, props({ error: err }));
			expect(screen.getByTestId('facet-type-movie-count').textContent).toContain('812');
			again.unmount();
		}
	});

	// X-facets-regex-off-settle: when the rail empties under a control that has focus, focus moves to
	// the rail itself, not to the page.
	describe('focus when the rail empties', () => {
		const offError = async () => {
			const { ApiError } = await import('$lib/api/client');
			return new ApiError(400, 'query_syntax', 'Anything.', { reason: 'regex_off' });
		};

		it('moves from a refused Show more to the rail', async () => {
			const view = render(FacetRail, props({ more: new Set(['ext']) }));
			try {
				const more = screen.getByTestId('facet-ext-more');
				more.focus();
				expect(document.activeElement).toBe(more);
				await view.rerender(props({ more: new Set(['ext']), error: await offError() }));
				await tick();
				expect(screen.queryByTestId('facet-ext-more')).toBeNull();
				expect(document.activeElement).toBe(screen.getByTestId('facet-rail'));
			} finally {
				view.unmount();
			}
		});

		// X-facetshost-resubmit: the rail focus lands on is named, with the token focus ring.
		it('lands on a group named Filters, with the token focus ring', async () => {
			const view = render(FacetRail, props({ more: new Set(['ext']) }));
			try {
				screen.getByTestId('facet-ext-more').focus();
				await view.rerender(props({ more: new Set(['ext']), error: await offError() }));
				await tick();
				const rail = screen.getByRole('group', { name: 'Filters' });
				expect(document.activeElement).toBe(rail);
				expect(rail.classList.contains('ls-focus')).toBe(true);
			} finally {
				view.unmount();
			}
		});

		// X-facetshost-resubmit: Retry before any counts clears the error while its request is out, so
		// the banner and its Retry go with nothing left in the rail.
		it('moves from Retry to the rail when Retry goes before any counts', async () => {
			const { ApiError } = await import('$lib/api/client');
			const down = new ApiError(503, 'unavailable', 'down');
			const view = render(FacetRail, props({ data: null, error: down }));
			try {
				const retry = screen.getByRole('button', { name: 'Retry' });
				retry.focus();
				expect(document.activeElement).toBe(retry);
				await view.rerender(props({ data: null, error: null }));
				await tick();
				expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull();
				expect(document.activeElement).toBe(screen.getByRole('group', { name: 'Filters' }));
			} finally {
				view.unmount();
			}
		});

		it('stays on the control while the rail keeps its counts, and leaves focus outside alone', async () => {
			const { ApiError } = await import('$lib/api/client');
			const view = render(FacetRail, props({ more: new Set(['ext']) }));
			const outside = document.createElement('button');
			try {
				const more = screen.getByTestId('facet-ext-more');
				more.focus();
				await view.rerender(
					props({ more: new Set(['ext']), error: new ApiError(503, 'unavailable', 'down') })
				);
				await tick();
				expect(document.activeElement).toBe(more);
				// Focus outside the rail: an emptying rail doesn't take it.
				document.body.append(outside);
				outside.focus();
				await view.rerender(props({ more: new Set(['ext']), error: await offError() }));
				await tick();
				expect(document.activeElement).toBe(outside);
			} finally {
				outside.remove();
				view.unmount();
			}
		});
	});
});
