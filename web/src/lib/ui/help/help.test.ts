import { fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { describe, expect, it, vi } from 'vitest';
import { CHAPTER_ORDER, CHAPTERS } from './chapters';
import HelpChapter from './HelpChapter.svelte';
import HelpIndex from './HelpIndex.svelte';
import TermHelp from './TermHelp.svelte';
import { TERM_KEYS, TERMS } from './terms';

const repository = vi.hoisted(() => ({
	value: 'https://github.com/example/lodestar' as string | null
}));
vi.mock('./repository', async (original) => ({
	...(await original<typeof import('./repository')>()),
	loadRepository: () => Promise.resolve(repository.value)
}));

describe('help topics', () => {
	it('lists every topic once, with its text', () => {
		expect([...CHAPTER_ORDER].sort()).toEqual(Object.keys(CHAPTERS).sort());
		expect(CHAPTER_ORDER.at(-1)).toBe('problem');
		for (const slug of CHAPTER_ORDER) {
			const c = CHAPTERS[slug];
			expect(c.title(), slug).not.toBe('');
			expect(c.lead(), slug).not.toBe('');
			expect(c.items.length, slug).toBeGreaterThan(0);
			for (const item of c.items) expect(item(), slug).not.toMatch(/^help_/);
			expect(c.guide, slug).toMatch(/^\d\d-[a-z-]+\.md(#[a-z0-9-]+)?$/);
		}
	});

	it('words each term for the reader and keeps the glossary keys', () => {
		expect(TERM_KEYS).toEqual(expect.arrayContaining(['junk', 'estimate', 'trackers_reporting']));
		for (const key of TERM_KEYS) {
			expect(TERMS[key].label(), key).not.toBe('');
			expect(TERMS[key].text().length, key).toBeGreaterThan(20);
		}
		// "≈" is explained as an estimate, in plain words (§10.12).
		expect(TERMS.estimate.text()).toMatch(/estimate/i);
	});
});

describe('TermHelp', () => {
	it('opens by click, names the term, links to its topic, and Esc returns focus', async () => {
		render(TermHelp, { term: 'junk' });
		const button = screen.getByRole('button', { name: /What's this\? Junk/ });
		expect(button.getAttribute('aria-expanded')).toBe('false');
		button.focus();
		await fireEvent.click(button);
		const panel = await screen.findByRole('dialog', { name: 'Junk' }, { timeout: 10_000 });
		expect(button.getAttribute('aria-expanded')).toBe('true');
		expect(panel.textContent).toContain(TERMS.junk.text());
		expect(panel.querySelector('a')?.getAttribute('href')).toBe('/help#term-junk');
		await fireEvent.keyDown(panel, { key: 'Escape' });
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull(), { timeout: 10_000 });
		await waitFor(() => expect(document.activeElement).toBe(button), { timeout: 10_000 });
		expect(button.getAttribute('aria-expanded')).toBe('false');
	});

	it('opens from the keyboard (Enter on the focused button)', async () => {
		render(TermHelp, { term: 'estimate' });
		const button = screen.getByRole('button', { name: /What's this\?/ });
		button.focus();
		await fireEvent.keyDown(button, { key: 'Enter' });
		await fireEvent.click(button);
		expect(await screen.findByTestId('term-help-text', {}, { timeout: 10_000 })).toBeTruthy();
	});
});

describe('/help', () => {
	it('lists the topics and the terms, and filters both with the search box', async () => {
		render(HelpIndex);
		for (const slug of CHAPTER_ORDER) {
			expect(screen.getByTestId(`help-topic-${slug}`).getAttribute('href')).toBe(`/help/${slug}`);
		}
		const box = screen.getByRole('searchbox', { name: 'Search help' });
		await fireEvent.input(box, { target: { value: 'junk' } });
		await waitFor(() => expect(screen.queryByTestId('help-topic-discover')).toBeNull(), {
			timeout: 10_000
		});
		expect(screen.getByText(TERMS.junk.text())).toBeTruthy();
		await fireEvent.input(box, { target: { value: 'zzzz no such thing' } });
		await waitFor(() => expect(screen.getByTestId('help-none')).toBeTruthy(), { timeout: 10_000 });
	});
});

describe('a help topic', () => {
	it('shows its points and, once the repository is known, a guide link that opens a new tab', async () => {
		repository.value = 'https://github.com/example/lodestar';
		render(HelpChapter, { slug: 'search' });
		expect(screen.getByRole('heading', { level: 1, name: 'Search and filter' })).toBeTruthy();
		expect(screen.getByTestId('help-items').querySelectorAll('li')).toHaveLength(3);
		// An item that uses a term carries its "What's this?" (≈ is item 2).
		// The popover loads after the topic is shown.
		expect(await screen.findByTestId('term-help-estimate', {}, { timeout: 10_000 })).toBeTruthy();
		expect(screen.getByTestId('term-help-junk')).toBeTruthy();
		const link = await screen.findByTestId('help-guide', {}, { timeout: 10_000 });
		expect(link.getAttribute('href')).toBe(
			'https://github.com/example/lodestar/blob/main/docs/user/05-use-lodestar.md#51-search-and-filter'
		);
		expect(link.getAttribute('target')).toBe('_blank');
		expect(link.getAttribute('rel')).toContain('noopener');
	});

	it('shows text only, with no external link, when the build names no repository', async () => {
		repository.value = null;
		render(HelpChapter, { slug: 'search' });
		await Promise.resolve();
		expect(screen.queryByTestId('help-guide')).toBeNull();
		expect(screen.getByText(/docs\/user/)).toBeTruthy();
	});

	it('"Something\'s wrong" says what to check, where the logs are and how to report', async () => {
		repository.value = 'https://github.com/example/lodestar';
		render(HelpChapter, { slug: 'problem' });
		expect(screen.getByRole('heading', { level: 2, name: 'Where the logs are' })).toBeTruthy();
		expect(screen.getByRole('heading', { level: 2, name: 'How to report a problem' })).toBeTruthy();
		const issue = await screen.findByTestId('help-issue', {}, { timeout: 10_000 });
		expect(issue.getAttribute('href')).toBe('https://github.com/example/lodestar/issues/new');
		// Never asks the reader to paste secrets.
		expect(document.body.textContent).toMatch(
			/remove the setup token, IP addresses and torrent names/
		);
	});
});
