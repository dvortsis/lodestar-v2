import { fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const state = vi.hoisted(() => ({
	search: { q: '', sort: '-discovered' },
	results: {
		status: 'ready' as string,
		hits: [{}] as unknown[],
		total: 1234,
		totalApprox: false
	}
}));
vi.mock('$lib/state/search.svelte', () => ({ DEFAULT_SORT: '-discovered', search: state.search }));
vi.mock('../search/results/results.svelte', () => ({ results: state.results }));
vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$app/state', () => ({ page: { url: new URL('http://x/search') } }));

import AlertFromSearchBar from './AlertFromSearchBar.svelte';

describe('Create alert from this search (U18)', () => {
	beforeEach(() => {
		state.search.q = '';
		state.results.status = 'ready';
		state.results.hits = [{}];
		state.results.total = 1234;
		state.results.totalApprox = false;
	});

	it('with no query it says so and cannot create', () => {
		render(AlertFromSearchBar);
		expect(screen.getByRole('heading', { name: 'Create alert from this search' })).toBeTruthy();
		expect(screen.getByTestId('alert-bar-empty').textContent).toContain('Type a search');
		expect(screen.getByRole('button', { name: 'Create alert' }).hasAttribute('disabled')).toBe(
			true
		);
	});

	it('shows the query and the match count, and opens the dialog with that query', async () => {
		state.search.q = 'nature 4k';
		render(AlertFromSearchBar);
		expect(screen.getByText('nature 4k')).toBeTruthy();
		expect(screen.getByTestId('alert-bar-matches').textContent).toBe('1,234 torrents match now');
		await fireEvent.click(screen.getByRole('button', { name: 'Create alert' }));
		const dialog = await screen.findByRole('dialog', { name: 'Create alert' }, { timeout: 10_000 });
		await waitFor(
			() =>
				expect((dialog.querySelector('[name="q"]') as HTMLInputElement | null)?.value).toBe(
					'nature 4k'
				),
			{ timeout: 10_000 }
		);
	});

	it('says "About" when the server only has an estimate', () => {
		state.search.q = 'a';
		state.results.totalApprox = true;
		render(AlertFromSearchBar);
		expect(screen.getByTestId('alert-bar-matches').textContent).toBe(
			'≈\u00a01.2K torrents match now'
		);
	});

	it('says so when nothing matches', () => {
		state.search.q = 'zzz';
		state.results.hits = [];
		state.results.total = 0;
		render(AlertFromSearchBar);
		expect(screen.getByTestId('alert-bar-matches').textContent).toBe('No torrents match now');
	});

	it('uses the singular for one match', () => {
		state.search.q = 'a';
		state.results.total = 1;
		render(AlertFromSearchBar);
		expect(screen.getByTestId('alert-bar-matches').textContent).toBe('1 torrent matches now');
	});
});
