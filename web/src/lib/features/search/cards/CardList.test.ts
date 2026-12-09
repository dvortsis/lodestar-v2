import { beforeAll, expect, it, vi } from 'vitest';
import { fireEvent, render, screen } from '@testing-library/svelte';
import { stubLayout } from '$lib/ui/lists/testing/layout';
import { hit } from '../results/fixtures';
import CardList from './CardList.svelte';

// The waits below use a 10 s deadline (WAIT), so a test needs longer than vitest's 5 s default.
vi.setConfig({ testTimeout: 30_000 });
beforeAll(() => stubLayout());
/** The standards' deadline for a condition (no fixed sleeps): at least 10 s. */
const WAIT = { timeout: 10_000 };

const hits = vi.hoisted(() => ({ value: [] as unknown[] }));
vi.mock('../results/results.svelte', () => ({
	results: {
		get hits() {
			return hits.value;
		},
		shown: 'q',
		hasMore: false,
		loadingMore: false,
		loadMore: async () => {},
		reload: () => {}
	}
}));
vi.mock('$lib/features/detail/send', () => ({ sendLabel: async () => null, sendHash: vi.fn() }));

// One column here (no `.rp-list` to measure), so ArrowDown on a tile's control moves to the next tile.
it('opens the loaded More menu from ArrowDown on its first item, and stays on the tile', async () => {
	const [a, b] = [hit(1), hit(2)];
	hits.value = [a, b];
	const active = { value: 0 };
	render(CardList, {
		open: () => {},
		get active() {
			return active.value;
		},
		set active(v: number) {
			active.value = v;
		}
	});
	const more = await screen.findByTestId(`result-${a.hash}-more`, {}, WAIT);
	// The first press loads the menu (Bits UI); Escape closes it back onto the loaded trigger.
	await fireEvent.click(more);
	const item = await screen.findByRole('menuitem', { name: 'Open in a new tab' }, WAIT);
	await vi.waitFor(() => expect(document.activeElement).toBe(item), WAIT);
	await fireEvent.keyDown(item, { key: 'Escape' });
	await vi.waitFor(() => expect(screen.queryByRole('menuitem')).toBeNull(), WAIT);
	const trigger = screen.getByTestId(`result-${a.hash}-more`);
	expect(trigger.getAttribute('aria-expanded')).toBe('false');

	const next = screen.getByTestId(`result-${b.hash}`);
	const moved = vi.fn();
	next.addEventListener('focusin', moved);
	trigger.focus();
	await fireEvent.keyDown(trigger, { key: 'ArrowDown' });
	const first = await screen.findByRole('menuitem', { name: 'Open in a new tab' }, WAIT);
	await vi.waitFor(() => expect(document.activeElement).toBe(first), WAIT);
	expect(moved).not.toHaveBeenCalled();
	expect(active.value).toBe(0);
});

// The list's own arrows still act on a tile's controls that don't take the key (Copy magnet).
it('still moves to the next tile on ArrowDown from Copy magnet', async () => {
	const [a, b] = [hit(3), hit(4)];
	hits.value = [a, b];
	render(CardList, { open: () => {}, active: 0 });
	const copy = await screen.findByTestId(`result-${a.hash}-copy`, {}, WAIT);
	await fireEvent.keyDown(copy, { key: 'ArrowDown' });
	await vi.waitFor(
		() => expect(document.activeElement).toBe(screen.getByTestId(`result-${b.hash}`)),
		WAIT
	);
});
