// SRC-06: a running source the source is holding back, or whose last poll gave nothing, says so in
// its row: icon and text in the pill, and when the hold ends, never colour alone.
import { describe, expect, it } from 'vitest';
import { configure, render, screen } from '@testing-library/svelte';
import SourceRow from './SourceRow.svelte';
import { dht, source } from './fixtures';

configure({ asyncUtilTimeout: 10_000 });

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
	it('shows held back, until when, and why the last check failed', async () => {
		row({
			pacing: { all: true, state: 'blocked', until: 1792680000 },
			last_failure: 'http_status'
		});
		const pill = screen.getByTestId('source-7-status');
		expect(pill.dataset.status).toBe('blocked');
		expect(pill.textContent).toContain('Held back by the source');
		expect((await screen.findByTestId('source-7-pacing')).textContent).toMatch(/until .*2026/);
		expect(screen.getByTestId('source-7-last-failure').textContent).toContain(
			'the source answered with an error'
		);
	});

	it('shows waiting after failures', async () => {
		row({ pacing: { all: true, state: 'backing_off', until: 1792680000 } });
		expect(screen.getByTestId('source-7-status').dataset.status).toBe('backing_off');
		expect((await screen.findByTestId('source-7-pacing')).textContent).toContain(
			'tries again after'
		);
	});

	it('says when only some of its feeds are held, and stays running', async () => {
		row({ pacing: { all: false, state: 'blocked', until: 1792680000 } });
		expect(screen.getByTestId('source-7-status').dataset.status).toBe('running');
		expect((await screen.findByTestId('source-7-pacing')).textContent).toContain(
			'The rest are still checked'
		);
	});

	it('shows nothing extra when all is well, or once it stopped', () => {
		row({});
		expect(screen.getByTestId('source-7-status').dataset.status).toBe('running');
		expect(screen.queryByTestId('source-7-pacing')).toBeNull();
		expect(screen.queryByTestId('source-7-last-failure')).toBeNull();
	});

	it('words a failure even while ready', async () => {
		row({ last_failure: 'no_items' });
		expect((await screen.findByTestId('source-7-last-failure')).textContent).toContain(
			'nothing on the page could be used'
		);
	});
});
