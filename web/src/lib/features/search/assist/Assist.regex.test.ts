// RX-2 / UI review 02 §5.2 (P10): no autocomplete inside a `/…/` pattern.
import { render } from '@testing-library/svelte';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import Assist from './Assist.svelte';
import { SUGGEST_DEBOUNCE_MS } from './suggest';

const json = (body: unknown) =>
	new Response(JSON.stringify(body), {
		status: 200,
		headers: { 'Content-Type': 'application/json' }
	});

let el: HTMLDivElement;
let calls: URL[];

/** Types `text` with the caret at `at` (UTF-16), as the browser would, and lets the debounce pass. */
async function type(text: string, at: number) {
	el.textContent = text;
	el.focus();
	const sel = document.getSelection()!;
	sel.removeAllRanges();
	const r = document.createRange();
	r.setStart(el.firstChild!, at);
	r.collapse(true);
	sel.addRange(r);
	el.dispatchEvent(new Event('input', { bubbles: true }));
	await vi.advanceTimersByTimeAsync(SUGGEST_DEBOUNCE_MS);
}

beforeEach(() => {
	vi.useFakeTimers();
	el = document.createElement('div');
	el.tabIndex = 0;
	el.contentEditable = 'true';
	document.body.append(el);
	calls = [];
	vi.stubGlobal(
		'fetch',
		vi.fn(async (input: string) => {
			const u = new URL(input, 'http://x');
			if (u.pathname.endsWith('/saved-searches')) return json([]);
			calls.push(u);
			return json({ items: [] });
		})
	);
	render(Assist, {
		el,
		text: () => el.textContent ?? '',
		accept: () => {},
		announce: () => {}
	});
});
afterEach(() => {
	vi.useRealTimers();
	vi.unstubAllGlobals();
	localStorage.clear();
	el.remove();
});

it('asks for nothing while the caret is inside a pattern, closed or still being typed', async () => {
	await type('lantern /res/', 11); // between `/re` and `s/`
	await type('name:/(720|1080)p/', 8);
	await type('/S0[1-9', 7); // no closing `/` yet
	await type('name:/s0', 8);
	expect(calls).toHaveLength(0);
});

it('still suggests outside one: after it, before it, and in text that is no pattern', async () => {
	await type('/res/ ', 6);
	await type('res /x/', 3);
	await type('/usr/bin', 8); // its second `/` closes nothing: plain words
	await type('tv / mov', 8); // a `/` before a space opens nothing
	expect(calls.map((u) => u.searchParams.get('pos'))).toEqual(['6', '3', '8', '8']);
});
