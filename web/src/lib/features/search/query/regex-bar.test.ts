// RX-2 in the query bar: the pattern's token style, the existing error line for a refused pattern
// (the server's reason, the span marked), and no error while a pattern is still being typed.
import { fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { createSearchState, type Ast } from '$lib/state/search.svelte';

vi.mock('$app/state', async () => ({ page: (await import('./testing.svelte')).testPage }));
vi.mock('$app/navigation', () => ({ goto: vi.fn(), replaceState: vi.fn() }));

import QueryBar from './QueryBar.svelte';
import { testNav, visit } from './testing.svelte';

const json = (body: unknown, status = 200) =>
	new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });

/** The fake server: `/a(b/` is refused as the server refuses it; anything else parses as one word. */
const REFUSED = '/a(b/';
beforeEach(() => {
	visit('/search');
	vi.stubGlobal(
		'fetch',
		vi.fn(async (input: string) => {
			const u = new URL(input, 'http://x');
			if (u.pathname.endsWith('/search')) return json({ canonical: '', hits: [], total: 0 });
			const q = u.searchParams.get('q') ?? '';
			const at = new TextEncoder().encode(q).indexOf(new TextEncoder().encode(REFUSED)[0]!);
			if (q.includes(REFUSED))
				return json(
					{
						error: {
							code: 'query_syntax',
							reason: 'regex_syntax',
							message: 'regex: unclosed group (regex_syntax)',
							field: 'q',
							start: at,
							end: at + REFUSED.length
						}
					},
					400
				);
			const ast: Ast = { op: 'word', field: 'any', word: q.trim() };
			return json({ ast, canonical: q.trim() });
		})
	);
});
afterEach(async () => {
	// Focus starts autocomplete's lazy load: let it finish before the environment goes.
	await Promise.all([import('../assist/Assist.svelte'), import('../assist/recent')]);
	vi.unstubAllGlobals();
});

async function bar() {
	render(QueryBar, { searchState: createSearchState(testNav) });
	const editor = screen.getByRole('combobox', { name: 'Search torrents' });
	await fireEvent.focusIn(editor);
	editor.focus();
	await waitFor(() =>
		expect(document.querySelector('#search-query-message[data-live]')).not.toBeNull()
	);
	return editor;
}
async function typeText(editor: HTMLElement, text: string) {
	editor.textContent = text;
	await fireEvent(
		editor,
		new InputEvent('input', { inputType: 'insertText', data: text.slice(-1) })
	);
}
const message = () => document.getElementById('search-query-message')!;

it('styles a pattern as its own token, `name:` as a field', async () => {
	const editor = await bar();
	await typeText(editor, 'show name:/s\\d\\de\\d\\d/');
	await waitFor(() =>
		expect(editor.querySelector('.qt-regex')?.textContent).toBe('/s\\d\\de\\d\\d/')
	);
	expect(editor.querySelector('.qt-field')?.textContent).toBe('name:');
});

it('shows a refused pattern on the error line with the reason, and marks the pattern', async () => {
	const editor = await bar();
	await typeText(editor, `lantern ${REFUSED}`);
	await fireEvent.keyDown(editor, { key: 'Enter' });
	await waitFor(() => expect(editor.getAttribute('aria-invalid')).toBe('true'));
	expect(message().textContent).toContain('Check your query:');
	expect(message().textContent).toContain('(regex_syntax)');
	expect(editor.querySelector('.qt-error')?.textContent).toBe(REFUSED);
});

it('never flags a pattern still being typed: unclosed, it is plain words', async () => {
	const editor = await bar();
	await typeText(editor, 'lantern /s0[1-9');
	await fireEvent.keyDown(editor, { key: 'Enter' });
	await waitFor(() => expect(fetch).toHaveBeenCalled());
	expect(editor.hasAttribute('aria-invalid')).toBe(false);
	expect(editor.querySelector('.qt-regex')).toBeNull();
});
