// Filters & Safety shows the server's pack conditions: a warning at the top with each one worded,
// and a mark on each pack a condition reaches. The wire is a scripted fetch.
import { afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { configure, render, screen, within } from '@testing-library/svelte';
import FiltersScreen from './FiltersScreen.svelte';
import { mockFetch } from '../flows/testing/fetch';

configure({ defaultHidden: true, asyncUtilTimeout: 10_000 });

const overview = (over: Record<string, unknown> = {}) => ({
	allow: [],
	core: [],
	cs1_entries: 0,
	exceptions: [],
	ip_ranges: 0,
	overrides: [],
	pack_conditions: [],
	packs: [
		{ id: 'malware', on: true, rules: [{ id: 'MW-2' }] },
		{ id: 'spam', on: true, rules: [{ id: 'SP-4' }] }
	],
	packs_seeded_over_rules: null,
	pending_floor_removals: [],
	pending_pack_versions: [],
	quarantine: 0,
	rules: [],
	subscriptions: [],
	version: 4,
	...over
});

function setup(over: Record<string, unknown> = {}) {
	const net = mockFetch();
	net.on('GET /filters', { body: overview(over) });
	net.on('GET /filters/queue', { body: { decisions_30d: [], next_cursor: null, quarantine: [] } });
	net.on('GET /settings/content', { body: { revision: 1, fields: {} } });
	net.on('GET /filters/fixtures', { body: { packs: { passes: true, error: null, packs: [] } } });
	return render(FiltersScreen);
}
afterEach(() => vi.unstubAllGlobals());
beforeAll(async () => {
	await Promise.all([
		import('./PackConditions.svelte'),
		import('./Queue.svelte'),
		import('./Packs.svelte'),
		import('./packs/PacksScreen.svelte')
	]);
}, 15_000);

describe('pack conditions', () => {
	it('words each reported condition in one warning, and marks the packs they reach', async () => {
		setup({
			pack_conditions: ['packs.lost', 'packs.skipped.MW-2', 'packs.sp4.row.3', 'packs.new-thing'],
			packs_seeded_over_rules: 1_700_000_000
		});
		const notice = await screen.findByTestId('filters-pack-conditions');
		expect(within(notice).getByRole('status')).toBeTruthy();
		expect(notice.textContent).toContain("aren't running exactly as you accepted them");
		expect(within(notice).getByTestId('pack-condition-lost').textContent).toContain(
			'Every pack rule runs its interim mode'
		);
		expect(within(notice).getByTestId('pack-condition-skipped').textContent).toContain('MW-2');
		expect(within(notice).getByTestId('pack-condition-sp4_row').textContent).toContain('row 3');
		const other = within(notice).getByTestId('pack-condition-other');
		expect(other.querySelector('code')?.textContent).toBe('packs.new-thing');
		expect(within(notice).getByTestId('pack-condition-seeded').textContent).toMatch(/2023/);
		expect(within(notice).getByTestId('pack-conditions-interim')).toBeTruthy();
		// One notice on the screen, and both packs marked (the record is lost for every rule).
		expect(screen.getAllByTestId('filters-pack-conditions')).toHaveLength(1);
		expect(await screen.findByTestId('pack-condition-badge-malware')).toBeTruthy();
		expect(screen.getByTestId('pack-condition-badge-spam').textContent).toContain(
			'Not as accepted'
		);
	});

	it('marks only the pack a rule-scoped condition names', async () => {
		setup({ pack_conditions: ['packs.override.SP-4'] });
		expect((await screen.findByTestId('pack-condition-override')).textContent).toContain('SP-4');
		expect(await screen.findByTestId('pack-condition-badge-spam')).toBeTruthy();
		expect(screen.queryByTestId('pack-condition-badge-malware')).toBeNull();
		expect(screen.queryByTestId('pack-conditions-interim')).toBeNull();
	});

	it('explains interim mode when the two version copies differ', async () => {
		setup({ pack_conditions: ['packs.differ'] });
		expect(await screen.findByTestId('pack-condition-differ')).toBeTruthy();
		expect(screen.getByTestId('pack-conditions-interim')).toBeTruthy();
	});

	it('shows the seeding report alone', async () => {
		setup({ packs_seeded_over_rules: 0 });
		expect(await screen.findByTestId('pack-condition-seeded')).toBeTruthy();
	});

	it('shows nothing when the server reports nothing', async () => {
		setup();
		await screen.findByTestId('pack-malware');
		expect(screen.queryByTestId('filters-pack-conditions')).toBeNull();
		expect(screen.queryByTestId('pack-condition-badge-malware')).toBeNull();
		expect(screen.queryByTestId('pack-condition-badge-spam')).toBeNull();
	});
});
