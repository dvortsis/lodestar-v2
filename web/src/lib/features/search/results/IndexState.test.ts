// The "still growing" banner never shows a rate that would read "+0/h" (S-search-recover-ui).
import { render, screen } from '@testing-library/svelte';
import { expect, it, vi } from 'vitest';
import { m } from '$lib/paraglide/messages.js';

vi.mock('./results.svelte', () => ({ results: { status: 'ready' } }));
const { default: IndexState } = await import('./IndexState.svelte');

const figures = (growth_per_hour: number | null) => ({
	cold_start: false,
	growing: true,
	growth_hours: 24,
	growth_per_hour,
	rebuild: null,
	searchable_torrents: 5_000,
	unavailable: [],
	updated_at: 0
});
const shown = (rate: number | null) => {
	const { unmount } = render(IndexState, {
		banner: { kind: 'growing' } as never,
		state: figures(rate),
		focusBar: () => {}
	});
	const text = screen.getByTestId('results-cold-start').textContent ?? '';
	unmount();
	return text;
};

it('leaves the rate out for null, 0 and under 1 per hour', () => {
	for (const rate of [null, 0, 0.5]) expect(shown(rate)).not.toContain('/h');
});

it('shows the rate from 1 per hour', () => {
	expect(shown(2104.5)).toContain('/h');
});

it('says the count is of searchable torrents, the index total (X-hidden-count)', () => {
	expect(shown(null)).toBe('Index still growing: 5,000 searchable in all.');
	expect(shown(2104.5)).toMatch(/^Index still growing: 5,000 searchable in all, \+/);
});

it('says in words that the "in all" count includes torrents a search leaves out', () => {
	const { unmount } = render(IndexState, {
		banner: { kind: 'growing' } as never,
		state: figures(null),
		focusBar: () => {}
	});
	const note = screen.getByTestId('results-growing-note');
	expect(note.textContent).toBe(
		"Includes torrents a search leaves out: unverified ones, ones a filter rule hid, and Adult while it's hidden."
	);
	expect(note.className).toContain('sr-only');
	expect(screen.getByTestId('results-cold-start').getAttribute('aria-describedby')).toBe(note.id);
	expect(note.closest('[role="status"]')).toBeNull();
	unmount();
});

const recheck = (gate: { phase: number; progress?: number }) => {
	const { unmount } = render(IndexState, {
		banner: { kind: 'recheck', gate },
		state: figures(2104.5),
		focusBar: () => {}
	});
	const text = screen.getByTestId('results-recheck').textContent;
	expect(screen.queryByTestId('results-cold-start')).toBeNull(); // one line at a time
	unmount();
	return text;
};

it('says stored torrents are being checked again, in the words Insights uses', () => {
	const first = m.insights_overview_exc_filter_core_gate_1();
	expect(recheck({ phase: 1 })).toBe(first);
	expect(recheck({ phase: 2 })).toBe(first); // no share yet
	expect(recheck({ phase: 2, progress: 0.42 })).toBe(
		m.insights_overview_exc_filter_core_gate_2({ percent: '42%' })
	);
	expect(recheck({ phase: 2, progress: 0 })).toContain('0%');
});
