import { configure, render, screen, waitFor } from '@testing-library/svelte';
import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import type { components } from '$lib/api/schema';
import { stubLayout } from '$lib/ui/lists/testing/layout';

// Waits are conditions with a 10 s deadline (CLAUDE.md); the test's own limit must exceed it.
vi.setConfig({ testTimeout: 20_000 });

vi.mock('$app/state', async () => ({
	page: (await import('../query/testing.svelte')).testPage
}));
vi.mock('$app/navigation', () => ({ goto: vi.fn(), replaceState: vi.fn(), pushState: vi.fn() }));

const get = vi.hoisted(() => vi.fn());
vi.mock('$lib/api/client', async (original) => ({
	...(await original<typeof import('$lib/api/client')>()),
	api: { get, post: vi.fn() }
}));

// The shell's status, replaced by a reactive stand-in whose rebuild snapshot the test sets.
vi.mock('$lib/shell/status.svelte', async () => ({
	shellStatus: (await import('./testing.svelte')).testStatus
}));

// The event stream, replaced by a stand-in that hands `crawler` snapshots to the panel's listener
// (X-index-ready-partial); other topics are never sent.
type Crawler = (d: { searchable?: number | null }) => void;
const crawler = vi.hoisted(() => new Set<Crawler>());
vi.mock('$lib/state/events.svelte', async (original) => ({
	...(await original<typeof import('$lib/state/events.svelte')>()),
	events: {
		on: (topic: string, fn: Crawler) => {
			if (topic !== 'crawler') return () => {};
			crawler.add(fn);
			return () => crawler.delete(fn);
		}
	}
}));
const snapshot = (searchable: number) => crawler.forEach((fn) => fn({ searchable }));

// The key registry and S-detail's commands load after mount; the panel's tests don't use them.
vi.mock('$lib/keys', () => ({ keys: { register: () => () => {} } }));
vi.mock('$lib/features/detail/commands', () => ({ registerDetailCommands: async () => {} }));

const { default: ResultsPanel } = await import('./ResultsPanel.svelte');
const { default: Home } = await import('../home/Home.svelte');
const { visit } = await import('../query/testing.svelte');
const { setRebuild } = await import('./testing.svelte');

beforeAll(() => stubLayout(600, 1000));

type Figures = components['schemas']['SearchIndexState'];
const figures = (searchable: number | null, over: Partial<Figures> = {}): Figures => ({
	cold_start: false,
	growing: false,
	growth_hours: 24,
	growth_per_hour: null,
	rebuild: null,
	searchable_torrents: searchable ?? 0,
	unavailable: [],
	updated_at: 0,
	...over
});
const saved = (id: number) => ({ id, name: `Saved ${id}`, q: `q${id}`, sort: null });

function serve(s: Figures, list: unknown[] = []) {
	get.mockImplementation(async (path: string) => {
		if (path === '/search/state') return s;
		if (path === '/saved-searches') return list;
		throw new Error(`unexpected GET ${path}`);
	});
}

// Waits are conditions with a 10 s deadline (CLAUDE.md), not the 1 s default.
configure({ asyncUtilTimeout: 10_000 });

// The panel's lazy imports, as ResultsPanel.group and .query await them, plus the live extras and
// the index banner. This file's tests render no rows, so the row-only chunks load here on purpose:
// whatever the panel starts lands before the file ends, never mid-teardown.
afterAll(async () => {
	await Promise.all([
		import('$lib/features/detail/open'),
		import('$lib/features/detail/commands'),
		import('./RowActions.svelte'),
		import('./commands'),
		import('$lib/keys'),
		import('../collapse/rows'),
		import('../table/ResultsTable.svelte'),
		import('../live/extras'),
		import('./IndexState.svelte')
	]);
});

beforeEach(() => {
	get.mockReset();
	crawler.clear();
	setRebuild(null);
	visit('/search');
});

describe('ResultsPanel, the bare page', () => {
	it('says how many torrents there are, with examples and up to five saved searches', async () => {
		serve(figures(2_400_000), [1, 2, 3, 4, 5, 6].map(saved));
		render(ResultsPanel, { focusBar: () => {}, Home });
		await waitFor(() =>
			expect(screen.getByTestId('results-empty-title').textContent?.trim()).toBe(
				'Search 2,400,000 searchable torrents'
			)
		);
		await waitFor(() =>
			expect(screen.getByTestId('results-saved').querySelectorAll('a')).toHaveLength(5)
		);
		expect(
			screen.getByTestId('results-empty').querySelectorAll('.rp-examples')[0]!.children
		).toHaveLength(3);
	});

	it('does without the figures when they fail to load', async () => {
		get.mockRejectedValue(new Error('down'));
		render(ResultsPanel, { focusBar: () => {}, Home });
		await waitFor(() => expect(get).toHaveBeenCalledTimes(2));
		await waitFor(() =>
			expect(screen.getByTestId('results-empty-title').textContent?.trim()).toBe('Search torrents')
		);
	});

	it('shows a rebuild in progress, and hides it once done', async () => {
		serve(figures(10));
		render(ResultsPanel, { focusBar: () => {}, Home });
		const event = { done: 1200, total: 4000, error: null, from: 'a', to: 'b', unavailable: [] };
		setRebuild({ ...event, phase: 'building' });
		await waitFor(() =>
			expect(screen.getByTestId('results-rebuilding').textContent).toContain('1,200 of 4,000')
		);
		setRebuild({ ...event, phase: 'done' });
		await waitFor(() => expect(screen.queryByTestId('results-rebuilding')).toBeNull());
	});

	it('reads /search/state once per visit, and again when a rebuild changes phase', async () => {
		serve(figures(10));
		const reads = () => get.mock.calls.filter(([path]) => path === '/search/state').length;
		render(ResultsPanel, { focusBar: () => {}, Home });
		await waitFor(() => expect(reads()).toBe(1));
		const event = { done: 1, total: 4, error: null, from: 'a', to: 'b', unavailable: [] };
		setRebuild({ ...event, phase: 'building' });
		await waitFor(() => expect(reads()).toBe(2));
		setRebuild({ ...event, phase: 'building', done: 2 }); // progress is not a new phase
		setRebuild({ ...event, phase: 'done' });
		await waitFor(() => expect(reads()).toBe(3));
	});

	it('says the index is still loading, follows it as it fills, and drops it once caught up', async () => {
		const loading = (n: number, total_approx = false) =>
			figures(n, { catching_up: { searchable: n, total: 200_000, total_approx } });
		// Before the server's count lands, the total is an upper bound: "≈".
		let now = loading(84_210, true);
		get.mockImplementation(async (path: string) => {
			if (path === '/search/state') return now;
			if (path === '/saved-searches') return [];
			throw new Error(`unexpected GET ${path}`);
		});
		const reads = () => get.mock.calls.filter(([path]) => path === '/search/state').length;
		render(ResultsPanel, { focusBar: () => {}, Home });
		await waitFor(() =>
			expect(screen.getByTestId('results-loading').textContent).toContain(
				'84,210 of ≈\u00a0200,000'
			)
		);
		await waitFor(() => expect(crawler.size).toBe(1));
		// A snapshot with the same count reads nothing; a new count reads the state again.
		snapshot(84_210);
		expect(reads()).toBe(1);
		now = loading(150_000);
		snapshot(150_000);
		await waitFor(() =>
			expect(screen.getByTestId('results-loading').textContent).toContain('150,000 of 200,000')
		);
		now = figures(200_000);
		snapshot(200_000);
		await waitFor(() => expect(screen.queryByTestId('results-loading')).toBeNull());
		// Caught up: the panel stops listening.
		await waitFor(() => expect(crawler.size).toBe(0));
		expect(reads()).toBe(3);
	});

	it('shows the full-page state on a cold start', async () => {
		serve(figures(120, { cold_start: true, growing: true }));
		render(ResultsPanel, { focusBar: () => {}, Home });
		await waitFor(() => expect(screen.getByTestId('results-cold-page')).toBeTruthy());
	});

	it('calls the bar on “Start typing”', async () => {
		serve(figures(null));
		const focusBar = vi.fn();
		render(ResultsPanel, { focusBar, Home });
		(await screen.findByRole('button', { name: 'Start typing' })).click();
		expect(focusBar).toHaveBeenCalled();
	});
});
