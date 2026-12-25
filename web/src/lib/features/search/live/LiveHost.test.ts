import { expect, it, vi } from 'vitest';
import { fireEvent, render, screen } from '@testing-library/svelte';

const state = vi.hoisted(() => ({
	fresh: 0,
	reload: vi.fn(async () => {}),
	reset: vi.fn(),
	follow: vi.fn(),
	deps: undefined as undefined | { paused: () => boolean },
	selection: { mode: false, count: 0 }
}));
vi.mock('../bulk/selection.svelte', () => ({ selection: state.selection }));
vi.mock('./live.svelte', () => ({
	createLive: (deps: { paused: () => boolean }) => ({
		_: (state.deps = deps),
		get fresh() {
			return state.fresh;
		},
		start: () => () => {},
		follow: state.follow,
		reset: state.reset
	})
}));
// An answer from the top gives `query` a new object, as the real store does.
vi.mock('../results/results.svelte', async () => {
	const { SvelteMap } = await import('svelte/reactivity');
	const kept = new SvelteMap([['query', { sort: 'first' }]]);
	state.reload.mockImplementation(async () => void kept.set('query', { sort: 'again' }));
	return {
		results: {
			shown: 'k',
			status: 'ready',
			reload: state.reload,
			get query() {
				return kept.get('query');
			}
		}
	};
});

const { default: LiveHost } = await import('./LiveHost.svelte');
const moveTo = vi.fn();
const list = () => ({ moveTo });

it('shows nothing until results are new, and Show reloads from the top', async () => {
	const { unmount } = render(LiveHost, { list });
	expect(screen.queryByTestId('results-live')).toBeNull();
	unmount();

	state.fresh = 1;
	render(LiveHost, { list });
	expect(screen.getByTestId('results-live').textContent).toBe('1 new result');
	expect(state.follow).toHaveBeenLastCalledWith({ sort: 'first' }, true);
	state.reset.mockClear();
	await fireEvent.click(screen.getByTestId('results-live-show'));
	// The answer registers again, so the count starts from 0.
	await vi.waitFor(() => expect(state.follow).toHaveBeenLastCalledWith({ sort: 'again' }, true), {
		timeout: 10_000
	});
	expect(state.reset).toHaveBeenCalledTimes(1);
	await vi.waitFor(() => expect(state.reload).toHaveBeenCalledTimes(1), { timeout: 10_000 });
	// The list owns its active row and focus after Show.
	await vi.waitFor(() => expect(moveTo).toHaveBeenCalledWith(0), { timeout: 10_000 });
});

it('counts with the locale formatter', () => {
	state.fresh = 1240;
	render(LiveHost, { list });
	expect(screen.getByTestId('results-live').textContent).toBe('1,240 new results');
	expect(screen.getByRole('button', { name: 'Show 1,240 new results' })).toBeTruthy();
});

it('names one new result as one', () => {
	state.fresh = 1;
	render(LiveHost, { list });
	expect(screen.getByRole('button', { name: 'Show 1 new result' })).toBeTruthy();
});

it('pauses polling while a selection is held or the list is scrolled deep', () => {
	state.fresh = 0;
	render(LiveHost, { list });
	const paused = () => state.deps!.paused();
	expect(paused()).toBe(false);
	state.selection.mode = true;
	expect(paused()).toBe(true);
	state.selection.mode = false;
	state.selection.count = 2;
	expect(paused()).toBe(true);
	state.selection.count = 0;

	const grid = document.createElement('div');
	grid.id = 'results';
	grid.innerHTML = '<div role="grid"></div>';
	document.body.append(grid);
	// The page scrolls the list: deep is two windows of rows above the window's top.
	const g = grid.querySelector<HTMLElement>('[role="grid"]')!;
	const at = (top: number) => (g.getBoundingClientRect = () => new DOMRect(0, top, 500, 9000));
	at(300); // the page's top
	expect(paused()).toBe(false);
	at(-2 * innerHeight);
	expect(paused()).toBe(false);
	at(-2 * innerHeight - 1);
	expect(paused()).toBe(true);
	at(300); // back up
	expect(paused()).toBe(false);
	grid.remove();
});
