import { fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { readFileSync } from 'node:fs';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { m } from '$lib/paraglide/messages.js';
import { setLocale } from '$lib/paraglide/runtime.js';
import { CHAPTER_ORDER, CHAPTERS } from './chapters';
import HelpChapter from './HelpChapter.svelte';
import HelpIndex from './HelpIndex.svelte';
import { INDEX_TERMS } from './index-terms';
import TermHelp from './TermHelp.svelte';
import { TERM_KEYS, TERMS, type TermKey } from './terms';

// The glossary keys /help explains (docs/ui-glossary.md): the popover's and the index's together.
const ALL_KEYS = [
	'junk',
	'unverified',
	'backfill',
	'trackers_reporting',
	'composition',
	'clone',
	'version_group',
	'estimate',
	'dht_estimate',
	'size_binary',
	'seeders',
	'never_scraped',
	'hidden_by_filters',
	'searchable',
	'discovered',
	'alert',
	'resolved_title',
	'update_fix',
	'torznab_key'
];
/** Every term a topic's "What's this?" shows, with its topic. */
const USED = CHAPTER_ORDER.flatMap((slug) =>
	Object.values(CHAPTERS[slug].terms ?? {}).map((term) => ({ slug, term: term as TermKey }))
);

const repository = vi.hoisted(() => ({
	value: 'https://github.com/example/lodestar' as string | null,
	calls: 0
}));
vi.mock('./repository', async (original) => ({
	...(await original<typeof import('./repository')>()),
	loadRepository: () => {
		repository.calls++;
		return repository.value === 'reject'
			? Promise.reject(new Error('x'))
			: Promise.resolve(repository.value);
	}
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

	it('links each topic to a part of the guide that exists', () => {
		for (const slug of CHAPTER_ORDER) {
			const [file, section] = CHAPTERS[slug].guide.split('#');
			// As GitHub makes a heading's address: lower case, no punctuation, spaces as hyphens.
			const sections = [
				...readFileSync(`../docs/user/${file}`, 'utf8').matchAll(/^#+ (.+)$/gm)
			].map((h) =>
				h[1]!
					.toLowerCase()
					.replace(/[^\p{L}\p{N} -]/gu, '')
					.replaceAll(' ', '-')
			);
			if (section) expect(sections, slug).toContain(section);
		}
	});

	it('words each term for the reader and keeps the glossary keys', () => {
		expect(TERM_KEYS).toEqual(expect.arrayContaining(['junk', 'estimate']));
		expect(Object.keys(INDEX_TERMS)).toContain('trackers_reporting');
		for (const key of TERM_KEYS) {
			expect(TERMS[key].label(), key).not.toBe('');
			expect(TERMS[key].text().length, key).toBeGreaterThan(20);
		}
		// "≈" is explained as an estimate, in plain words (§10.12).
		expect(TERMS.estimate.text()).toMatch(/estimate/i);
	});

	it('keeps in the popover module only the terms a topic uses, and the rest in the index module', () => {
		// X-help-terms: the popover's lazy chunk carries terms.ts, so a term no topic uses lives in
		// index-terms.ts, which only /help imports.
		expect(new Set(USED.map((u) => u.term))).toEqual(new Set(TERM_KEYS));
		const index = Object.keys(INDEX_TERMS);
		expect(index.filter((k) => k in TERMS)).toEqual([]);
		expect([...TERM_KEYS, ...index].sort()).toEqual([...ALL_KEYS].sort());
		for (const [key, t] of Object.entries(INDEX_TERMS)) {
			expect(t.label(), key).not.toBe('');
			expect(t.text().length, key).toBeGreaterThan(20);
		}
	});

	it('gives Settings and Connect a "What\'s this?" for their glossary terms', () => {
		expect(CHAPTERS.settings.terms).toEqual({ 2: 'update_fix' });
		expect(CHAPTERS.connect.terms).toEqual({ 0: 'torznab_key' });
		// The glossary's facts, in the reader's words (docs/ui-glossary.md update_fix, torznab_key).
		expect(TERMS.update_fix.label()).toBe('Fixes only');
		expect(TERMS.update_fix.text()).toMatch(/bug and security fixes only/);
		expect(TERMS.update_fix.text()).toMatch(/never migrate your data/);
		expect(TERMS.torznab_key.label()).toBe('Torznab key');
		expect(TERMS.torznab_key.text()).toMatch(/Torznab access only/);
		expect(TERMS.torznab_key.text()).toMatch(/shown once; Lodestar keeps only a hash/);
	});
});

describe('the Torznab key term', () => {
	afterEach(() => setLocale('en', { reload: false }));

	// X-help-term-polish: the app calls what a Torznab key needs "Torznab access" (Settings → Outputs),
	// not "scope", so the popover uses the app's own words in both locales.
	for (const [locale, words] of [
		['en', 'Torznab access'],
		['zh', 'Torznab 权限']
	] as const) {
		it(`names Torznab access as Settings → Outputs does (${locale})`, () => {
			setLocale(locale, { reload: false });
			expect(m.settings_outputs_keys_wider_help()).toContain(words);
			expect(TERMS.torznab_key.text()).toContain(words);
			expect(TERMS.torznab_key.text()).not.toMatch(/scope|范围/i);
		});
	}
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

	for (const [term, label] of [
		['update_fix', 'Fixes only'],
		['torznab_key', 'Torznab key']
	] as const) {
		it(`explains ${term} and links to its entry on /help`, async () => {
			render(TermHelp, { term });
			const button = screen.getByRole('button', { name: `What's this? ${label}` });
			button.focus();
			await fireEvent.click(button);
			const panel = await screen.findByRole('dialog', { name: label }, { timeout: 10_000 });
			expect(panel.textContent).toContain(TERMS[term].text());
			expect(panel.querySelector('a')?.getAttribute('href')).toBe(`/help#term-${term}`);
			await fireEvent.keyDown(panel, { key: 'Escape' });
			await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull(), { timeout: 10_000 });
			await waitFor(() => expect(document.activeElement).toBe(button), { timeout: 10_000 });
		});
	}

	it('is a button whose aria-expanded follows the popover', async () => {
		// The keyboard path (Tab, Enter, Esc, focus back) is in e2e/help.keyboard.test.ts.
		render(TermHelp, { term: 'estimate' });
		const button = screen.getByRole('button', { name: /What's this\?/ });
		expect(button.getAttribute('aria-expanded')).toBe('false');
		await fireEvent.click(button);
		expect(await screen.findByTestId('term-help-text', {}, { timeout: 10_000 })).toBeTruthy();
		expect(button.getAttribute('aria-expanded')).toBe('true');
	});
});

describe('/help', () => {
	it('lists every term, and every "More in Help" link lands on an entry', () => {
		const { container } = render(HelpIndex);
		for (const key of ALL_KEYS) {
			expect(container.querySelector(`#term-${key} dt`)?.textContent?.trim(), key).toBeTruthy();
		}
		expect(container.querySelectorAll('[id^="term-"]')).toHaveLength(ALL_KEYS.length);
		for (const { slug, term } of USED) {
			expect(container.querySelector(`#term-${term}`), `${slug}: ${term}`).not.toBeNull();
		}
		expect(screen.getByText(TERMS.update_fix.text())).toBeTruthy();
		expect(screen.getByText(INDEX_TERMS.resolved_title.text())).toBeTruthy();
	});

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
		await waitFor(
			() =>
				expect(screen.getByTestId('help-none').textContent?.trim()).toBe(
					'Nothing in Help matches that.'
				),
			{
				timeout: 10_000
			}
		);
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

	it('puts the new "What\'s this?" after the item that uses the term', async () => {
		repository.value = null;
		for (const [slug, term, index] of [
			['settings', 'update_fix', 2],
			['connect', 'torznab_key', 0]
		] as const) {
			const { unmount } = render(HelpChapter, { slug });
			const button = await screen.findByTestId(`term-help-${term}`, {}, { timeout: 10_000 });
			const items = screen.getByTestId('help-items').querySelectorAll('li');
			expect(items[index]?.contains(button), slug).toBe(true);
			expect(screen.getAllByRole('button', { name: /What's this\?/ }), slug).toHaveLength(1);
			unmount();
		}
	});

	it('shows text only, with no external link, when the build names no repository or the lookup fails', async () => {
		for (const value of [null, 'reject'] as const) {
			repository.value = value;
			const { unmount } = render(HelpChapter, { slug: 'search' });
			await waitFor(() => expect(repository.calls).toBeGreaterThan(0), { timeout: 10_000 });
			expect(screen.queryByTestId('help-guide')).toBeNull();
			expect(screen.getByText(/docs\/user/)).toBeTruthy();
			unmount();
			repository.calls = 0;
		}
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
