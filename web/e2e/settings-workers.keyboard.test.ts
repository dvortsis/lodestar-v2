// Settings → Workers (WK-16) by keyboard alone, with axe: problems first; a worker's drawer with its
// facts and a one-line ask before quarantining; Add worker shows the join token once and drops it
// when closed; the off notice says how to turn workers on. Waits are conditions only. No secret is
// printed.
import { expectNoA11yViolations } from './a11y';
import { expect as baseExpect, test } from './support/test';
import {
	SettingsBackend,
	type MockLike
} from '../src/lib/features/settings/form/testing/e2e-backend';
import { list, worker } from '../src/lib/features/workers/fixtures';
import type { WorkerList } from '../src/lib/features/workers/logic';

const expect = baseExpect.configure({ timeout: 10_000 });
const TOKEN = 'lsj1e2eTOKENneverprinted';

test.describe('keyboard: Settings → Workers', () => {
	let current: WorkerList;
	let quarantined: number[];
	let tokens: unknown[];
	test.beforeEach(async ({ mock }) => {
		new SettingsBackend().attach(mock as unknown as MockLike);
		const on = mock.on.bind(mock) as (id: string, f: unknown) => unknown;
		current = list([
			worker(1, { name: 'alpha' }),
			worker(2, { name: 'beta', status: 'offline', last_seen_at: null }),
			worker(3, { name: 'gamma', clock_skewed: true, clock_offset_ms: 95_000 })
		]);
		quarantined = [];
		tokens = [];
		on('listWorkers', () => ({ status: 200, body: current }));
		on('quarantineWorker', () => {
			quarantined.push(1);
			const w = worker(1, {
				name: 'alpha',
				status: 'quarantined',
				quarantine: { reason: 'admin', since: Math.floor(Date.now() / 1000) }
			});
			current = { ...current, workers: current.workers.map((x) => (x.id === 1 ? w : x)) };
			return { status: 200, body: w };
		});
		on('createWorkerToken', (req: { postDataJSON(): unknown }) => {
			tokens.push(req.postDataJSON());
			return {
				status: 201,
				body: {
					address: 'https://192.0.2.10:7441',
					name: 'box-2',
					expires_at: Math.floor(Date.now() / 1000) + 900,
					token: TOKEN,
					commands: {
						cli: `lodestar worker ${TOKEN}`,
						cli_read: "bash -c 'read -rs T; lodestar worker'",
						compose: `LODESTAR_TOKEN: ${TOKEN}`,
						docker_run: `docker run -e LODESTAR_TOKEN=${TOKEN} lodestar`,
						unraid: `Token: ${TOKEN}`,
						windows: `Token: ${TOKEN}`
					}
				}
			};
		});
	});

	test('problems first; the drawer asks once before quarantining', async ({ page, go, kbd }) => {
		await go('/settings/workers');
		await expect(page.getByRole('heading', { level: 1, name: 'Workers' })).toBeVisible();
		const names = page.getByRole('button', { name: /^(alpha|beta|gamma)$/ });
		await expect(names).toHaveText(['beta', 'gamma', 'alpha']);
		await expectNoA11yViolations(page);

		const alpha = page.getByRole('button', { name: 'alpha', exact: true });
		await kbd.tabTo(alpha, 40);
		await kbd.press('Enter');
		const drawer = page.getByRole('dialog', { name: 'alpha' });
		await expect(drawer.getByTestId('worker-drawer')).toBeVisible();
		await expect(drawer.locator('[data-fact="ips"]')).toHaveText('203.0.113.7');
		await expectNoA11yViolations(page);

		await kbd.tabTo(drawer.getByRole('button', { name: 'Quarantine' }), 30);
		await kbd.press('Enter');
		const ask = drawer.getByTestId('worker-quarantine-ask');
		await expect(ask).toContainText('Quarantine alpha?');
		await expect(ask.getByRole('button', { name: 'Cancel' })).toBeFocused();
		await kbd.press('Enter');
		await expect(ask).toBeHidden();
		expect(quarantined).toEqual([]);

		await kbd.tabTo(drawer.getByRole('button', { name: 'Quarantine' }), 30);
		await kbd.press('Enter');
		await kbd.tabTo(drawer.getByTestId('worker-quarantine-confirm'), 5);
		await kbd.press('Enter');
		await expect(drawer.getByRole('button', { name: 'Release…' })).toBeVisible();
		expect(quarantined).toEqual([1]);
		await page.keyboard.press('Escape');
		await expect(drawer).toBeHidden();
		await expect(alpha).toBeFocused();
	});

	test('Add worker shows the join token once and drops it when closed', async ({
		page,
		go,
		kbd
	}) => {
		await go('/settings/workers');
		const add = page.getByTestId('workers-add');
		await kbd.tabTo(add, 40);
		await kbd.press('Enter');
		const dialog = page.getByRole('dialog', { name: 'Add a worker' });
		await expect(dialog.getByLabel('Worker name')).toBeFocused();
		await page.keyboard.type('box-2');
		await kbd.tabTo(dialog.getByLabel('Your admin password'));
		await page.keyboard.type('e2e-password');
		await page.keyboard.press('Enter');
		await expect(dialog.getByTestId('add-token')).toHaveValue(TOKEN);
		await expect(dialog.getByTestId('add-command')).toBeFocused();
		await expect(dialog.locator('input[type="password"]')).toHaveCount(0);
		expect(tokens).toEqual([{ name: 'box-2', password: 'e2e-password' }]);
		await expectNoA11yViolations(page);

		await page.keyboard.press('Escape');
		await expect(dialog).toBeHidden();
		await expect(add).toBeFocused();
		expect(await page.content()).not.toContain(TOKEN);
		await kbd.press('Enter');
		await expect(dialog.getByLabel('Worker name')).toHaveValue('');
		await expect(dialog.getByTestId('add-token')).toHaveCount(0);
	});

	test('says workers are off and how to turn them on', async ({ page, go }) => {
		current = list([], { allowed: false });
		await go('/settings/workers');
		await expect(page.getByTestId('workers-off')).toContainText(
			'set enabled = true under [cluster] in config.toml'
		);
		await expect(page.getByTestId('workers-add')).toHaveCount(0);
		await expectNoA11yViolations(page);
	});
});
