import { fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { m } from '$lib/paraglide/messages.js';
import { addRecent, loadRecent } from '../assist/recent';

vi.mock('$app/state', async () => ({
	page: (await import('../query/testing.svelte')).testPage
}));
vi.mock('$lib/shell/status.svelte', async () => ({
	shellStatus: (await import('../results/testing.svelte')).testStatus
}));

const { default: Home } = await import('./Home.svelte');
const { visit } = await import('../query/testing.svelte');
const { setPill } = await import('../results/testing.svelte');

beforeEach(() => {
	visit('/search');
	setPill('unknown');
});
afterEach(() => localStorage.clear());

const props = { focusBar: () => {}, count: 2_400_000, saved: [] };

describe('Search home', () => {
	it('says what it is and what to type, with the count', () => {
		render(Home, props);
		expect(screen.getByTestId('results-empty-title').textContent).toBe(
			'Search 2,400,000 searchable torrents'
		);
		expect(screen.getByTestId('results-empty').querySelectorAll('.rp-examples a')).toHaveLength(3);
	});

	it('links to Help for a first visit', () => {
		render(Home, props);
		const link = screen.getByRole('link', { name: 'New here? Help explains each screen.' });
		expect(link.getAttribute('href')).toBe('/help');
	});

	it('does without the count', () => {
		render(Home, { ...props, count: null });
		expect(screen.getByTestId('results-empty-title').textContent).toBe('Search torrents');
	});

	it('lists recent searches as links, newest first, and shows none when there are none', () => {
		render(Home, props);
		expect(screen.queryByTestId('home-recent')).toBeNull();
		addRecent('one');
		addRecent('two');
		render(Home, props);
		const links = screen.getByTestId('home-recent').querySelectorAll('a');
		expect([...links].map((a) => a.textContent)).toEqual(['two', 'one']);
		expect(links[0]!.getAttribute('href')).toContain('q=two');
	});

	it('clears recent searches from the list and from storage', async () => {
		addRecent('one');
		render(Home, props);
		await fireEvent.click(screen.getByTestId('home-recent-clear'));
		await waitFor(() => expect(screen.queryByTestId('home-recent')).toBeNull());
		expect(loadRecent()).toEqual([]);
	});

	it('says that crawling waits for the answer, with the way to it', async () => {
		render(Home, { ...props, count: 0 });
		setPill('waiting');
		const line = screen.getByTestId('home-health');
		await waitFor(() => expect(line.textContent).toContain("Crawling hasn't started"));
		expect(line.querySelector('a')!.getAttribute('href')).toBe('/welcome?next=/search');
		expect(line.textContent).toContain('do you use a VPN?');
	});

	it('keeps a line for the health sentence in every state, and fills it by status', async () => {
		render(Home, props);
		const line = screen.getByTestId('home-health');
		expect(line.textContent).toBe('');
		setPill('crawling');
		await waitFor(() => expect(line.textContent).toContain('working'));
		setPill('stalled');
		await waitFor(() => expect(line.textContent).toContain('needs attention'));
	});

	it('links each state that needs a look to the page that helps, in words that match', async () => {
		render(Home, props);
		const line = screen.getByTestId('home-health');
		for (const [kind, text, href] of [
			['restart', 'Open Settings', '/settings'],
			['stalled', 'Open Insights', '/insights'],
			['paused', 'Open Insights', '/insights']
		] as const) {
			setPill(kind);
			await waitFor(() => expect(line.textContent).toContain(text));
			expect(line.querySelector('a')!.getAttribute('href')).toBe(href);
		}
		setPill('idle');
		await waitFor(() => expect(line.textContent).toContain('ready'));
		expect(line.querySelector('a')).toBeNull();
	});

	// DR-a-12: the health line is empty until the status arrives (and in states with no sentence),
	// at a reserved two-line height on a phone. Between the lead and the examples that was a blank
	// band; after the static text it is none, and it still sits above the recent list it protects.
	it('lets the examples follow the lead, with the health line after the static text', () => {
		addRecent('one');
		render(Home, props);
		const home = screen.getByTestId('results-empty');
		const kids = [...home.children];
		const lead = kids.findIndex((el) => el.textContent === m.search_home_lead());
		expect(lead).toBeGreaterThan(-1);
		expect(kids[lead + 1]!.classList.contains('rp-examples')).toBe(true);
		const help = kids.indexOf(
			screen.getByRole('link', { name: m.search_home_help() }).closest('p')!
		);
		expect(help).toBeGreaterThan(-1);
		const health = kids.indexOf(screen.getByTestId('home-health'));
		const recent = kids.indexOf(screen.getByTestId('home-recent'));
		expect(health).toBe(help + 1);
		expect(health).toBeLessThan(recent);
	});
});
