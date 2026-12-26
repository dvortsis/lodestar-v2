// UI check (review 03 "Dialog and drawer focus return", flow-drawer-and-focus.mjs): the dialogs in
// the table below (Alerts' Create alert, Companions' update offer), opened from the keyboard, hand
// focus back to the control that opened them, whether closed with Esc or answered with Cancel.
// The drawer, the `?` sheet and the command palette are covered by ui-overlays.keyboard.test.ts
// and shell.keyboard.test.ts (palette). One case per dialog; a new one is one
// more entry in a table. Keyboard only (the `kbd` fixture fails the test on any pointer event);
// waits are conditions with a 10 s deadline, no fixed sleeps.
import type { Locator, Page } from '@playwright/test';
import {
	SettingsBackend,
	type MockLike
} from '../../src/lib/features/settings/form/testing/e2e-backend';
import type { components } from '../../src/lib/api/schema';
import type { OpenApiMock } from '../mock/openapi-mock';
import { body, hits, server } from '../search-results.fixtures';
import { dialogSettled } from '../support/dialog';
import { liveEvents } from '../support/events-server';
import { expect as baseExpect, test } from '../support/test';

const expect = baseExpect.configure({ timeout: 10_000 });
type Companion = components['schemas']['Companion'];

const SHA = '0123456789abcdef'.repeat(4);
const companion: Companion = {
	added: null,
	available: '5.0.1',
	credentials: [],
	egress: null,
	failure: null,
	health: 'healthy',
	id: 'qbittorrent',
	installed: '5.0.0',
	interface: null,
	licence: 'GPL-2.0-or-later',
	login: null,
	sign_in_as: null,
	name: 'qBittorrent',
	opt_in: false,
	refusal: null,
	runs: 'lodestar',
	sandbox: { level: 'full', reason: 'landlock' },
	sandbox_confirmed: 'full',
	held: null,
	templates: []
};

interface Case {
	name: string;
	path: string;
	mocks: (mock: OpenApiMock) => void;
	/** The control that opens the dialog, reached by Tab. */
	trigger: (page: Page) => Locator;
	/** How the dialog is open and settled. */
	dialog: (page: Page) => Promise<unknown>;
	/** The Cancel button that answers it. */
	cancel: (page: Page) => Locator;
	/** Esc is already covered for this dialog by another spec. */
	escCovered?: boolean;
}

const CASES: Case[] = [
	{
		name: 'Search, Create alert from this search',
		path: '/search?q=nature+4k&create-alert=1',
		mocks: (mock) => server(mock, () => body(hits(3))),
		trigger: (page) =>
			page.getByTestId('alert-from-search').getByRole('button', { name: 'Create alert' }),
		dialog: (page) => dialogSettled(page),
		cancel: (page) => page.getByRole('dialog').getByRole('button', { name: 'Cancel' }),
		escCovered: true // alerts.keyboard.test.ts: "Escape closes the Create alert dialog ..."
	},
	{
		name: 'Settings → Companions, the update offer',
		path: '/settings/companions',
		mocks: (mock) => {
			new SettingsBackend(
				{ sections: [] } as unknown as components['schemas']['SettingsIndex'],
				[]
			).attach(mock as unknown as MockLike);
			const on = mock.on.bind(mock) as (id: string, f: unknown) => unknown;
			on('listCompanions', { companions: [companion] });
			on('getCompanionInstallOffer', {
				id: 'qbittorrent',
				disk_read_only: false,
				licence: 'GPL-2.0-or-later',
				name: 'qBittorrent',
				replaces: '5.0.0',
				sha256: SHA,
				sandbox: { level: 'full', reason: 'landlock' },
				size_bytes: 12_582_912,
				version: '5.0.1'
			});
		},
		trigger: (page) => page.getByRole('button', { name: 'Update' }),
		dialog: (page) => dialogSettled(page),
		cancel: (page) => page.getByRole('dialog').getByRole('button', { name: 'Cancel' })
	}
];

for (const c of CASES) {
	test.describe(`focus returns: ${c.name}`, () => {
		for (const how of c.escCovered ? (['Cancel'] as const) : (['Esc', 'Cancel'] as const)) {
			test(`closed with ${how}`, async ({ page, go, mock, kbd }) => {
				await liveEvents(page);
				c.mocks(mock);
				await go(c.path);
				const trigger = c.trigger(page);
				await expect(trigger).toBeVisible();
				await kbd.tabTo(trigger, 80);
				await kbd.press('Enter');
				await c.dialog(page);
				if (how === 'Esc') await kbd.press('Escape');
				else {
					await kbd.tabTo(c.cancel(page), 20);
					await kbd.press('Enter');
				}
				await expect(page.getByRole('dialog')).toHaveCount(0);
				await expect(trigger).toBeFocused();
			});
		}
	});
}
