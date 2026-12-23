// The Legal Notice step on its own: it renders the server's notice as nodes (never as HTML), the
// box starts unticked and is required, errors are linked to it, and it loads the notice only once.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { stubLayout } from '$lib/ui/lists/testing/layout';
import { resetNoticeCache } from '../auth/notice';
import LegalStep from './LegalStep.svelte';

const NOTICE = {
	version: 2,
	summary: '- **A point.** In short.',
	text: [
		'# Lodestar Legal Notice',
		'',
		'**Version 2 · 2026-11-04**',
		'',
		'Read <script>alert(1)</script> and <img src=x onerror=alert(1)> as text.',
		'',
		'- See https://github.com/dvortsis/lodestar-v2.',
		'- Not a link: javascript:alert(1) or http://example.org'
	].join('\n')
};

let fetchMock: ReturnType<typeof vi.fn>;
beforeEach(() => {
	resetNoticeCache();
	fetchMock = vi.fn(
		async () =>
			new Response(JSON.stringify(NOTICE), {
				status: 200,
				headers: { 'Content-Type': 'application/json' }
			})
	);
	vi.stubGlobal('fetch', fetchMock);
	stubLayout(); // the bar measures itself
});
afterEach(() => vi.unstubAllGlobals());

const SUMMARY = 'Summary of the Legal Notice';
const box = () => screen.getByLabelText('I have read the Legal Notice') as HTMLInputElement;

describe('LegalStep', () => {
	it('shows the notice as text and nodes, never as markup', async () => {
		render(LegalStep);
		await fireEvent.click(
			await screen.findByRole('button', { name: 'Read the full Legal Notice' })
		);
		const region = await screen.findByRole('region', { name: 'Legal Notice' });
		expect(region.querySelector('script, img')).toBeNull();
		expect(region.textContent).toContain('<script>alert(1)</script>');
		const links = [...region.querySelectorAll('a')];
		expect(links.map((a) => a.getAttribute('href'))).toEqual([
			'https://github.com/dvortsis/lodestar-v2'
		]);
		expect(links[0]!.rel).toBe('noopener noreferrer');
		expect(links[0]!.target).toBe('_blank');
	});

	it('starts unticked and required, and the box waits for the notice', async () => {
		let release!: (r: Response) => void;
		fetchMock.mockImplementationOnce(() => new Promise<Response>((r) => (release = r)));
		render(LegalStep);
		expect(screen.getByRole('status').textContent).toContain('Loading the Legal Notice');
		// Drawn at once so nothing moves when the notice arrives, but not tickable yet.
		expect(box().disabled).toBe(true);
		release(new Response(JSON.stringify(NOTICE), { status: 200 }));
		await screen.findByRole('region', { name: SUMMARY });
		expect(box().disabled).toBe(false);
		expect(box().checked).toBe(false);
		expect(box().required).toBe(true);
		expect(box().getAttribute('aria-invalid')).toBeNull();
	});

	it('links each error to the box', async () => {
		const { rerender } = render(LegalStep, { error: 'unchecked' });
		await screen.findByRole('region', { name: SUMMARY });
		expect(box().getAttribute('aria-invalid')).toBe('true');
		const id = box().getAttribute('aria-describedby')!;
		expect(document.getElementById(id)!.textContent).toContain(
			'Confirm that you have read the Legal Notice'
		);
		await rerender({ error: 'changed' });
		expect(document.getElementById(id)!.textContent).toContain('changed while this page was open');
	});

	it('focuses the notice once it has loaded, when asked', async () => {
		render(LegalStep, { focusOnLoad: true });
		const region = await screen.findByRole('region', { name: SUMMARY });
		await waitFor(() => expect(document.activeElement).toBe(region));
		expect(region.getAttribute('tabindex')).toBe('-1');
	});

	it('says what the summary is, and opens and closes the full text in place, keeping the tick', async () => {
		render(LegalStep);
		await screen.findByRole('region', { name: SUMMARY });
		expect(
			screen.getByText(
				'This is a short summary. The full Legal Notice is what counts, and what you confirm you have read.'
			)
		).toBeTruthy();
		await fireEvent.click(box());
		const full = () => screen.queryByRole('region', { name: 'Legal Notice' });
		const show = screen.getByRole('button', { name: 'Read the full Legal Notice' });
		expect(full()).toBeNull();
		await fireEvent.click(show);
		expect(full()).toBeTruthy();
		expect(show.textContent).toContain('Hide the full Legal Notice');
		await fireEvent.click(show);
		expect(full()).toBeNull();
		expect(box().checked).toBe(true);
		expect(fetchMock).toHaveBeenCalledTimes(1);
	});

	it("marks the server's English text, and not its translated label", async () => {
		render(LegalStep, { notice: NOTICE });
		const region = screen.getByRole('region', { name: SUMMARY });
		expect(region.getAttribute('lang')).toBeNull();
		expect(region.querySelector('ul')!.closest('[lang]')!.getAttribute('lang')).toBe('en');
		// The sentence about the summary is read out with it.
		const intro = document.getElementById(region.getAttribute('aria-describedby')!)!;
		expect(intro.textContent).toContain('This is a short summary');
	});

	it('leaves no scroll padding behind', () => {
		const { unmount } = render(LegalStep, { notice: NOTICE });
		expect(document.documentElement.style.scrollPaddingBottom).toMatch(/px$/);
		unmount();
		expect(document.documentElement.style.scrollPaddingBottom).toBe('');
	});

	it('shows the full text when the server sends no summary', async () => {
		render(LegalStep, { notice: { ...NOTICE, summary: '' } });
		expect(screen.getByRole('region', { name: 'Legal Notice' })).toBeTruthy();
		expect(screen.queryByText(/This is a short summary/)).toBeNull();
		expect(screen.queryByRole('button', { name: /full Legal Notice/ })).toBeNull();
	});

	it('uses the notice it was given without fetching again', async () => {
		render(LegalStep, { notice: NOTICE });
		expect(box().disabled).toBe(false);
		expect(fetchMock).not.toHaveBeenCalled();
	});
});
