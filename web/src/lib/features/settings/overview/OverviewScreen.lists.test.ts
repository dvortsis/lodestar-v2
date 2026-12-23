// Needs attention's row for a blocklist version held back (X-list-held-notice, §10.10.3).
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { fireEvent, render, waitFor } from '@testing-library/svelte';
import { connected } from '$lib/features/blocklists/fixtures';
import { screens } from '../shell/screens';
import OverviewScreen from './OverviewScreen.svelte';

const reads = vi.hoisted(() => ({
	lists: undefined as unknown,
	system: undefined as unknown,
	index: undefined as Promise<unknown> | undefined
}));
vi.mock('$app/paths', () => ({ resolve: (path: string) => path }));
vi.mock('$lib/api/client', () => ({
	api: {
		get: (path: string) => {
			if (path === '/system') return Promise.resolve(reads.system);
			if (path !== '/filters/subscriptions') return Promise.resolve(undefined);
			if (reads.lists instanceof Promise) return reads.lists;
			return reads.lists instanceof Error
				? Promise.reject(reads.lists)
				: Promise.resolve(reads.lists);
		}
	},
	isAbort: () => false
}));
vi.mock('../form/schema', () => ({
	loadSettingsIndex: () => reads.index ?? new Promise(() => {}),
	fieldAnchor: (key: string) => key
}));

const system = (restart: string[] = []) => ({
	data: {},
	data_formats: {},
	diagnostics: { recent_errors: 0 },
	restart_required: restart
});
const until = <T>(check: () => T) => waitFor(check, { timeout: 10_000 });

beforeEach(() => {
	reads.system = system();
	reads.lists = { connected: [] };
	reads.index = undefined;
});
afterEach(() => document.body.replaceChildren());

it('names the list as text, and has one action, which opens the Blocklists screen', async () => {
	const name = '<img src=x onerror=alert(1)> & Co';
	reads.lists = { connected: [connected(1, { name }, true), connected(2)] };
	const { getByTestId, getByRole } = render(OverviewScreen);
	const row = await until(() => getByTestId('attention-list_held'));
	expect(row.textContent).toBe(
		`A new version of the blocklist ${name} is held back. It isn't used while it waits for your decision.`
	);
	expect(row.children).toHaveLength(0);
	const title = screens.find((s) => s.id === 'blocklists')!.title();
	expect(getByRole('link', { name: `Open ${title}` }).getAttribute('href')).toBe(
		'/settings/blocklists'
	);
	expect(row.closest('li')!.querySelectorAll('a, button')).toHaveLength(1);
});

it('gives the count when several lists wait', async () => {
	reads.lists = { connected: [connected(1, {}, true), connected(2, {}, true)] };
	const { getByTestId } = render(OverviewScreen);
	const row = await until(() => getByTestId('attention-list_held'));
	expect(row.textContent).toContain('held back: 2.');
});

it('says nothing needs attention once no list waits', async () => {
	reads.lists = { connected: [connected(1)] };
	const { getByTestId } = render(OverviewScreen);
	await until(() => getByTestId('attention-empty'));
});

it("doesn't say nothing needs attention when the lists can't be read", async () => {
	reads.lists = new Error('down');
	const { getByText, queryByTestId } = render(OverviewScreen);
	await until(() => getByText("Health information couldn't be loaded."));
	expect(queryByTestId('attention-empty')).toBeNull();
});

it("still shows what else needs attention when the lists can't be read", async () => {
	reads.system = system(['network.dht_port']);
	reads.lists = new Error('down');
	const { getByTestId, queryByText } = render(OverviewScreen);
	await until(() => getByTestId('attention-restart'));
	// The failed read is handled within this turn of the event loop.
	await new Promise((done) => setTimeout(done));
	expect(getByTestId('attention-restart')).toBeDefined();
	expect(queryByText("Health information couldn't be loaded.")).toBeNull();
});

it('shows what else needs attention while the lists are read, but not that nothing does', async () => {
	let answer!: (lists: unknown) => void;
	reads.lists = new Promise((done) => (answer = done));
	reads.system = system(['network.dht_port']);
	const { getByTestId, queryByTestId } = render(OverviewScreen);
	await until(() => getByTestId('attention-restart'));
	expect(queryByTestId('attention-list_held')).toBeNull();
	answer({ connected: [connected(1, {}, true)] });
	await until(() => getByTestId('attention-list_held'));
	expect(getByTestId('attention-restart')).toBeDefined();
});

it("doesn't say nothing needs attention before the lists are read", async () => {
	let answer!: (lists: unknown) => void;
	reads.lists = new Promise((done) => (answer = done));
	const { getByTestId, getAllByText, queryByTestId } = render(OverviewScreen);
	// The other reads are in after a turn of the event loop.
	await new Promise((done) => setTimeout(done));
	expect(queryByTestId('attention-empty')).toBeNull();
	expect(getAllByText('Loading the overview').length).toBeGreaterThan(0);
	answer({ connected: [] });
	await until(() => getByTestId('attention-empty'));
});

it('ignores lists that answer after Retry has started over', async () => {
	let late!: (lists: unknown) => void;
	reads.lists = new Promise((done) => (late = done));
	reads.index = Promise.reject(new Error('down'));
	const { getByRole, getByTestId, queryByTestId } = render(OverviewScreen);
	const retry = await until(() => getByRole('button', { name: 'Retry' }));
	reads.lists = { connected: [] };
	reads.index = undefined;
	await fireEvent.click(retry);
	await until(() => getByTestId('attention-empty'));
	late({ connected: [connected(1, {}, true)] });
	await new Promise((done) => setTimeout(done));
	expect(queryByTestId('attention-list_held')).toBeNull();
});
