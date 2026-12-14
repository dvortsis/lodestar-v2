// SRC-06: a running source the source is holding back, or whose last poll gave nothing, says so in
// its row: icon and text in the pill, and when the hold ends, never colour alone.
import { describe, expect, it } from 'vitest';
import { render, screen } from '@testing-library/svelte';
import SourceRow from './SourceRow.svelte';
import { dht, source } from './fixtures';

const row = (health: Partial<typeof dht.health>) =>
	render(SourceRow, {
		source: source({
			id: 7,
			name: 'Nyaa',
			enabled: true,
			state: 'enabled',
			health: { ...dht.health, ...health }
		}),
		busy: false,
		onenable: async () => true,
		onpriority: async () => true,
		onsetup: () => {},
		onpurge: () => {},
		onsettings: () => {}
	});

describe('a source held back by its source', () => {
	it('shows blocked, until when, and why the last check failed', () => {
		row({ pacing: { state: 'blocked', until: 1792680000 }, last_failure: 'http_status' });
		const pill = screen.getByTestId('source-7-status');
		expect(pill.dataset.status).toBe('blocked');
		expect(pill.textContent).toContain('Blocked by the source');
		expect(screen.getByTestId('source-7-pacing').textContent).toMatch(/until .*2026/);
		expect(screen.getByTestId('source-7-last-failure').textContent).toContain(
			'the source answered with an error'
		);
	});

	it('shows waiting after failures', () => {
		row({ pacing: { state: 'backing_off', until: 1792680000 } });
		expect(screen.getByTestId('source-7-status').dataset.status).toBe('backing_off');
		expect(screen.getByTestId('source-7-pacing').textContent).toContain('tries again after');
	});

	it('shows nothing extra when all is well, or once it stopped', () => {
		row({});
		expect(screen.getByTestId('source-7-status').dataset.status).toBe('running');
		expect(screen.queryByTestId('source-7-pacing')).toBeNull();
		expect(screen.queryByTestId('source-7-last-failure')).toBeNull();
	});

	it('words a failure even while ready', () => {
		row({ last_failure: 'no_items' });
		expect(screen.getByTestId('source-7-last-failure').textContent).toContain(
			'nothing on the page could be used'
		);
	});
});
