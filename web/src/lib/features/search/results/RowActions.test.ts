import { expect, it, vi } from 'vitest';
import { fireEvent, render, screen } from '@testing-library/svelte';
import { toasts } from '$lib/ui/feedback/toasts.svelte';
import RowActions from './RowActions.svelte';
import { hit } from './fixtures';

const label = vi.hoisted(() => ({ value: null as string | null }));
const sendHash = vi.hoisted(() => vi.fn());
vi.mock('$lib/features/detail/send', () => ({ sendLabel: async () => label.value, sendHash }));

// The magnet chunk fails to load: Copy magnet says so instead of staying silent.
vi.mock('$lib/features/detail/magnet', () => {
	throw new Error('chunk failed');
});

it('toasts an error when the magnet chunk fails to load', async () => {
	render(RowActions, { hit: hit(1), density: 'comfortable', testid: 'r' });
	screen.getByTestId('r-copy').click();
	await vi.waitFor(() => expect(toasts.items).toHaveLength(1), { timeout: 10_000 });
	expect(toasts.items.map((t) => [t.kind, t.text])).toEqual([
		['error', "Lodestar didn't answer. Check that it's running, then try again."]
	]);
});

it('adds "Send to <client>" to More only with a client, and sends the row’s hash', async () => {
	label.value = 'Send to qBittorrent';
	const h = hit(1);
	render(RowActions, { hit: h, density: 'comfortable', testid: 'r' });
	await fireEvent.click(screen.getByTestId('r-more'));
	const item = await screen.findByRole(
		'menuitem',
		{ name: 'Send to qBittorrent' },
		{ timeout: 10_000 }
	);
	await fireEvent.click(item);
	await vi.waitFor(() => expect(sendHash).toHaveBeenCalledExactlyOnceWith(h.hash), {
		timeout: 10_000
	});
});

it('has no Send item without a client', async () => {
	label.value = null;
	render(RowActions, { hit: hit(1), density: 'comfortable', testid: 'r2' });
	await fireEvent.click(screen.getByTestId('r2-more'));
	await screen.findByRole('menuitem', { name: 'Open in a new tab' }, { timeout: 10_000 });
	await vi.dynamicImportSettled();
	expect(screen.queryByRole('menuitem', { name: /Send to/ })).toBeNull();
});

// The list's own keys never see the placeholder's ArrowDown (before the menu has loaded): in Cards it
// would move focus to the next row of tiles, which closes the menu it just opened.
function listKeys() {
	const seen = vi.fn();
	document.addEventListener('keydown', seen);
	return { seen, stop: () => document.removeEventListener('keydown', seen) };
}

it('opens More from ArrowDown before the menu has loaded, on its first item', async () => {
	label.value = null;
	render(RowActions, { hit: hit(1), density: 'comfortable', testid: 'r3' });
	const more = screen.getByTestId('r3-more');
	more.focus();
	const keys = listKeys();
	await fireEvent.keyDown(more, { key: 'ArrowDown' });
	keys.stop();
	const first = await screen.findByRole(
		'menuitem',
		{ name: 'Open in a new tab' },
		{ timeout: 10_000 }
	);
	await vi.waitFor(() => expect(document.activeElement).toBe(first), { timeout: 10_000 });
	expect(keys.seen).not.toHaveBeenCalled();
});

// After the first press has loaded the menu, ArrowDown goes to Bits UI's own trigger, which opens it on
// its first item too. The key reaches the list, marked as taken (`defaultPrevented`): Cards leaves it.
it('opens the loaded More from ArrowDown on its first item, the key marked as taken', async () => {
	label.value = null;
	render(RowActions, { hit: hit(1), density: 'comfortable', testid: 'r4' });
	await fireEvent.click(screen.getByTestId('r4-more'));
	const item = await screen.findByRole(
		'menuitem',
		{ name: 'Open in a new tab' },
		{ timeout: 10_000 }
	);
	await vi.waitFor(() => expect(document.activeElement).toBe(item), { timeout: 10_000 });
	await fireEvent.keyDown(item, { key: 'Escape' });
	await vi.waitFor(() => expect(screen.queryByRole('menuitem')).toBeNull(), { timeout: 10_000 });
	const trigger = screen.getByTestId('r4-more');
	trigger.focus();
	const keys = listKeys();
	await fireEvent.keyDown(trigger, { key: 'ArrowDown' });
	keys.stop();
	expect(keys.seen).toHaveBeenCalledOnce();
	expect((keys.seen.mock.calls[0]![0] as KeyboardEvent).defaultPrevented).toBe(true);
	const first = await screen.findByRole(
		'menuitem',
		{ name: 'Open in a new tab' },
		{ timeout: 10_000 }
	);
	await vi.waitFor(() => expect(document.activeElement).toBe(first), { timeout: 10_000 });
}, 60_000); // four chained 10 s waits
