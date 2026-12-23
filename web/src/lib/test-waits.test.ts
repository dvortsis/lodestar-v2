import { getConfig } from '@testing-library/svelte';
import { describe, expect, it, vi } from 'vitest';

describe('waits last at least 10 s unless a call says otherwise (CLAUDE.md, vitest-setup.ts)', () => {
	it("Testing Library's findBy… and waitFor", () => {
		expect(getConfig().asyncUtilTimeout).toBeGreaterThanOrEqual(10_000);
	});

	// Vitest's own waits can't be asked for their limit, so each waits for something that comes well
	// after the 1 s they would otherwise give it.
	const LATE_MS = 1_500;
	const late = () => {
		const at = performance.now() + LATE_MS;
		return () => performance.now() >= at;
	};

	it.concurrent('vi.waitFor', async () => {
		const here = late();
		await vi.waitFor(() => {
			if (!here()) throw new Error('not yet');
		});
	});

	it.concurrent('vi.waitFor with other options', async () => {
		const here = late();
		await vi.waitFor(
			() => {
				if (!here()) throw new Error('not yet');
			},
			{ interval: 20 }
		);
	});

	it.concurrent('vi.waitUntil', async () => {
		await vi.waitUntil(late());
	});

	it.concurrent('expect.poll', async ({ expect }) => {
		await expect.poll(late()).toBe(true);
	});

	it("keeps a call's own limit", async () => {
		const never = () => {
			throw new Error('never');
		};
		const start = performance.now();
		await expect(vi.waitFor(never, 1)).rejects.toThrow('never'); // eslint-disable-line no-restricted-syntax -- the limit is what's tested
		await expect(vi.waitFor(never, { timeout: 1 })).rejects.toThrow('never'); // eslint-disable-line no-restricted-syntax -- as above
		expect(performance.now() - start).toBeLessThan(10_000);
	});
});
