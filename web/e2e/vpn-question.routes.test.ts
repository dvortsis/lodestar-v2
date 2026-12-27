// The question before the first crawl (X-setup-vpn-first): it comes right after the password and at
// each sign-in while nobody has answered, never on a page that's only opened; and Search, Discover
// and Insights say that crawling waits for it. Phone and desktop width.
import { discoverResponse, newest } from '../src/lib/features/discover/testing';
import { crawlerFixture, overviewFixture } from '../src/lib/features/insights/overview/fixtures';
import { expectNoA11yViolations } from './a11y';
import { crawlerEvent, engage, liveEvents } from './support/events-server';
import { expect as baseExpect, test } from './support/test';

const expect = baseExpect.configure({ timeout: 15_000 });
const signedIn = { logged_in: true, notice_required: false, setup_required: false };
const START = {
	container: false,
	interfaces: [
		{ name: 'wg0', address: '10.8.0.2', vpn: true },
		{ name: 'eth0', address: '192.168.1.5', vpn: false }
	],
	restart_required: false,
	waiting: true
};
const ANSWERED = { ...START, interfaces: [], waiting: false };
const waits = crawlerEvent({
	paused: true,
	waiting: 'answer',
	dht_nodes: 0,
	fetch_active: 0,
	fetch_pending: 0,
	fetched: 0,
	harvested: 0,
	searchable: 0,
	stored: 0,
	torrents: 0
});

for (const width of [390, 1366]) {
	test.describe(`the question before the first crawl at ${width} px`, () => {
		test.beforeEach(async ({ page, mock }) => {
			await page.setViewportSize({ width, height: 844 });
			mock.on('getAuthStatus', signedIn);
			mock.on('getCrawlStart', START);
		});

		test('every state is accessible, and its heading takes focus without a ring', async ({
			page,
			go,
			mock
		}) => {
			await go('/welcome');
			const title = page.getByRole('heading', { level: 1, name: 'Do you use a VPN?' });
			await expect(title).toBeFocused();
			await expect(title).toHaveCSS('outline-style', 'none');
			await expectNoA11yViolations(page);

			await page.getByRole('button', { name: 'Yes', exact: true }).click();
			await expect(page.getByLabel('wg0 (10.8.0.2)')).toBeVisible();
			await expect(page.getByLabel('eth0 (192.168.1.5)')).toBeHidden();
			await expectNoA11yViolations(page);

			// Can't restart itself: how to, and nothing crawls meanwhile.
			mock.on('answerCrawlStart', { ...ANSWERED, restart_required: true });
			mock.on('getSystem', () => ({
				status: 200,
				body: {
					...(mock.operations.find((o) => o.id === 'getSystem')!.example!.body as object),
					restart: {
						available: false,
						estimated_seconds: 3,
						hint: 'Close Lodestar and start it again.',
						method: 'manual'
					}
				}
			}));
			await page.getByLabel('wg0 (10.8.0.2)').check();
			await page.getByRole('button', { name: 'Start crawling' }).click();
			await expect(page.getByText('Close Lodestar and start it again.')).toBeVisible();
			await expect(page.getByTestId('vpn-question')).toContainText('nothing crawls until then');
			expect(mock.calls('answerCrawlStart')[0]!.postDataJSON()).toEqual({
				vpn: true,
				interface: 'wg0'
			});
			await expectNoA11yViolations(page);
			await page.getByRole('button', { name: 'Continue without crawling' }).click();
			await expect(page.getByTestId('wizard-hold')).toContainText('starts when Lodestar restarts');
			await expectNoA11yViolations(page);
		});

		test('one click starts it, and the wizard follows without a ring on its heading', async ({
			page,
			go,
			mock
		}) => {
			mock.on('answerCrawlStart', ANSWERED);
			await go('/welcome');
			await page.getByRole('button', { name: 'No, start now' }).click();
			const title = page.getByRole('heading', { level: 1, name: 'Finish setting up' });
			await expect(title).toBeVisible();
			await expect(title).toHaveCSS('outline-style', 'none');
			await expect(page.getByTestId('wizard-hold')).toHaveCount(0);
			expect(mock.calls('answerCrawlStart').map((c) => c.postDataJSON())).toEqual([{ vpn: false }]);
		});

		test('a sign-in asks again, and an opened page does not', async ({ page, go, mock }) => {
			mock.on('getAuthStatus', () => ({
				status: 200,
				body: { ...signedIn, logged_in: mock.calls('login').length > 0 }
			}));
			mock.on('login', (() => ({ status: 200, body: { ok: true } })) as never);
			mock.on('getDiscover', discoverResponse());
			await go('/login?next=%2Fdiscover');
			await page.getByLabel('Password').fill('correct horse battery');
			await page.getByRole('button', { name: 'Sign in' }).click();
			await expect(page.getByRole('heading', { name: 'Do you use a VPN?' })).toBeVisible();
			await page.getByRole('button', { name: 'Not yet' }).click();
			await expect(page).toHaveURL(/\/discover$/);
			await go('/search');
			await engage(page);
			await expect(page.locator('[data-home]')).toBeVisible();
			await expect(page).toHaveURL(/\/search\b/);
			expect(mock.calls('answerCrawlStart')).toHaveLength(0);
		});

		test('Search, Discover and Insights say that crawling waits, with the way to answer', async ({
			page,
			go,
			mock
		}) => {
			await liveEvents(page, waits);
			mock.on('getStats', stats);
			await go('/search');
			await engage(page);
			await expect(page.getByTestId('home-health')).toContainText("Crawling hasn't started");
			const pill = page.getByTestId('status-pill');
			await expect(pill).toHaveAttribute('data-state', 'waiting');
			await expect(pill).toHaveAttribute('href', '/welcome?next=/');
			await expectNoA11yViolations(page);

			mock.on('getDiscover', discoverResponse({ newest: newest({ hits: [], total: 0 }) }));
			await go('/discover');
			await engage(page);
			await expect(page.getByRole('heading', { name: "Crawling hasn't started" })).toBeVisible();
			await expect(page.locator('main').getByRole('link', { name: 'Answer' })).toHaveAttribute(
				'href',
				'/welcome?next=/discover'
			);
			await expectNoA11yViolations(page);

			const overview = overviewFixture();
			mock.on('getInsightsOverview', {
				...overview,
				kpi: { ...overview.kpi, health: { state: 'paused' as const, reason: 'paused' } }
			});
			mock.on('getCrawler', crawlerFixture({ state: 'waiting', waiting: 'answer' }));
			await go('/insights');
			await engage(page);
			const line = page.getByTestId('insights-waiting');
			await expect(line).toContainText('do you use a VPN?');
			await expect(page.getByTestId('insights-kpi-health')).toContainText('Not started');
			await expect(page.getByTestId('insights-kpi-health')).not.toContainText('aused');
			await expectNoA11yViolations(page);
			await line.getByRole('link', { name: 'Answer' }).click();
			await expect(page.getByRole('heading', { name: 'Do you use a VPN?' })).toBeVisible();
		});
	});
}

test('while the answer waits for a restart, each screen says that', async ({ page, go, mock }) => {
	mock.on('getAuthStatus', signedIn);
	mock.on('getStats', stats);
	await liveEvents(page, { ...waits, waiting: 'restart' });
	const words = 'It starts when Lodestar restarts.';
	const how = page.locator('main').getByRole('link', { name: 'How to restart' });
	await go('/search');
	await engage(page);
	await expect(page.getByTestId('home-health')).toContainText(words);
	await expect(how).toHaveAttribute('href', '/welcome?next=/search');
	mock.on('getDiscover', discoverResponse({ newest: newest({ hits: [], total: 0 }) }));
	await go('/discover');
	await engage(page);
	await expect(page.locator('main')).toContainText(words);
	await expect(how).toHaveAttribute('href', '/welcome?next=/discover');
	mock.on('getInsightsOverview', overviewFixture());
	mock.on('getCrawler', crawlerFixture({ state: 'waiting', waiting: 'restart' }));
	await go('/insights');
	await engage(page);
	await expect(page.getByTestId('insights-waiting')).toContainText(words);
	await expect(how).toHaveAttribute('href', '/welcome?next=/insights');
	await expect(page.getByTestId('insights-pause')).toHaveCount(0);
});

const stats = {
	data_bytes: 1,
	dht_enabled: true,
	disk_free_bytes: null,
	fetched_per_hour: 0,
	harvested_per_hour: 0,
	index_lag_s: null,
	paused: true,
	queue_depth: 0,
	sampling_blocked: null,
	searchable_torrents: 0,
	stored_torrents: 0,
	updated_at: 1792681200,
	uptime_s: 86_400
};
