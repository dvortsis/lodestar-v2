// Workers gate WK-G (architecture §19.7 and §19.8): with a worker fleet present (mocked API),
// Settings → Workers lists the fleet with every status as icon + text, Insights' "By worker" and
// "Marginal gain" tables render one row per worker, and the top-bar pill names the fleet. Each
// surface passes axe (WCAG 2.2 AA). Name ends in `routes.test.ts` so the `core` project runs it.
import { expectNoA11yViolations } from './a11y';
import { crawlerEvent, engage, liveEvents } from './support/events-server';
import { expect as baseExpect, test } from './support/test';
import { discoverFixture } from '../src/lib/features/insights/stages/fixtures';
import { joinCommands, list, worker } from '../src/lib/features/workers/fixtures';

const expect = baseExpect.configure({ timeout: 10_000 });

const fleet = list([
	worker(1, { name: 'alpha' }),
	worker(2, { name: 'beta', status: 'draining' }),
	worker(3, { name: 'gamma', status: 'offline', last_seen_at: null }),
	worker(4, {
		name: 'delta',
		status: 'quarantined',
		quarantine: { reason: 'admin', since: 1_700_000_000 }
	})
]);
const byWorker = [
	{ worker: 0, granted: 1000, marginal: 250, rediscovered: 10, dropped: 2 },
	{ worker: 1, granted: 400, marginal: 100, rediscovered: 4, dropped: 1 },
	{ worker: 2, granted: 0, marginal: 0, rediscovered: 0, dropped: 0 }
];

test.beforeEach(async ({ page, mock }) => {
	await page.setViewportSize({ width: 1366, height: 800 });
	mock.on('listWorkers', fleet);
	mock.on('getInsightsDiscover', discoverFixture({ by_worker: byWorker }));
	mock.on('insightsFleetSummary', {
		fleet: {
			workers: 4,
			online: 1,
			draining: 1,
			paused: 0,
			offline: 1,
			quarantined: 1,
			stored_per_hour: 4200
		}
	});
});

test('Settings → Workers: every status is icon + text, numbers have test ids, axe passes', async ({
	page,
	go
}) => {
	await go('/settings/workers');
	await expect(page.getByRole('heading', { level: 1, name: 'Workers' })).toBeVisible();
	const table = page.getByTestId('workers-table');
	await expect(table.locator('tbody tr')).toHaveCount(4);
	for (const [id, status, text] of [
		[1, 'online', 'Online'],
		[2, 'draining', 'Draining'],
		[3, 'offline', 'Offline'],
		[4, 'quarantined', 'Quarantined']
	] as const) {
		const row = table.locator(`tr[data-worker="${id}"]`);
		const label = row.locator(`[data-status="${status}"]`);
		await expect(label).toContainText(text);
		// The icon is decorative; the word carries the state.
		await expect(label.locator('svg[aria-hidden="true"]').first()).toBeVisible();
		await expect(row.getByTestId('worker-rate')).toBeVisible();
		await expect(row.getByTestId('worker-spool')).toBeVisible();
		await expect(row.getByTestId('worker-leases')).toBeVisible();
	}
	await expectNoA11yViolations(page);
});

test('a drained worker that is offline says so, and Resume ends the drain', async ({
	page,
	go,
	mock
}) => {
	const drained = worker(5, { name: 'epsilon', status: 'offline', drained: true });
	mock.on('listWorkers', list([drained]));
	mock.on('resumeWorker', { ...drained, drained: false });
	await go('/settings/workers');
	await page.locator('tr[data-worker="5"]').getByRole('button').first().click();
	const drawer = page.getByTestId('worker-drawer');
	await expect(drawer.locator('[data-status]')).toContainText('Drained');
	await expect(drawer.getByText('Download limit')).toHaveCount(0);
	await expectNoA11yViolations(page, { include: ['[data-testid="worker-drawer"]'] });
	await drawer.getByRole('button', { name: 'Resume' }).click();
	await expect(drawer.locator('[data-status]')).toContainText('Offline');
	await expect(drawer.getByRole('button', { name: 'Resume' })).toHaveCount(0);
});

test('Insights: the By worker table has a row per worker and passes axe', async ({ page, go }) => {
	await go('/insights/discover');
	const section = page.getByTestId('insights-workers');
	await expect(section.getByRole('heading', { name: 'By worker' })).toBeVisible();
	const rows = page.getByTestId('insights-workers-table').locator('tbody tr');
	await expect(rows).toHaveCount(3);
	await expect(rows.nth(0)).toContainText('This server');
	await expect(rows.nth(0)).toContainText('1,000');
	await expect(rows.nth(1)).toContainText('alpha');
	await expect(rows.nth(2)).toContainText('beta');
	await expectNoA11yViolations(page, { include: ['[data-testid="insights-workers"]'] });
});

test('Insights: the Marginal gain view defines itself, shows shares and passes axe', async ({
	page,
	go
}) => {
	await go('/insights/discover');
	const section = page.getByTestId('insights-marginal');
	await expect(section.getByRole('heading', { name: 'Marginal gain ≈' })).toBeVisible();
	await expect(page.getByTestId('insights-marginal-definition')).toContainText(
		'no other worker claimed'
	);
	const rows = page.getByTestId('insights-marginal-table').locator('tbody tr');
	await expect(rows).toHaveCount(3);
	await expect(rows.nth(0)).toContainText('This server');
	await expect(rows.nth(0)).toContainText('25%');
	await expect(rows.nth(1)).toContainText('25%');
	// A worker granted nothing has no share: a dash, never 0%.
	await expect(rows.nth(2)).not.toContainText('0%');
	await expectNoA11yViolations(page, { include: ['[data-testid="insights-marginal"]'] });
});

test('the top-bar pill names the fleet and passes axe', async ({ page, go }) => {
	await liveEvents(page, crawlerEvent());
	await go('/search');
	await engage(page);
	const pill = page.getByTestId('status-pill');
	await expect(pill).toHaveAttribute('data-state', 'crawling');
	await expect(page.getByTestId('status-pill-fleet')).toContainText('4 workers');
	await expect(page.getByTestId('status-pill-fleet')).toContainText('1 offline');
	await expect(page.getByTestId('status-pill-fleet')).toContainText('4.2K/h');
	await expectNoA11yViolations(page, { include: ['[data-testid="status-pill"]'] });
});

test.describe('Add a worker', () => {
	for (const [width, height] of [
		[1366, 900],
		[390, 844]
	] as const)
		test(`the box shows the whole command for every kind of install, at ${width} px`, async ({
			page,
			go,
			mock
		}) => {
			await page.setViewportSize({ width, height });
			const [address, token, name] = [
				'https://192.168.1.10:8091',
				`lsj1-${'x'.repeat(43)}`,
				'cabin-2'
			];
			const commands = joinCommands(address, token, name);
			mock.on('createWorkerToken', () => ({
				status: 201,
				body: { address, name, token, expires_at: Math.floor(Date.now() / 1000) + 900, commands }
			}));
			await go('/settings/workers');
			await page.getByTestId('workers-add').click();
			const dialog = page.getByRole('dialog', { name: 'Add a worker' });
			await dialog.getByLabel('Worker name').fill(name);
			await dialog.getByLabel('Your admin password').fill('e2e-password');
			await dialog.getByTestId('add-create').click();
			const box = dialog.getByTestId('add-command');
			for (const [label, command] of [
				['Command line', commands.cli_read],
				['Docker', commands.docker_run],
				['Compose', commands.compose],
				['Unraid', commands.unraid],
				['Windows', commands.windows]
			] as const) {
				await dialog.getByText(label, { exact: true }).click();
				await expect(box).toHaveValue(command);
				// Nothing to scroll to inside the box, and it takes no more than half the window.
				await expect
					.poll(() => box.evaluate((el) => el.scrollHeight - el.clientHeight), { message: label })
					.toBeLessThanOrEqual(0);
				expect((await box.boundingBox())!.height, label).toBeLessThanOrEqual(height / 2 + 1);
			}
			// In a window too low for it, the box stops at half the window and scrolls.
			await dialog.getByText('Compose', { exact: true }).click();
			await page.setViewportSize({ width, height: 400 });
			await expect
				.poll(async () => Math.round((await box.boundingBox())!.height))
				.toBeLessThanOrEqual(200);
			expect(await box.evaluate((el) => el.scrollHeight > el.clientHeight)).toBe(true);
		});
});
