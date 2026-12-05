// RX-2 in the query bar: the pattern's token style, the existing error line for a refused pattern
// (the server's reason, the span marked), and no error while a pattern is still being typed.
import { fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { tick } from 'svelte';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { createSearchState, type Ast } from '$lib/state/search.svelte';

vi.mock('$app/state', async () => ({ page: (await import('./testing.svelte')).testPage }));
vi.mock('$app/navigation', () => ({ goto: vi.fn(), replaceState: vi.fn() }));

import QueryBar from './QueryBar.svelte';
import { testNav, testPage, visit } from './testing.svelte';

const json = (body: unknown, status = 200) =>
	new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });

/** The fake server: `/a(b/` is refused as the server refuses it; anything else parses as one word. */
const REFUSED = '/a(b/';
let answered = 0; // parses answered with the unclosed-group error
beforeEach(() => {
	answered = 0;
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
			// An unclosed pattern is words, so `(` in it is a group the server finds unclosed.
			const paren = q.indexOf('(');
			if (paren >= 0 && !q.includes(')')) {
				answered++;
				return json(
					{
						error: {
							code: 'query_syntax',
							message: "missing ')'",
							field: 'q',
							start: new TextEncoder().encode(q.slice(0, paren)).length,
							end: new TextEncoder().encode(q.slice(0, paren)).length + 1
						}
					},
					400
				);
			}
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
	await wait(() =>
		expect(document.querySelector('#search-query-message[data-live]')).not.toBeNull()
	);
	return editor;
}
async function typeText(editor: HTMLElement, text: string) {
	editor.textContent = text;
	// The caret at the end of what was typed, as a browser leaves it.
	const sel = document.getSelection()!;
	sel.removeAllRanges();
	const r = document.createRange();
	r.selectNodeContents(editor);
	r.collapse(false);
	sel.addRange(r);
	await fireEvent(
		editor,
		new InputEvent('input', { inputType: 'insertText', data: text.slice(-1) })
	);
}
const message = () => document.getElementById('search-query-message')!;
/** Waits for a condition, with a 10 s deadline (runner/standards.md §2): the lazy chunks can be slow. */
const wait = <T>(check: () => T) => waitFor(check, { timeout: 10_000 });

it('styles a pattern as its own token, `name:` as a field', async () => {
	const editor = await bar();
	await typeText(editor, 'show name:/s\\d\\de\\d\\d/');
	await wait(() => expect(editor.querySelector('.qt-regex')?.textContent).toBe('/s\\d\\de\\d\\d/'));
	expect(editor.querySelector('.qt-field')?.textContent).toBe('name:');
});

it('shows a refused pattern on the error line with the reason, and marks the pattern', async () => {
	const editor = await bar();
	await typeText(editor, `lantern ${REFUSED}`);
	await fireEvent.keyDown(editor, { key: 'Enter' });
	await wait(() => expect(editor.getAttribute('aria-invalid')).toBe('true'));
	expect(message().textContent).toContain('Check your query:');
	expect(message().textContent).toContain('(regex_syntax)');
	expect(editor.querySelector('.qt-error')?.textContent).toBe(REFUSED);
});

it('never flags a pattern still being typed: unclosed, it is plain words', async () => {
	const editor = await bar();
	await typeText(editor, 'lantern /s0[1-9');
	await fireEvent.keyDown(editor, { key: 'Enter' });
	await wait(() => expect(fetch).toHaveBeenCalled());
	expect(editor.hasAttribute('aria-invalid')).toBe(false);
	expect(editor.querySelector('.qt-regex')).toBeNull();
});

it('holds an error back while a pattern is being typed, and shows it on Enter', async () => {
	// A recent search opens autocomplete's list on focus: proof it has loaded and reports the caret.
	localStorage.setItem('lodestar.search.recent', JSON.stringify(['lantern']));
	const editor = await bar();
	await wait(() => expect(editor.getAttribute('aria-controls')).toBeTruthy());
	await typeText(editor, 'lantern /(720|1080'); // the guide's own pattern, half typed
	// The parse has answered with its error and the debounce has written the text to the URL, which
	// is when an error would show: still none while the caret is in the pattern.
	await wait(() => {
		expect(answered).toBeGreaterThan(0);
		expect(testPage.url.searchParams.get('q')).toBe('lantern /(720|1080');
	});
	await tick();
	expect(editor.hasAttribute('aria-invalid')).toBe(false);
	await fireEvent.keyDown(editor, { key: 'Enter' });
	await wait(() => expect(editor.getAttribute('aria-invalid')).toBe('true'));
	expect(message().textContent).toContain("missing ')'");
	localStorage.clear();
});
