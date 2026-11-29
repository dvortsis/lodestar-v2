import { beforeEach, describe, expect, it, vi } from 'vitest';

const state = vi.hoisted(() => ({ answer: (): Promise<unknown> => Promise.resolve({}) }));
vi.mock('$lib/api/client', () => ({ api: { get: () => state.answer() } }));

import { guideUrl, loadRepository } from './repository';

beforeEach(() => (state.answer = () => Promise.resolve({})));

describe('loadRepository', () => {
	it('returns a plain https repository, without a trailing slash or .git', async () => {
		state.answer = () =>
			Promise.resolve({ repository: 'https://github.com/example/lodestar.git/' });
		expect(await loadRepository()).toBe('https://github.com/example/lodestar');
	});

	it.each([
		'http://github.com/example/lodestar',
		'javascript:alert(1)',
		'https://user@github.com/example/lodestar',
		'https://github.com/example/lodestar?x=1',
		'https://github.com/example/lodestar#top',
		'',
		'not a url'
	])('refuses %j', async (repository) => {
		state.answer = () => Promise.resolve({ repository });
		expect(await loadRepository()).toBeNull();
	});

	it('is null when the request fails, so help shows text only', async () => {
		state.answer = () => Promise.reject(new Error('500'));
		expect(await loadRepository()).toBeNull();
	});
});

it('builds a guide address on the default branch', () => {
	expect(guideUrl('https://github.com/example/lodestar', '06-troubleshooting.md')).toBe(
		'https://github.com/example/lodestar/blob/main/docs/user/06-troubleshooting.md'
	);
});
