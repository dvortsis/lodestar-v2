import { fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createSearchState, type Ast } from '$lib/state/search.svelte';

vi.mock('$app/state', async () => ({ page: (await import('./testing.svelte')).testPage }));
const replaceState = vi.hoisted(() => vi.fn());
vi.mock('$app/navigation', () => ({ goto: vi.fn(), replaceState }));

import appHtml from '../../../../app.html?raw';
import { m } from '$lib/paraglide/messages.js';
import QueryBar from './QueryBar.svelte';
import { navCalls, testNav, visit } from './testing.svelte';

const json = (body: unknown, status = 200) =>
	new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });

const word = (w: string): Ast => ({ op: 'word', field: 'any', word: w });
const res = (v: string): Ast => ({ op: 'tag', key: 'res', any: [v] });

/** The fake server: `(` is a syntax error at its byte; "down" fails the network; `res:` parses. */
let fetchMock: ReturnType<typeof vi.fn<(input: string, init?: RequestInit) => Promise<Response>>>;
let searchBodies: unknown[];
function server() {
	searchBodies = [];
	fetchMock = vi.fn(async (input: string, init?: RequestInit) => {
		const u = new URL(input, 'http://x');
		if (u.pathname.endsWith('/search')) {
			const body = JSON.parse(String(init?.body));
			searchBodies.push(body);
			const tops: Ast[] = body.ast.op === 'and' ? body.ast.of : [body.ast];
			const canonical = tops
				.map((n) => (n.op === 'word' ? n.word : n.op === 'tag' ? `res:${n.any[0]}` : ''))
				.join(' ');
			return json({ canonical, hits: [], total: 0 });
		}
		const q = u.searchParams.get('q') ?? '';
		if (q.includes('down')) throw new TypeError('Failed to fetch');
		const at = new TextEncoder().encode(q).indexOf(40); // "("
		if (at >= 0)
			return json(
				{
					error: {
						code: 'query_syntax',
						message: "missing ')'",
						field: 'q',
						start: at,
						end: at + 1
					}
				},
				400
			);
		const of = q
			.split(/\s+/)
			.filter(Boolean)
			.map((w) => (w.startsWith('res:') ? res(w.slice(4)) : word(w)));
		const ast: Ast = of.length === 0 ? { op: 'all' } : of.length === 1 ? of[0]! : { op: 'and', of };
		return json({ ast, canonical: q.trim() });
	});
	vi.stubGlobal('fetch', fetchMock);
}

beforeEach(() => {
	visit('/search');
	server();
	replaceState.mockReset();
});
afterEach(() => vi.unstubAllGlobals());

function setup() {
	const state = createSearchState(testNav);
	render(QueryBar, { searchState: state });
	const editor = screen.getByRole('combobox', { name: 'Search torrents' });
	return { state, editor };
}

/** Loads the lazy part the way a user does: focus. */
async function engage(editor: HTMLElement) {
	await fireEvent.focusIn(editor);
	editor.focus();
	// Live's message line replaces the static one.
	await waitFor(() =>
		expect(document.querySelector('#search-query-message[data-live]')).not.toBeNull()
	);
}

/** The editor has mounted (the bar shows a URL's query before it does). */
const liveMounted = () =>
	waitFor(() => expect(document.querySelector('[data-live]')).not.toBeNull());

async function typeText(editor: HTMLElement, text: string) {
	editor.textContent = text;
	await fireEvent(
		editor,
		new InputEvent('input', { inputType: 'insertText', data: text.slice(-1) })
	);
}

/** The strip's and the popover's chunks load on first use: a cold run can take a while. */
const LAZY = { timeout: 10_000 };
const wait = <T>(check: () => T) => waitFor(check, LAZY);

const message = () => document.getElementById('search-query-message')!;

describe('the query bar', () => {
	it('is a labelled combobox with the attributes typing needs', () => {
		const { editor } = setup();
		expect(editor.getAttribute('contenteditable')).toBe('plaintext-only');
		expect(editor).toHaveProperty('tabIndex', 0);
		for (const [name, value] of [
			['aria-expanded', 'false'],
			['aria-autocomplete', 'list'],
			['aria-haspopup', 'listbox'],
			['aria-describedby', 'search-query-message'],
			['spellcheck', 'false'],
			['autocapitalize', 'off'],
			['autocorrect', 'off'],
			['enterkeyhint', 'search'],
			['inputmode', 'search']
		])
			expect(editor.getAttribute(name!), name).toBe(value);
		expect(editor.hasAttribute('aria-invalid')).toBe(false);
		// The placeholder is never the accessible name.
		const placeholder = screen.getByText('Search by name, or add a filter such as res:1080p');
		expect(placeholder.closest('[aria-hidden="true"]')).not.toBeNull();
		expect(screen.getByText('Search, or filter: res:1080p').parentElement).toBe(
			placeholder.parentElement
		);
		// The search landmark (jsdom has no implicit role for <search>; the e2e spec checks the role).
		const landmark = editor.closest('search')!;
		expect(document.getElementById(landmark.getAttribute('aria-labelledby')!)?.textContent).toBe(
			'Search torrents'
		);
	});

	it('fetches nothing for the bare page', async () => {
		const { editor } = setup();
		await engage(editor);
		expect(fetchMock).not.toHaveBeenCalled();
	});

	it('parses a URL query once and shows it in the bar', async () => {
		visit('/search?q=bunny');
		const { editor } = setup();
		await liveMounted();
		await waitFor(() => expect(editor.textContent).toBe('bunny'));
		expect(fetchMock.mock.calls.map((c) => c[0])).toEqual(['/api/v1/parse?q=bunny']);
	});

	it('typing calls setText and Enter submits', async () => {
		const { state, editor } = setup();
		await engage(editor);
		const setText = vi.spyOn(state, 'setText');
		const submit = vi.spyOn(state, 'submit');
		await typeText(editor, 'big buck');
		expect(setText).toHaveBeenLastCalledWith('big buck');
		await fireEvent.keyDown(editor, { key: 'Enter' });
		expect(submit).toHaveBeenCalledOnce();
		await waitFor(() => expect(navCalls.at(-1)).toEqual({ url: '/search?q=big+buck', push: true }));
	});

	it('keeps what was typed and the Enter pressed before the editor loaded', async () => {
		const { editor } = setup();
		editor.textContent = 'res:4k';
		await fireEvent.keyDown(editor, { key: 'Enter' }); // no listener yet but the static one
		await engage(editor);
		await waitFor(() => expect(navCalls.at(-1)).toEqual({ url: '/search?q=res%3A4k', push: true }));
		expect(editor.querySelector('.qt-field')?.textContent).toBe('res:');
	});

	it('shows a syntax error under the bar and marks it, then clears it on the next edit', async () => {
		const { editor } = setup();
		await engage(editor);
		await typeText(editor, 'a ( b');
		await fireEvent.keyDown(editor, { key: 'Enter' });
		await waitFor(() => expect(editor.getAttribute('aria-invalid')).toBe('true'));
		expect(message().textContent).toContain('Check your query:');
		expect(message().textContent).toContain("missing ')'");
		expect(editor.querySelector('.qt-error')?.textContent).toBe('(');
		await typeText(editor, 'a ( bc');
		expect(editor.hasAttribute('aria-invalid')).toBe(false);
		expect(editor.querySelector('.qt-error')).toBeNull();
	});

	it('shows a banner, not the message line, when the check itself fails', async () => {
		const { state, editor } = setup();
		await engage(editor);
		await typeText(editor, 'down');
		await fireEvent.keyDown(editor, { key: 'Enter' });
		const banner = await screen.findByRole('alert');
		expect(banner.textContent).toContain("Couldn't check the query");
		expect(editor.hasAttribute('aria-invalid')).toBe(false);
		const submit = vi.spyOn(state, 'submit');
		await fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
		expect(submit).toHaveBeenCalledOnce();
	});

	it('never shows an error for an empty query', async () => {
		const { state, editor } = setup();
		await engage(editor);
		fetchMock.mockImplementation(async () => {
			throw new TypeError('Failed to fetch');
		});
		await fireEvent.keyDown(editor, { key: 'Enter' });
		// The empty query's parse has failed: the state holds the error, the page shows none.
		await waitFor(() => expect(state.parseError).not.toBeNull());
		expect(state.parsing).toBe(false);
		expect(screen.queryByRole('alert')).toBeNull();
		expect(message().textContent?.trim()).toBe('');
	});

	it('reserves the message line from first paint and keeps it one element', async () => {
		const { editor } = setup();
		const before = message();
		expect(before.className).toContain('text-small');
		expect(before.textContent).toBe(' '); // holds the line before anything loads
		expect(before.getAttribute('role')).toBe('status'); // a polite live region (WCAG 4.1.3)
		await engage(editor);
		expect(message().className).toContain('text-small');
		expect(message().textContent).toBe('\u00a0'); // still one empty line once loaded
		await typeText(editor, '(');
		await fireEvent.keyDown(editor, { key: 'Enter' });
		await waitFor(() => expect(message().textContent).toContain("missing ')'"));
		expect(document.querySelectorAll('#search-query-message')).toHaveLength(1);
		expect(message().getAttribute('role')).toBe('status');
		// An error wraps rather than being cut (WCAG 1.4.10): no truncation.
		expect(message().className).not.toContain('truncate');
	});

	it('puts the URL back on /search before writing (the drawer is open on /t/…)', async () => {
		visit('/t/abc?q=a', { detail: {} });
		const { editor } = setup();
		await engage(editor);
		await typeText(editor, 'a b');
		expect(replaceState).toHaveBeenCalledWith('/search?q=a', {});
	});

	it('shows the URL query in the bar (a pasted link, back)', async () => {
		visit('/search?q=res%3A1080p');
		const { editor } = setup();
		await liveMounted();
		await waitFor(() => expect(editor.textContent).toBe('res:1080p'));
		expect(editor.querySelector('.qt-value')?.textContent).toBe('1080p');
	});

	it('shows the URL query before the editor loads, as the editor then shows it', async () => {
		visit('/search?q=big++buck');
		const { state, editor } = setup();
		// Still the static bar: a select-all here already selects the query, under no placeholder.
		expect(document.querySelector('[data-live]')).toBeNull();
		expect(editor.textContent).toBe('big  buck');
		const placeholder = screen.getByText('Search, or filter: res:1080p').parentElement!;
		expect(placeholder.hidden).toBe(true);
		await liveMounted();
		// The same text, taken as the URL's and not as typed: nothing is written back.
		expect(editor.textContent).toBe('big  buck');
		expect(state.text).toBe('big  buck');
		expect(placeholder.hidden).toBe(true);
		expect(navCalls).toEqual([]);
	});

	it.each([
		['a line feed', 'big%0Abuck', 'big\nbuck'],
		['a carriage return and line feed', 'big%0D%0Abuck', 'big\r\nbuck']
	])('leaves a URL query with %s to the editor, which shows it on one line', async (_, q, text) => {
		visit(`/search?q=${q}`);
		const { state, editor } = setup();
		// The editor shows the break as a space, and would take that differing text as typed.
		expect(editor.textContent).toBe('');
		await liveMounted();
		await waitFor(() => expect(editor.textContent).toBe('big buck'));
		expect(state.text).toBe(text);
		expect(navCalls).toEqual([]);
	});
});

describe('the static first-paint bar (app.html)', () => {
	it('shows the same placeholders as the app’s bar', () => {
		// The app's bar replaces it in place, so the two must read the same.
		expect(appHtml).toContain(`>${m.search_query_placeholder_short()}</span`);
		expect(appHtml).toMatch(new RegExp(`>\\s*${m.search_query_placeholder()}</span`));
	});
});

// Its chunks load lazily: a cold run (CI) needs longer than vitest's 5 s default.
describe('the active-filter strip', { timeout: 20_000 }, () => {
	it('renders chips from the AST and removes one through the server', async () => {
		visit('/search?q=lantern+res%3A1080p');
		const { editor } = setup();
		const chip = await screen.findByRole(
			'button',
			{ name: 'Remove filter: Resolution: 1080p' },
			LAZY
		);
		expect(screen.getByRole('group', { name: 'Active filters' }).textContent).toContain(
			'Resolution: 1080p'
		);
		// Free text stays in the bar: no chip for "lantern".
		expect(screen.queryByRole('button', { name: /lantern/ })).toBeNull();
		await fireEvent.click(chip);
		await wait(() => expect(navCalls.at(-1)).toEqual({ url: '/search?q=lantern', push: true }));
		expect(searchBodies.at(-1)).toMatchObject({ ast: word('lantern'), limit: 1 });
		await wait(() =>
			expect(document.querySelector('[aria-live="polite"]')?.textContent).toBe(
				'Removed filter: Resolution: 1080p'
			)
		);
		await wait(() => expect(document.activeElement).toBe(editor));
		await wait(() => expect(screen.queryByRole('group', { name: 'Active filters' })).toBeNull());
	});

	it('two removals in a row both land, and both are announced', async () => {
		visit('/search?q=lantern+res%3A1080p+res%3A2160p');
		const { editor } = setup();
		const first = await screen.findByRole(
			'button',
			{ name: 'Remove filter: Resolution: 1080p' },
			LAZY
		);
		const second = screen.getByRole('button', { name: 'Remove filter: Resolution: 2160p' });
		// Hold both responses explicitly: fireEvent itself awaits Svelte work, so
		// an immediately resolved fake response would replace the second button.
		const respond = fetchMock.getMockImplementation()!;
		const replies: (() => void)[] = [];
		fetchMock.mockImplementation((input: string, init?: RequestInit) => {
			if (!input.includes('/search')) return respond(input, init);
			const response = Promise.resolve(respond(input, init));
			return new Promise<Response>((resolve) => {
				replies.push(() => void response.then(resolve));
			});
		});
		await fireEvent.click(first);
		await fireEvent.click(second);
		expect(replies).toHaveLength(2);
		replies[1]!();
		replies[0]!();
		await wait(() => expect(navCalls.at(-1)).toEqual({ url: '/search?q=lantern', push: true }));
		expect(searchBodies.at(-1)).toMatchObject({ ast: word('lantern') });
		await wait(() =>
			expect(document.querySelector('[aria-live="polite"]')?.textContent).toBe(
				'Removed filter: Resolution: 1080p Removed filter: Resolution: 2160p'
			)
		);
		await wait(() => expect(document.activeElement).toBe(editor));
	});

	it('isolates values, so a direction override in one cannot reorder the label', async () => {
		visit('/search?q=res%3A%E2%80%AEabc');
		setup();
		await screen.findByRole('button', { name: /^Remove filter: Resolution:/ }, LAZY);
		const mono = screen.getByRole('group', { name: 'Active filters' }).querySelector('bdi');
		expect(mono?.textContent).toBe('\u202eabc');
	});

	it('keeps the chip and offers Retry when the removal fails', async () => {
		visit('/search?q=res%3A1080p+res%3A2160p');
		setup();
		const chip = await screen.findByRole(
			'button',
			{ name: 'Remove filter: Resolution: 1080p' },
			LAZY
		);
		fetchMock.mockImplementationOnce(async () => {
			throw new TypeError('Failed to fetch');
		});
		await fireEvent.click(chip);
		const banner = await screen.findByRole('alert', {}, LAZY);
		expect(banner.textContent).toContain("Couldn't change the filters");
		expect(screen.getByRole('button', { name: 'Remove filter: Resolution: 1080p' })).toBeTruthy();
		await fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
		await wait(() => expect(navCalls.at(-1)).toEqual({ url: '/search?q=res%3A2160p', push: true }));
	});

	it('keeps the last good chips while a syntax error shows', async () => {
		visit('/search?q=res%3A1080p');
		const { editor } = setup();
		await screen.findByRole('button', { name: 'Remove filter: Resolution: 1080p' }, LAZY);
		await typeText(editor, 'res:1080p (');
		await fireEvent.keyDown(editor, { key: 'Enter' });
		await wait(() => expect(editor.getAttribute('aria-invalid')).toBe('true'));
		expect(screen.getByRole('button', { name: 'Remove filter: Resolution: 1080p' })).toBeTruthy();
	});

	it('shows the hidden=1 chip and removes it with setHidden', async () => {
		visit('/search?hidden=1');
		const { state } = setup();
		const setHidden = vi.spyOn(state, 'setHidden');
		const chip = await screen.findByRole(
			'button',
			{ name: 'Remove filter: Including: Hidden by filters' },
			LAZY
		);
		await fireEvent.click(chip);
		expect(setHidden).toHaveBeenCalledWith(false);
		await wait(() => expect(navCalls.at(-1)).toEqual({ url: '/search', push: true }));
	});

	it('browse with nothing set has no Clear all, strip or reserve line (DR-a-09)', async () => {
		visit('/search?browse=1');
		setup();
		await wait(() => expect(screen.queryByTestId('filter-strip')).toBeNull());
		expect(screen.queryByTestId('filter-strip-reserve')).toBeNull();
		expect(screen.queryByRole('button', { name: 'Clear all' })).toBeNull();
	});

	it('browse with a filter still has Clear all, which leaves browse', async () => {
		visit('/search?browse=1&q=res%3A2160p');
		const { state, editor } = setup();
		const reset = vi.spyOn(state, 'reset');
		await screen.findByRole('button', { name: 'Remove filter: Resolution: 2160p' }, LAZY);
		await fireEvent.click(screen.getByRole('button', { name: 'Clear all' }));
		expect(reset).toHaveBeenCalled();
		// The button goes with the strip: focus lands on the editor, not on <body>.
		await wait(() => expect(document.activeElement).toBe(editor));
	});

	it('Clear all keeps the free text and clears hidden', async () => {
		visit('/search?q=lantern+res%3A1080p+res%3A2160p&hidden=1');
		const { editor } = setup();
		await screen.findByRole('button', { name: 'Remove filter: Resolution: 2160p' }, LAZY);
		const before = navCalls.length;
		await fireEvent.click(screen.getByRole('button', { name: 'Clear all' }));
		await wait(() => expect(navCalls.at(-1)?.url).toBe('/search?q=lantern'));
		// One history entry for the filters and `hidden` together.
		expect(navCalls.slice(before)).toEqual([{ url: '/search?q=lantern', push: true }]);
		expect(searchBodies.at(-1)).toMatchObject({ ast: word('lantern') });
		await wait(() => expect(screen.queryByRole('button', { name: 'Clear all' })).toBeNull());
		await wait(() => expect(document.activeElement).toBe(editor));
	});
});

// Its chunks load lazily: a cold run (CI) needs longer than vitest's 5 s default.
describe('the Syntax popover', { timeout: 20_000 }, () => {
	it('opens on its button, and Try sets and submits an example', async () => {
		const { editor } = setup();
		await fireEvent.click(screen.getByRole('button', { name: 'Syntax' }));
		// The panel is hidden from the role query while it positions (as in the overlays tests).
		const dialog = await screen.findByLabelText(
			'Search syntax',
			{ selector: '[role="dialog"]' },
			LAZY
		);
		expect(dialog.textContent).toContain('big buck bunny res:1080p');
		await fireEvent.click(screen.getByRole('button', { name: 'Try big buck bunny res:1080p' }));
		await wait(() =>
			expect(navCalls.at(-1)).toEqual({ url: '/search?q=big+buck+bunny+res%3A1080p', push: true })
		);
		await wait(() => expect(editor.textContent).toBe('big buck bunny res:1080p'));
		await wait(() =>
			expect(screen.queryByLabelText('Search syntax', { selector: '[role="dialog"]' })).toBeNull()
		);
	});

	it('Esc closes the popover and gives focus back to its button, leaving the text', async () => {
		visit('/search?q=bunny');
		const { editor } = setup();
		await wait(() => expect(editor.textContent).toBe('bunny'));
		await fireEvent.click(screen.getByRole('button', { name: 'Syntax' }));
		const dialog = await screen.findByLabelText(
			'Search syntax',
			{ selector: '[role="dialog"]' },
			LAZY
		);
		await fireEvent.keyDown(document.activeElement ?? dialog, { key: 'Escape' });
		await wait(() =>
			expect(screen.queryByLabelText('Search syntax', { selector: '[role="dialog"]' })).toBeNull()
		);
		await wait(() =>
			expect(document.activeElement).toBe(screen.getByRole('button', { name: 'Syntax' }))
		);
		expect(editor.textContent).toBe('bunny');
	});
});
