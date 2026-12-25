import { describe, expect, it } from 'vitest';
import {
	actions,
	countdown,
	draftOf,
	NAME,
	patchOf,
	rates,
	remember,
	secondsLeft,
	sorted,
	tone,
	type Sample
} from './logic';
import { worker } from './fixtures';

const s = (at: number, n: number | null): Sample => ({
	at,
	claimed: n,
	fetched: n,
	processed: n
});

describe('sorted', () => {
	it('puts problems first: quarantined, offline, clock off, draining, paused, online', () => {
		const ws = [
			worker(1, { name: 'a' }),
			worker(2, { name: 'b', status: 'paused', paused: true }),
			worker(3, { name: 'c', status: 'draining' }),
			worker(4, { name: 'd', clock_skewed: true }),
			worker(5, { name: 'e', status: 'offline' }),
			worker(6, { name: 'f', status: 'quarantined' })
		];
		expect(sorted(ws).map((w) => w.id)).toEqual([6, 5, 4, 3, 2, 1]);
	});

	it('puts a worker drained on purpose with the draining ones, not the problems', () => {
		const drained = worker(1, { name: 'a', status: 'offline', drained: true });
		const ws = [worker(2, { name: 'b' }), drained, worker(3, { name: 'c', clock_skewed: true })];
		expect(sorted(ws).map((w) => w.id)).toEqual([3, 1, 2]);
		expect(tone(drained)).toBe('info');
	});

	it('orders by name within a rank, unnamed last, then by id', () => {
		const ws = [
			worker(3, { name: null }),
			worker(2, { name: 'zeta' }),
			worker(1, { name: null }),
			worker(4, { name: 'alpha' })
		];
		expect(sorted(ws).map((w) => w.id)).toEqual([4, 2, 1, 3]);
	});
});

describe('rates', () => {
	it('is unknown until there are two samples', () => {
		const h = remember([], s(0, 10));
		expect(rates(h, true)).toEqual({ claimed: null, fetched: null, processed: null });
	});

	it('works out a per-minute rate between the oldest and newest sample', () => {
		let h = remember([], s(0, 10));
		h = remember(h, s(30_000, 40));
		expect(rates(h, true).processed).toBe(60);
	});

	it('starts again when a counter drops (the worker restarted)', () => {
		let h = remember([], s(0, 100));
		h = remember(h, s(5_000, 110));
		h = remember(h, s(10_000, 3));
		expect(h).toEqual([s(10_000, 3)]);
		expect(rates(h, true).processed).toBeNull();
	});

	it('keeps about a minute: the samples inside it and one before', () => {
		let h: Sample[] = [];
		for (let t = 0; t <= 120_000; t += 5_000) h = remember(h, s(t, t / 1000));
		expect(h[0]!.at).toBe(60_000);
		expect(h.at(-1)!.at).toBe(120_000);
		expect(rates(h, true).processed).toBe(60);
	});

	it('is unknown for a worker that is not connected or a counter it did not report', () => {
		let h = remember([], s(0, 1));
		h = remember(h, s(5_000, 2));
		expect(rates(h, false).processed).toBeNull();
		let n = remember([], s(0, null));
		n = remember(n, s(5_000, null));
		expect(rates(n, true).processed).toBeNull();
	});
});

describe('actions', () => {
	it('offers pause, drain and quarantine to an online worker', () => {
		expect(actions(worker(1))).toEqual({
			pause: true,
			drain: true,
			resume: false,
			quarantine: true,
			release: false
		});
	});

	it('offers resume for a pause or a drain, and no drain while offline', () => {
		expect(actions(worker(1, { status: 'paused', paused: true }))).toMatchObject({
			pause: false,
			resume: true
		});
		expect(actions(worker(1, { status: 'draining' }))).toMatchObject({
			drain: false,
			resume: true
		});
		expect(actions(worker(1, { status: 'offline' }))).toMatchObject({ drain: false, pause: true });
	});

	it('offers only release to a quarantined worker', () => {
		expect(actions(worker(1, { status: 'quarantined' }))).toEqual({
			pause: false,
			drain: false,
			resume: false,
			quarantine: false,
			release: true
		});
	});
});

describe('join names and the countdown', () => {
	it('takes the names the server takes', () => {
		for (const ok of ['a', 'box-2', 'x'.repeat(63)]) expect(NAME.test(ok)).toBe(true);
		for (const bad of ['', '-a', 'a-', 'A', 'a_b', 'x'.repeat(64), 'a b'])
			expect(NAME.test(bad)).toBe(false);
	});

	it('counts down in m:ss and never below 0', () => {
		expect(secondsLeft(1000, 100_000)).toBe(900);
		expect(secondsLeft(1000, 2_000_000)).toBe(0);
		expect(countdown(900)).toBe('15:00');
		expect(countdown(61)).toBe('1:01');
		expect(countdown(-3)).toBe('0:00');
	});
});

describe('patchOf', () => {
	const w = worker(1);

	it('sends nothing when nothing changed', () => {
		expect(patchOf(w, draftOf(w))).toEqual({ patch: null });
	});

	it('sends only what changed, with both budget fields', () => {
		const d = { ...draftOf(w), intensity: 'low' as const, ram_mb: ' 256 ' };
		expect(patchOf(w, d)).toEqual({
			patch: {
				intensity: 'low',
				budget: { cpu_permille: 1000, ram_mb: 256 }
			}
		});
		expect(patchOf(w, { ...draftOf(w), dht: 'off', pool_cap: '8' })).toEqual({
			patch: { dht: 'off', pool_cap: 8 }
		});
	});

	it('names each field out of range, with its range', () => {
		const d = { ...draftOf(w), cpu_permille: '0', pool_cap: '1.5', ram_mb: '-1' };
		expect(patchOf(w, d)).toEqual({
			errors: {
				cpu_permille: { min: 1, max: 1000 },
				pool_cap: { min: 1, max: 1_000_000 },
				ram_mb: { min: 0, max: 1_048_576 }
			}
		});
	});
});
