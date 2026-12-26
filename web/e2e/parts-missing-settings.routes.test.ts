// A part of a Settings screen that can't load, one row per place (parts-missing.routes.test.ts has
// the rest of the app): no uncaught error, the place or the press says so, and the screen stays.
// Name ends in `routes.test.ts` so the `core` project runs it.
import type { Page } from '@playwright/test';
import type { components } from '../src/lib/api/schema';
import {
	SettingsBackend,
	type MockLike
} from '../src/lib/features/settings/form/testing/e2e-backend';
import { list, worker } from '../src/lib/features/workers/fixtures';
import type { OpenApiMock } from './mock/openapi-mock';
import { expect } from './search-results.fixtures';
import { updates } from './support/about';
import { liveEvents } from './support/events-server';
import { TEXT, line, toast, without } from './support/missing';
import { test } from './support/test';

type Companion = components['schemas']['Companion'];
const none = { sections: [] } as unknown as components['schemas']['SettingsIndex'];
const answers = (mock: OpenApiMock) =>
	mock.on.bind(mock) as unknown as (id: string, f: unknown) => void;

test.beforeEach(({ page }) => liveEvents(page));

/** The same press twice: one message, and the screen is still there to press. */
async function pressTwice(page: Page, press: () => Promise<void>, text = TEXT) {
	await press();
	await expect(toast(page, text)).toBeVisible();
	await press();
	await expect(toast(page, text)).toHaveCount(1);
}

test.describe('Companions', () => {
	const row: Companion = {
		added: null,
		available: '5.0.1',
		credentials: ['webui_password'],
		egress: { from: 'saved', setting: { route: 'direct' } },
		failure: null,
		health: 'healthy',
		id: 'qbittorrent',
		installed: '5.0.0',
		interface: 'follows',
		licence: 'GPL-2.0-or-later',
		login: { ask: 'always', changed: null, user: 'lodestar' },
		sign_in_as: 'lodestar',
		name: 'qBittorrent',
		opt_in: false,
		refusal: null,
		runs: 'lodestar',
		sandbox: { level: 'full', reason: 'landlock' },
		sandbox_confirmed: 'full',
		held: null,
		templates: ['compose']
	};
	const serve = (mock: OpenApiMock, over: Partial<Companion> = {}) => {
		new SettingsBackend(none, []).attach(mock as unknown as MockLike);
		const on = answers(mock);
		const now = { ...row, ...over };
		on('listCompanions', { companions: [now] });
		on('getCompanion', now);
		on('getCompanionInstallOffer', {
			id: 'qbittorrent',
			licence: 'GPL-2.0-or-later',
			name: 'qBittorrent',
			replaces: '5.0.0',
			sha256: '0123456789abcdef'.repeat(4),
			sandbox: { level: 'full', reason: 'landlock' },
			size_bytes: 12_582_912,
			version: '5.0.1'
		});
	};
	const name = (page: Page) => page.getByRole('heading', { name: 'qBittorrent' });

	for (const [part, button] of [
		['Logs', 'Logs'],
		['Route', 'Change route'],
		['LoginAsk', 'Login setting'],
		['Credentials', 'Passwords and keys'],
		['Templates', 'Run as its own container']
	] as const)
		test(`${button}: the line, in the panel's place`, async ({ page, go, mock }) => {
			serve(mock);
			await without(page, [`features/settings/companions/${part}.svelte`], async () => {
				await go('/settings/companions');
				await page.getByRole('button', { name: button }).click();
				await expect(line(page)).toHaveText(TEXT);
				await expect(name(page)).toBeVisible();
			});
		});

	for (const [part, over] of [
		[
			'Added',
			{ added: { address: 'http://192.168.1.5:8080', confirmed: false, seen: 'no_answer' } }
		],
		['Login', {}]
	] as [string, Partial<Companion>][])
		test(`${part}: the line, when the server sent something for it`, async ({ page, go, mock }) => {
			serve(mock, over);
			await without(page, [`features/settings/companions/${part}.svelte`], async () => {
				await go('/settings/companions');
				await expect(line(page)).toHaveText(TEXT);
				await expect(name(page)).toBeVisible();
			});
		});

	test('the dialogs to update and to remove: the press says so', async ({ page, go, mock }) => {
		serve(mock);
		answers(mock)('getCompanionRemoval', { deletes: [], id: 'qbittorrent', removed: false });
		await without(page, ['features/settings/companions/InstallDialog.svelte'], async () => {
			await go('/settings/companions');
			await pressTwice(page, () => page.getByRole('button', { name: 'Update' }).click());
		});
		await without(page, ['features/settings/companions/RemoveDialog.svelte'], async () => {
			await page.getByRole('button', { name: 'Dismiss' }).click();
			await page.getByRole('button', { name: 'Remove', exact: true }).click();
			await expect(toast(page)).toBeVisible();
		});
	});
});

test.describe('Workers', () => {
	test.beforeEach(({ mock }) => {
		mock.on(
			'listWorkers',
			list([
				worker(1, { name: 'alpha' }),
				worker(4, {
					name: 'delta',
					status: 'quarantined',
					quarantine: { reason: 'admin', since: 1_700_000_000 }
				})
			])
		);
	});
	const open = (page: Page, name: string) =>
		page.getByTestId('workers-table').getByRole('button', { name }).click();

	test("a worker's drawer: the press says so", async ({ page, go }) => {
		await without(page, ['features/workers/WorkerDrawer.svelte'], async () => {
			await go('/settings/workers');
			await pressTwice(page, () => open(page, 'alpha'));
		});
	});

	test('Add worker: the press says so', async ({ page, go }) => {
		await without(page, ['features/workers/AddWorkerDialog.svelte'], async () => {
			await go('/settings/workers');
			await pressTwice(page, () => page.getByTestId('workers-add').click());
		});
	});

	for (const [dialog, button, who] of [
		['Release', 'Release…', 'delta'],
		['Revoke', 'Revoke…', 'alpha'],
		['Purge', 'Purge data from this worker…', 'alpha']
	] as const)
		test(`${dialog}: the press says so, and the drawer stays`, async ({ page, go }) => {
			await without(page, [`features/workers/${dialog}Dialog.svelte`], async () => {
				await go('/settings/workers');
				await open(page, who);
				const drawer = page.getByRole('dialog', { name: who });
				await pressTwice(page, () => drawer.getByRole('button', { name: button }).click());
				await expect(drawer).toBeVisible();
			});
		});
});

test.describe('Filters', () => {
	const HASH = 'a'.repeat(40);
	test.beforeEach(({ mock }) => {
		mock.on('getFilters', {
			allow: [],
			core: [{ id: 'CS-4a', on: true, floor: false, action: 'quarantine' }],
			cs1_entries: 12,
			exceptions: [],
			ip_ranges: 0,
			overrides: [],
			pack_conditions: [],
			packs: [],
			packs_seeded_over_rules: null,
			pending_floor_removals: [],
			pending_pack_versions: [],
			quarantine: 1,
			rules: [],
			subscriptions: [],
			version: 4
		});
		mock.on('getFilterQueue', {
			decisions_30d: [],
			next_cursor: null,
			quarantine: [
				{
					hash: HASH,
					rule: 'CS-4a',
					at: 1,
					expires_at: 2,
					sealed: true,
					adult_hold: false,
					pack_review: false
				}
			]
		});
	});
	const FLOWS = 'features/filters/flows-door.ts';

	test('Rule packs: the line in their place', async ({ page, go }) => {
		await without(page, ['features/filters/screens/Packs.svelte'], async () => {
			await go('/settings/filters');
			await expect(line(page)).toHaveText(TEXT);
			await expect(page.getByTestId(`queue-${HASH}`)).toBeVisible();
		});
	});

	for (const [name, id] of [
		['Add exception', 'override-add'],
		['Reveal name', `queue-reveal-${HASH}`]
	] as const)
		test(`${name}: the press says so`, async ({ page, go }) => {
			await without(page, [FLOWS], async () => {
				await go('/settings/filters');
				await pressTwice(page, () => page.getByTestId(id).click());
			});
		});

	test('a change: the screen says so in its own words', async ({ page, go }) => {
		await without(page, [FLOWS], async () => {
			await go('/settings/filters');
			await page.getByTestId('core-switch-CS-4a').click();
			await expect(page.getByTestId('filters-dialog-failed')).toBeVisible();
			await expect(toast(page)).toHaveCount(0);
		});
	});
});

test.describe('Updates', () => {
	const serve = (mock: OpenApiMock) => {
		new SettingsBackend(none, []).attach(mock as unknown as MockLike);
		const on = answers(mock);
		on('getSystem', { deployment: { kind: 'docker' } });
		on(
			'getUpdates',
			updates({
				rollback: { available: true, lost_torrents: 2, reason: null, to_version: '0.5.1' } as never
			})
		);
	};

	test('Roll back: the press says so, and sends nothing', async ({ page, go, mock }) => {
		serve(mock);
		await without(page, ['features/settings/security/PasswordDialog.svelte'], async () => {
			await go('/settings/updates');
			await pressTwice(page, () => page.getByTestId('updates-rollback').click());
			expect(mock.calls('rollbackUpdate')).toHaveLength(0);
		});
	});
});
