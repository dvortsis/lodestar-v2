// "Changed from default" as the screen shows it (VA-028): every row by its name in words, and a link
// only where a Settings screen sets it. The words themselves are in `names.test.ts`.
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { expect, it, vi } from 'vitest';
import { render, waitFor, within } from '@testing-library/svelte';
import { indexView } from '../form/schema';
import OverviewScreen from './OverviewScreen.svelte';

const text = readFileSync(
	join(
		import.meta.dirname,
		'../../../../../../crates/lodestar/src/settings/golden/settings_index.txt'
	),
	'utf8'
);
const golden = JSON.parse(text.slice(text.indexOf('\n') + 1));

vi.mock('$app/paths', () => ({ resolve: (path: string) => path }));
vi.mock('$lib/api/client', () => ({
	api: { get: () => new Promise(() => {}) },
	isAbort: () => true
}));
vi.mock('../form/schema', async (original) => ({
	...(await original<typeof import('../form/schema')>()),
	loadSettingsIndex: () => Promise.resolve(indexView(golden))
}));
const CHANGED: Record<string, Record<string, unknown>> = {
	content: { torznab_adult: true },
	preferences: { density: 'compact', group_versions: false },
	integrations: { default_client: 'home', clients: [{ id: 'home', name: 'Living room' }] },
	logging: { data_until: -1 }
};
vi.mock('../form/requests', () => ({
	getSection: (section: string) =>
		Promise.resolve({
			section,
			revision: 1,
			restart_required: [],
			fields: Object.fromEntries(
				Object.entries(CHANGED[section] ?? {}).map(([name, value]) => [
					name,
					{ value, source: 'db', env: null, is_default: false }
				])
			)
		})
}));

it('names each row in words, and links it only where a Settings screen sets it', async () => {
	const { getAllByTestId } = render(OverviewScreen);
	const rows = await waitFor(() => getAllByTestId('changed-row'), { timeout: 10_000 });
	const shown = rows.map((row) => {
		const link = within(row).queryByRole('link');
		const said = row.textContent!.replace(/\s+/g, ' ').trim();
		return [said.replace(' · Saved in the app', ''), link?.getAttribute('href') ?? null];
	});
	expect(shown.sort()).toEqual(
		[
			['Adult torrents in Torznab On', '/settings/outputs#content.torznab_adult'],
			['Default client Living room', '/settings/integrations#integrations.default_client'],
			['Density Compact', '/settings/appearance#preferences.density'],
			['Download clients 1', '/settings/integrations#integrations.clients'],
			['Group versions Off', null],
			['Torrent details until Until I turn it off', '/settings/logging#logging.data_until']
		].sort()
	);
});
