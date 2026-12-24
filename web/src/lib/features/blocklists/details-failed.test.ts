import { afterEach, describe, expect, it, vi } from 'vitest';
import { configure, render, screen } from '@testing-library/svelte';
import { mockFetch } from '../filters/flows/testing/fetch';
import BlocklistsScreen from './BlocklistsScreen.svelte';
import { connected, subscriptions } from './fixtures';

configure({ asyncUtilTimeout: 10_000 });
vi.setConfig({ testTimeout: 30_000 });
afterEach(() => vi.unstubAllGlobals());

vi.mock('./ListReading.svelte', () => {
	throw new Error('chunk failed');
});

describe('the list details chunk fails', () => {
	it('says so, and the list keeps its buttons', async () => {
		const net = mockFetch();
		net.on('GET /filters/subscriptions', {
			body: subscriptions({ connected: [connected(4, { error: 'its reason' }, true)] })
		});
		render(BlocklistsScreen);
		await screen.findByText("Part of this list's details couldn't load.");
		expect(screen.getByRole('button', { name: /Accept anyway/ })).toBeTruthy();
		expect(screen.getByRole('button', { name: /Keep previous/ })).toBeTruthy();
	});
});
