import { afterEach, expect, it, vi } from 'vitest';
import { render, screen } from '@testing-library/svelte';
import { fromStore, writable } from 'svelte/store';
import NetworkStep from './NetworkStep.svelte';
import { wizardServer } from './testing/server';

afterEach(() => vi.unstubAllGlobals());

it('checks nothing while the crawl is held, and starts once it runs', async () => {
	const server = wizardServer();
	vi.stubGlobal('fetch', server.fetch);
	const held = writable(true);
	const now = fromStore(held);
	render(NetworkStep, { context: new Map([['wizard-held', () => now.current]]) });
	await screen.findByText('This check runs once crawling starts.');
	expect(server.netCalls).toEqual([]);
	held.set(false);
	await screen.findAllByText('Reachable');
	expect(server.netCalls).toEqual(['GET']);
});
