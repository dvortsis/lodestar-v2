// RX-2: the time-budget banner, from the results' `stoppedAfter` (the API's `stopped_after_secs`).
import { render, screen } from '@testing-library/svelte';
import { beforeEach, expect, it, vi } from 'vitest';

const results = vi.hoisted(() => ({ status: 'ready', stoppedAfter: 0 }));
vi.mock('./results.svelte', () => ({ results }));
const { default: IndexState } = await import('./IndexState.svelte');

const show = () => render(IndexState, { banner: null, state: null, focusBar: () => {} });

beforeEach(() => {
	results.stoppedAfter = 0;
	results.status = 'ready';
});

it('says the search stopped, after the budget the API names, as a warning', () => {
	results.stoppedAfter = 2;
	show();
	const body = screen.getByTestId('results-regex-stopped');
	expect(body.textContent).toBe(
		'Showing what matched so far. Narrow the pattern for a full count.'
	);
	const banner = body.closest('[role="status"]')!;
	// The number has its testid, and goes through the formatter.
	expect(screen.getByTestId('results-regex-stopped-after').textContent?.trim()).toBe(
		'Stopped after 2 s'
	);
	// Status is never colour alone: the banner names its kind for assistive tech too.
	expect(banner.textContent).toMatch(/warning/i);
});

it('takes the seconds from the API, never a copy of its own', () => {
	results.stoppedAfter = 5;
	show();
	expect(screen.getByRole('status').textContent).toContain('Stopped after 5 s');
});

it('shows nothing when the search finished', () => {
	show();
	expect(screen.queryByTestId('results-regex-stopped')).toBeNull();
});

it('never shows an earlier query’s stop over a new one loading or failing', () => {
	results.stoppedAfter = 2;
	for (const status of ['loading', 'error', 'empty']) {
		results.status = status;
		const { unmount } = show();
		expect(screen.queryByTestId('results-regex-stopped'), status).toBeNull();
		unmount();
	}
});
