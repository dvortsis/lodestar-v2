import { afterEach, describe, expect, it, vi } from 'vitest';
import { mockFetch } from '../filters/flows/testing/fetch';
import { list, worker } from './fixtures';
import { POLL_MS, WorkersStore } from './store.svelte';

afterEach(() => {
	vi.useRealTimers();
	vi.unstubAllGlobals();
	vi.restoreAllMocks();
});

const gets = (net: ReturnType<typeof mockFetch>) =>
	net.sent.filter((s) => s.method === 'GET' && s.path === '/workers').length;

describe('WorkersStore', () => {
	it('polls while visible and works out rates from two polls', async () => {
		vi.useFakeTimers({ shouldAdvanceTime: true });
		let clock = 0;
		const net = mockFetch();
		net.on(
			'GET /workers',
			{ body: list([worker(1, { processed: 10 })]) },
			{ body: list([worker(1, { processed: 20 })]) }
		);
		const store = new WorkersStore(() => clock);
		store.start();
		await vi.waitFor(() => expect(store.list).not.toBeNull());
		expect(store.loading).toBe(false);
		expect(store.rates.get(1)?.processed).toBeNull();
		clock = POLL_MS;
		await vi.advanceTimersByTimeAsync(POLL_MS);
		await vi.waitFor(() => expect(store.rates.get(1)?.processed).toBe(120));
		store.stop();
		const n = gets(net);
		await vi.advanceTimersByTimeAsync(POLL_MS * 3);
		expect(gets(net)).toBe(n);
	});

	it('stops polling in a hidden tab and reads again when it shows', async () => {
		vi.useFakeTimers({ shouldAdvanceTime: true });
		let state: DocumentVisibilityState = 'visible';
		vi.spyOn(document, 'visibilityState', 'get').mockImplementation(() => state);
		const net = mockFetch();
		net.on('GET /workers', { body: list([worker(1)]) });
		const store = new WorkersStore();
		store.start();
		await vi.waitFor(() => expect(gets(net)).toBe(1));
		await vi.waitFor(() => expect(store.loading).toBe(false));
		state = 'hidden';
		await vi.advanceTimersByTimeAsync(POLL_MS);
		await vi.waitFor(() => expect(gets(net)).toBe(2));
		await vi.advanceTimersByTimeAsync(POLL_MS * 3);
		expect(gets(net)).toBe(2);
		state = 'visible';
		document.dispatchEvent(new Event('visibilitychange'));
		await vi.waitFor(() => expect(gets(net)).toBe(3));
		store.stop();
	});

	it('keeps the last list when a read fails, and says so', async () => {
		const net = mockFetch();
		net.on(
			'GET /workers',
			{ body: list([worker(1)]) },
			{ status: 500, body: { error: { code: 'internal', message: 'boom' } } }
		);
		const store = new WorkersStore();
		store.start();
		await vi.waitFor(() => expect(store.list).not.toBeNull());
		await store.load();
		expect(store.loadFailed).toBe(true);
		expect(store.list?.workers.map((w) => w.id)).toEqual([1]);
		store.stop();
	});

	it('puts the worker a change returns into the list, and drops workers that are gone', async () => {
		const net = mockFetch();
		net.on('GET /workers', { body: list([worker(1), worker(2)]) }, { body: list([worker(2)]) });
		net.on('POST /workers/{id}/pause', { body: worker(1, { status: 'paused', paused: true }) });
		const store = new WorkersStore();
		store.start();
		await vi.waitFor(() => expect(store.list?.workers).toHaveLength(2));
		await store.pause(1);
		expect(store.list?.workers[0]).toMatchObject({ id: 1, status: 'paused' });
		await store.load();
		expect(store.list?.workers.map((w) => w.id)).toEqual([2]);
		expect([...store.rates.keys()]).toEqual([2]);
		store.stop();
	});

	it('drops a read that was on its way when a change came back, and keeps polling', async () => {
		vi.useFakeTimers({ shouldAdvanceTime: true });
		const net = mockFetch();
		let answer: (r: { body: unknown }) => void = () => {};
		net.on(
			'GET /workers',
			{ body: list([worker(1)]) },
			() => new Promise((resolve) => (answer = resolve)),
			{ body: list([worker(1, { status: 'paused', paused: true })]) }
		);
		net.on('POST /workers/{id}/pause', { body: worker(1, { status: 'paused', paused: true }) });
		const store = new WorkersStore();
		store.start();
		await vi.waitFor(() => expect(store.list).not.toBeNull());
		await vi.advanceTimersByTimeAsync(POLL_MS);
		await vi.waitFor(() => expect(gets(net)).toBe(2));
		await store.pause(1);
		// The read from before the pause comes back with the old state: it's dropped.
		answer({ body: list([worker(1)]) });
		await vi.advanceTimersByTimeAsync(0);
		expect(store.list?.workers[0]).toMatchObject({ status: 'paused' });
		await vi.advanceTimersByTimeAsync(POLL_MS);
		await vi.waitFor(() => expect(gets(net)).toBe(3));
		expect(store.list?.workers[0]).toMatchObject({ status: 'paused' });
		store.stop();
	});

	it('changes nothing when a change is refused', async () => {
		const net = mockFetch();
		net.on('GET /workers', { body: list([worker(1, { status: 'offline' })]) });
		net.error('POST /workers/{id}/drain', 409, 'worker_offline');
		const store = new WorkersStore();
		store.start();
		await vi.waitFor(() => expect(store.list).not.toBeNull());
		await expect(store.drain(1)).rejects.toMatchObject({ code: 'worker_offline' });
		expect(store.list?.workers[0]!.status).toBe('offline');
		store.stop();
	});
});
