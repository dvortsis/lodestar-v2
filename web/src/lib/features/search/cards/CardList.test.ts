import { afterEach, beforeAll, expect, it, vi } from 'vitest';
import { fireEvent, render, screen } from '@testing-library/svelte';
import { stubLayout } from '$lib/ui/lists/testing/layout';
import { hit } from '../results/fixtures';
import CardList from './CardList.svelte';

// Each test chains several waits of the standards' 10 s deadline (WAIT): room for all of them, so a
// slow run fails on what a wait saw rather than on the test's own timeout.
vi.setConfig({ testTimeout: 90_000 });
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
// jsdom has no layout, so the column count is set here: the list reads it from its `.rp-list` host.
const cols = vi.hoisted(() => ({ value: 2 }));
vi.mock('./cards', async (actual) => ({
	...(await actual<typeof import('./cards')>()),
	observeColumns: (_el: HTMLElement, set: (n: number) => void) => (set(cols.value), () => {})
}));

/** The Cards list in an `.rp-list` host, `n` tiles of `cols.value` columns; `active` follows the binding. */
function cards(n: number) {
	const list = Array.from({ length: n }, (_, i) => hit(i + 1));
	hits.value = list;
	const active = { value: 0 };
	const host = document.body.appendChild(document.createElement('div'));
	host.className = 'rp-list';
	render(CardList, {
		target: host,
		props: {
			open: () => {},
			get active() {
				return active.value;
			},
			set active(v: number) {
				active.value = v;
			}
		}
	});
	return { list, active, tile: (i: number) => screen.getByTestId(`result-${list[i]!.hash}`) };
}
afterEach(() => document.querySelectorAll('.rp-list').forEach((el) => el.remove()));

const firstItem = () => screen.findByRole('menuitem', { name: 'Open in a new tab' }, WAIT);

/** Loads the tile's menu with a press, then closes it with Escape: its More is Bits UI's trigger now. */
async function loaded(hash: string) {
	await fireEvent.click(await screen.findByTestId(`result-${hash}-more`, {}, WAIT));
	const item = await firstItem();
	await vi.waitFor(() => expect(document.activeElement).toBe(item), WAIT);
	await fireEvent.keyDown(item, { key: 'Escape' });
	await vi.waitFor(() => expect(screen.queryByRole('menuitem')).toBeNull(), WAIT);
	const trigger = screen.getByTestId(`result-${hash}-more`);
	expect(trigger.getAttribute('aria-expanded')).toBe('false');
	trigger.focus();
	return trigger;
}

/** Records focus reaching any tile but `keep`: the list's ArrowDown would move to the next row. */
function watchTiles(keep: number, tile: (i: number) => HTMLElement, n: number) {
	const moved = vi.fn();
	for (let i = 0; i < n; i++) if (i !== keep) tile(i).addEventListener('focusin', moved);
	return moved;
}

it('opens the loaded More menu from ArrowDown on its first item, and stays on the tile', async () => {
	const { list, active, tile } = cards(4);
	const trigger = await loaded(list[0]!.hash);
	const moved = watchTiles(0, tile, 4);
	await fireEvent.keyDown(trigger, { key: 'ArrowDown' });
	const first = await firstItem();
	await vi.waitFor(() => expect(document.activeElement).toBe(first), WAIT);
	expect(moved).not.toHaveBeenCalled();
	expect(active.value).toBe(0);
});

it('opens More from ArrowDown before the menu has loaded, and stays on the tile', async () => {
	const { list, active, tile } = cards(4);
	const more = await screen.findByTestId(`result-${list[0]!.hash}-more`, {}, WAIT);
	more.focus();
	const moved = watchTiles(0, tile, 4);
	await fireEvent.keyDown(more, { key: 'ArrowDown' });
	const first = await firstItem();
	await vi.waitFor(() => expect(document.activeElement).toBe(first), WAIT);
	expect(moved).not.toHaveBeenCalled();
	expect(active.value).toBe(0);
});

// The keys the loaded trigger doesn't take are still the list's: from tile 3 (row 2, column 1) of four.
it('moves between tiles on the other arrows from the loaded More', async () => {
	const { list, active, tile } = cards(4);
	const trigger = await loaded(list[2]!.hash);
	for (const [key, to] of [
		['ArrowUp', 0],
		['ArrowRight', 3],
		['ArrowLeft', 1]
	] as const) {
		trigger.focus();
		await vi.waitFor(() => expect(active.value).toBe(2), WAIT);
		await fireEvent.keyDown(trigger, { key });
		await vi.waitFor(() => expect(document.activeElement).toBe(tile(to)), WAIT);
		expect(active.value).toBe(to);
		expect(screen.queryByRole('menuitem')).toBeNull();
	}
});

it('still moves down a row on ArrowDown from Copy magnet', async () => {
	const { list, active, tile } = cards(4);
	const copy = await screen.findByTestId(`result-${list[0]!.hash}-copy`, {}, WAIT);
	await fireEvent.keyDown(copy, { key: 'ArrowDown' });
	await vi.waitFor(() => expect(document.activeElement).toBe(tile(2)), WAIT);
	expect(active.value).toBe(2);
});
