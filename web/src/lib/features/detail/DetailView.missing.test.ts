// Sections that only some torrents have can't load (X-part-missing): the line shows for a torrent
// with something to show there, and goes with the next one, which has nothing.
import { configure, render, screen, waitFor } from '@testing-library/svelte';
import { expect, it, vi } from 'vitest';
import '$lib/ui/part/words'; // as the shell has, ahead
import { torrentDetail } from './fixtures';

configure({ asyncUtilTimeout: 10_000 });
vi.mock('./visibility', () => ({ watchDetailVisibility: vi.fn() }));
vi.mock('$app/paths', () => ({ resolve: (route: string) => route }));
vi.mock('./adult/AdultEnrichment.svelte', () => {
	throw new Error('did not load');
});
vi.mock('./identified/Identified.svelte', () => {
	throw new Error('did not load');
});
const { default: DetailView } = await import('./DetailView.svelte');
const { DetailModel } = await import('./model.svelte');

const source = { id: 7, name: 'A source', plugin: 'a' };
it.each([
	[
		'Adult details',
		{ adult_enrichment: { performers: [], performers_truncated: false, studio: 'A', source } }
	],
	[
		'Identified as',
		{ identified_as: { alternatives: [{ canonical_title: 'A', source }], resolved_via: null } }
	]
])('%s', async (_, extra) => {
	const model = new DetailModel();
	model.detail = torrentDetail(extra as never);
	render(DetailView, { model, mode: 'drawer' });
	expect((await screen.findByTestId('part-missing')).textContent).toContain("couldn't load");
	model.detail = torrentDetail();
	await waitFor(() => expect(screen.queryByTestId('part-missing')).toBeNull());
});
