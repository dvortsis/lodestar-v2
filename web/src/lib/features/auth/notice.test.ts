// The notice waits for the UI font so it never reflows on screen, but never longer than the cap.
import { afterEach, expect, it, vi } from 'vitest';
import { onSessionOk } from '$lib/api/client';
import { FONT_WAIT_MS, fontsSettled, loadNotice, resetNoticeCache } from './notice';

const NOTICE = { version: 3, summary: '- **S.** Short.', text: '# N' };

afterEach(() => {
	vi.useRealTimers();
	delete (document as { fonts?: unknown }).fonts;
});

/** jsdom has no `document.fonts`; give it one with this `load`. */
const withFonts = (load: () => Promise<unknown>) =>
	Object.defineProperty(document, 'fonts', { value: { load }, configurable: true });

it('resolves at once without a font API', async () => {
	await expect(fontsSettled()).resolves.toBeUndefined();
});

it('waits for the UI font', async () => {
	let done!: () => void;
	const load = vi.fn(() => new Promise<unknown>((r) => (done = () => r([]))));
	withFonts(load);
	let settled = false;
	const p = fontsSettled().then(() => (settled = true));
	expect(load).toHaveBeenCalledWith('400 1em "Atkinson Hyperlegible Next"', 'Lodestar');
	await Promise.resolve();
	expect(settled).toBe(false);
	done();
	await p;
	expect(settled).toBe(true);
});

it('stops waiting after the cap when the font never arrives', async () => {
	vi.useFakeTimers();
	withFonts(() => new Promise(() => {}));
	const p = fontsSettled();
	await vi.advanceTimersByTimeAsync(FONT_WAIT_MS);
	await expect(p).resolves.toBeUndefined();
});

it('shows the notice anyway when the font fails to load', async () => {
	withFonts(() => Promise.reject(new Error('blocked')));
	await expect(fontsSettled()).resolves.toBeUndefined();
});

it('loads the open notice without counting it as proof of a session', async () => {
	resetNoticeCache();
	const ok = vi.fn();
	const off = onSessionOk(ok);
	vi.stubGlobal(
		'fetch',
		vi.fn(async () => new Response(JSON.stringify(NOTICE), { status: 200 }))
	);
	await expect(loadNotice()).resolves.toEqual(NOTICE);
	expect(ok).not.toHaveBeenCalled();
	off();
	vi.unstubAllGlobals();
});

it.each([
	['no version', { ...NOTICE, version: undefined }],
	['a version in words', { ...NOTICE, version: '3' }],
	['no summary', { ...NOTICE, summary: undefined }],
	['an empty summary', { ...NOTICE, summary: ' ' }],
	['no text', { ...NOTICE, text: undefined }],
	['an empty text', { ...NOTICE, text: '' }],
	['nothing', null]
])('refuses an answer with %s, and asks again next time', async (_, body) => {
	resetNoticeCache();
	const answers = [body, NOTICE];
	vi.stubGlobal(
		'fetch',
		vi.fn(async () => new Response(JSON.stringify(answers.shift()), { status: 200 }))
	);
	await expect(loadNotice()).rejects.toMatchObject({ code: 'bad_response' });
	await expect(loadNotice()).resolves.toEqual(NOTICE);
	vi.unstubAllGlobals();
});
