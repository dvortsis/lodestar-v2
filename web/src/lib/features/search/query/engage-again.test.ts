// The editor's part fails to load at the first interaction. Enter asks for it again and is then
// carried out. In a file of its own: the failure is a mock of the whole module. In a browser this
// depends on the version (web/e2e/README.md), so it can't be an e2e test.
import { fireEvent, render, screen } from '@testing-library/svelte';
import { afterEach, expect, it, vi } from 'vitest';
import { createSearchState } from '$lib/state/search.svelte';

vi.mock('$app/state', async () => ({ page: (await import('./testing.svelte')).testPage }));
vi.mock('$app/navigation', () => ({ goto: vi.fn(), replaceState: vi.fn() }));
const chunk = vi.hoisted(() => ({ asked: 0, fails: true }));
vi.mock('./Live.svelte', async (original) => {
	chunk.asked++;
	if (chunk.fails) throw new TypeError('Failed to fetch dynamically imported module');
	return original();
});

import QueryBar from './QueryBar.svelte';
import { navCalls, testNav, visit } from './testing.svelte';

afterEach(() => vi.unstubAllGlobals());

it('Enter asks again for an editor that failed to load, and then searches', async () => {
	vi.stubGlobal(
		'fetch',
		vi.fn(
			async () =>
				new Response(
					JSON.stringify({ ast: { op: 'word', field: 'any', word: 'fox' }, canonical: 'fox' }),
					{ headers: { 'Content-Type': 'application/json' } }
				)
		)
	);
	visit('/search');
	render(QueryBar, { searchState: createSearchState(testNav) });
	const editor = screen.getByRole('combobox', { name: 'Search torrents' });
	await fireEvent.focusIn(editor);
	const message = () => document.getElementById('search-query-message')!.textContent;
	await vi.waitFor(() => expect(message()).toContain('Reload the page'), { timeout: 10_000 });
	const asked = chunk.asked;
	chunk.fails = false;
	editor.textContent = 'fox';
	await fireEvent.keyDown(editor, { key: 'Enter' });
	await vi.waitFor(() => expect(navCalls.at(-1)).toEqual({ url: '/search?q=fox', push: true }), {
		timeout: 10_000
	});
	expect(chunk.asked).toBeGreaterThan(asked);
	expect(message()?.trim()).toBe('');
});
