// Documentation screenshots (slice S-doc-shots; .claude/skills/user-docs/SKILL.md §4).
// Run with `npm run docs:shots`: the opt-in `docs` project, over the mock fixture data, Riverstone,
// 1366 wide, the clock frozen. Each shot lands in `docs/user/images/<page>-<step>.png`, optimised by
// `./capture.ts`. Excluded from the default run and from CI.
import { mkdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import type { Page } from '@playwright/test';
import type { components } from '../../src/lib/api/schema';
import { discoverResponse, showAdultSettings } from '../../src/lib/features/discover/testing';
import {
	NOW as OVERVIEW_NOW,
	crawlerFixture,
	overviewFixture
} from '../../src/lib/features/insights/overview/fixtures';
import { dht, nyaa, prowlarr } from '../../src/lib/features/sources/fixtures';
import {
	SettingsBackend,
	type MockLike
} from '../../src/lib/features/settings/form/testing/e2e-backend';
import { list as workerList, worker } from '../../src/lib/features/workers/fixtures';
import { body, expect, hits, server } from '../search-results.fixtures';
import { crawlerEvent, engage, liveEvents } from '../support/events-server';
import { NOTICE_VERSION } from '../support/notice';
import { test } from '../support/test';
import { OUT, capture, freeze } from './capture';

type Facets = components['schemas']['FacetsResponse'];
type Term = components['schemas']['TermFacet'];
const GiB = 2 ** 30;
const DAY = 86_400;
// Matches the frozen clock in `freeze` (2026-01-15 12:00 UTC).
const NOW = 1_768_478_400;

const term = (values: [string, number][], selected?: string): Term => ({
	approx: false,
	distinct: values.length,
	other: 0,
	partial: false,
	stopped: false,
	values: values.map(([value, count]) => ({
		value,
		count,
		selected: value === selected,
		excluded: false
	}))
});

const facets = (): Facets => ({
	backfill_before: NOW - 20 * DAY,
	buckets: { seeders: null, trackers: null },
	canonical: '',
	facets: {
		type: term([
			['movie', 812],
			['tv', 301]
		]),
		res: term(
			[
				['1080p', 640],
				['2160p', 210],
				['480p', 33]
			],
			'1080p'
		),
		ext: term([
			['mkv', 700],
			['mp4', 220]
		]),
		lang: term([['en', 900]])
	},
	histograms: {
		size: {
			approx: false,
			missing: 0,
			unit: 'bytes',
			bins: [
				{ lo: 0, hi: GiB, count: 300, backfill: false },
				{ lo: GiB, hi: 4 * GiB, count: 700, backfill: false },
				{ lo: 4 * GiB, hi: 16 * GiB, count: 120, backfill: false },
				{ lo: 16 * GiB, hi: null, count: 84, backfill: false }
			]
		},
		discovered: {
			approx: false,
			missing: 0,
			unit: 'week',
			bins: [
				{ lo: NOW - 28 * DAY, hi: NOW - 21 * DAY, count: 500, backfill: true },
				{ lo: NOW - 21 * DAY, hi: NOW - 14 * DAY, count: 400, backfill: false },
				{ lo: NOW - 14 * DAY, hi: NOW - 7 * DAY, count: 200, backfill: false },
				{ lo: NOW - 7 * DAY, hi: NOW, count: 184, backfill: false }
			]
		}
	},
	sample_rate: null,
	sampled: false,
	source_names: {},
	stopped: false,
	took_ms: 1,
	total: 640,
	total_approx: false,
	unavailable: ['seeders', 'trackers']
});

function serveSearch(mock: Parameters<typeof server>[0]) {
	server(mock, () => body(hits(8), { total: 640 }));
	mock.on('facetsPost', () => facets());
}

const ready = async (page: Page) => {
	await page.evaluate(() => document.fonts.ready);
};

test.use({ viewport: { width: 1366, height: 900 } });

// The guide's light/dark `<picture>` pairs need both modes; the single-theme shots are light only.
for (const mode of ['light', 'dark'] as const) {
	test.describe(mode, () => {
		test.use({ themeId: `riverstone-${mode}`, colorMode: mode });
		test.beforeEach(({ page }) => freeze(page));

		test(`search-${mode}`, async ({ page, go, mock }) => {
			// The filter rail is as tall as the window: tall enough here to show it whole.
			await page.setViewportSize({ width: 1366, height: 1200 });
			serveSearch(mock);
			await go('/search?q=lantern+res%3A1080p');
			await expect(page.getByTestId('facet-rail')).toBeVisible();
			await expect(page.getByTestId('facet-size-histogram')).toBeVisible();
			await ready(page);
			await capture(page, `search-${mode}`);
		});

		test(`detail-${mode}`, async ({ page, go, mock }) => {
			await page.setViewportSize({ width: 1366, height: 1200 });
			serveSearch(mock);
			await go('/search?q=lantern+res%3A1080p');
			await page.getByTestId('result-' + 'a'.repeat(39) + '1').click();
			await expect(page.getByTestId('drawer')).toBeVisible();
			await ready(page);
			await capture(page, `detail-${mode}`);
		});

		test(`discover-${mode}`, async ({ page, go, mock }) => {
			mock.on('getDiscover', discoverResponse());
			mock.on('getSettings', showAdultSettings(false));
			await go('/discover');
			await expect(page.getByRole('heading', { name: 'Discover' })).toBeVisible();
			await ready(page);
			await capture(page, `discover-${mode}`);
		});

		test(`insights-${mode}`, async ({ page, go, mock }) => {
			// A normal day, at the fixture's own time, so nothing reads as months ahead or stalled.
			mock.on('getInsightsOverview', overviewFixture({ exceptions: [] }));
			mock.on('getCrawler', crawlerFixture());
			await page.clock.pauseAt(new Date((OVERVIEW_NOW + 60) * 1000));
			await liveEvents(page, crawlerEvent({ at: OVERVIEW_NOW + 60 }));
			await go('/insights');
			await engage(page);
			// The clock is paused: let the top bar's own timers run so it mounts.
			await page.clock.runFor(31_000);
			await expect(page.getByTestId('status-pill-text')).toBeVisible({ timeout: 15_000 });
			await expect(page.getByRole('heading', { name: 'Insights', exact: true })).toBeVisible();
			await ready(page);
			await capture(page, `insights-${mode}`, undefined, { fullPage: false });
		});

		test(`sources-${mode}`, async ({ page, go, mock }) => {
			new SettingsBackend().attach(mock as unknown as MockLike);
			(mock.on.bind(mock) as (id: string, f: unknown) => unknown)('listSources', () => ({
				status: 200,
				body: { sources: [dht, nyaa, prowlarr] }
			}));
			await go('/settings/sources');
			await expect(page.getByRole('heading', { level: 1, name: 'Sources' })).toBeVisible();
			await expect(page.getByTestId('source-1-status')).toContainText('Needs setup');
			await ready(page);
			await capture(page, `sources-${mode}`, page.getByTestId('source-1'));
		});

		// Settings → Outputs (OUT-2; docs/user chapter 7.2): the Torznab address and a key named
		// for its app, outlined. No secret is on screen: Lodestar shows one only in the reveal dialog.
		test(`outputs-${mode}`, async ({ page, go, mock }) => {
			const content = {
				section: 'content',
				revision: 1,
				restart_required: [],
				fields: {
					export_adult: { value: false, env: null, read_only: false, source: 'default' }
				}
			};
			new SettingsBackend(undefined, [
				content as unknown as components['schemas']['SectionValues']
			]).attach(mock as unknown as MockLike);
			const on = mock.on.bind(mock) as (id: string, f: unknown) => unknown;
			on('listKeys', {
				keys: [
					{
						id: 1,
						name: 'Prowlarr',
						kind: 'api_key',
						scopes: ['torznab'],
						status: 'active',
						prefix: 'ls_k7Qd',
						created_at: NOW - 3 * DAY,
						last_used_at: NOW - 600,
						expires_at: null,
						revoked_at: null,
						saved_search_id: null
					}
				]
			});
			on('listJobs', { jobs: [] });
			await go('/settings/outputs');
			await expect(page.getByTestId('outputs-key')).toContainText('Prowlarr');
			await expect(page.getByTestId('outputs-adult')).toBeVisible();
			await ready(page);
			await capture(page, `outputs-${mode}`, page.getByTestId('outputs-torznab'));
			// The same page for chapter 7.7, outlined on the bitmagnet export only: clear the first outline.
			await page.evaluate(() =>
				document
					.querySelectorAll('[data-docs-outline]')
					.forEach((el) => el.removeAttribute('data-docs-outline'))
			);
			await capture(page, `outputs-export-${mode}`, page.getByTestId('outputs-bitmagnet'));
		});
	});
}

test.describe('setup', () => {
	test.beforeEach(({ page }) => freeze(page));

	// Setup opens on the Legal Notice (LEGAL-1); the token step follows it.
	test('setup-notice', async ({ page, go, mock }) => {
		mock.on('getAuthStatus', { logged_in: false, notice_required: false, setup_required: true });
		// The real notice and its summary, as the binary builds them in.
		const read = (path: string) =>
			readFileSync(new URL(`../../../${path}`, import.meta.url), 'utf8');
		mock.on('getLegalNotice', {
			version: NOTICE_VERSION,
			summary: read('crates/api/src/legal/summary.md'),
			text: read('docs/legal/legal-notice.md')
		});
		await go('/setup');
		await expect(page.getByRole('region', { name: 'Summary of the Legal Notice' })).toBeVisible();
		await ready(page);
		// Outline the whole box with its words, not only the small input.
		const box = page.getByLabel('I have read the Legal Notice').locator('xpath=..');
		await capture(page, 'setup-notice', box);
	});

	test('setup-screen', async ({ page, go, mock }) => {
		mock.on('getAuthStatus', { logged_in: false, notice_required: false, setup_required: true });
		await go('/setup');
		await expect(page.getByRole('heading', { name: 'Set up Lodestar' })).toBeVisible();
		await page.getByLabel('I have read the Legal Notice').check();
		await page.getByRole('button', { name: 'Continue' }).click();
		await expect(page.getByLabel(/setup token/i).first()).toBeFocused();
		await ready(page);
		await capture(page, 'setup-screen', page.getByLabel(/setup token/i).first());
	});
});

// Section 3.3, route B (D-vpn-guide): the VPN interface field with a name typed in, so its note
// about sources and companions shows; and VPN down in the status pill and on Insights.
test.describe('vpn', () => {
	test.beforeEach(({ page }) => freeze(page));

	test('settings-vpn-interface', async ({ page, go, mock }) => {
		// The settings index as the server builds it (its golden), with the crawler's values.
		const raw = readFileSync(
			new URL('../../../crates/lodestar/src/settings/golden/settings_index.txt', import.meta.url),
			'utf8'
		);
		const value = (v: unknown) => ({
			value: v,
			source: 'default' as const,
			read_only: false,
			restart_required: false,
			env: null
		});
		mock.on('listSettings', JSON.parse(raw.slice(raw.indexOf('\n') + 1)));
		mock.on('getSettings', (request) => {
			const section = new URL(request.url()).pathname.split('/').at(-1)!;
			const fields =
				section === 'crawler'
					? {
							intensity: value('balanced'),
							encryption: value('prefer'),
							max_sockets: value(100),
							timeout_secs: value(12),
							max_metadata_mib: value(4),
							paused: value(false),
							interface: value('')
						}
					: {};
			return { status: 200, body: { section, revision: 3, fields, restart_required: [] } };
		});
		mock.on('previewSettings', { sections: {} });
		await go('/settings/crawler');
		await expect(page.getByRole('heading', { name: 'VPN', exact: true })).toBeVisible();
		const input = page.getByRole('textbox', { name: 'VPN interface', exact: true });
		await input.fill('wg0');
		await expect(page.getByText(/they take your computer's usual route/)).toBeVisible();
		// A window tall enough for the whole section, so the Crawler heading shows and the save
		// bar sits below the field rather than over it.
		await page.setViewportSize({ width: 1366, height: 1250 });
		const region = page.getByRole('region', { name: 'VPN', exact: true });
		await ready(page);
		await capture(page, 'settings-vpn-interface', region, { fullPage: false });
	});

	test('insights-vpn-down', async ({ page, go, mock }) => {
		const overview = overviewFixture();
		mock.on('getInsightsOverview', {
			...overview,
			kpi: { ...overview.kpi, health: { state: 'paused' as const, reason: 'paused' } }
		});
		mock.on(
			'getCrawler',
			crawlerFixture({
				state: 'vpn_down',
				interface: { interface: 'wg0', state: 'down', reason: 'down' }
			})
		);
		// The overview fixture's own time, so its times read as a minute ago, not months ahead.
		await page.clock.pauseAt(new Date((OVERVIEW_NOW + 60) * 1000));
		await liveEvents(page, crawlerEvent({ paused: true, vpn_down: 'down' }));
		await go('/insights');
		await engage(page);
		// The clock is paused for stable captions: let the top bar's own timers run so it mounts.
		await page.clock.runFor(31_000);
		const line = page.getByTestId('insights-vpn-down');
		await expect(line).toContainText('VPN down: wg0 is down.');
		await expect(page.getByTestId('status-pill-text')).toHaveText('VPN down', { timeout: 15_000 });
		// Only the top bar and the context bar: the status pill and the VPN down line.
		await page.setViewportSize({ width: 1366, height: 300 });
		await ready(page);
		await capture(page, 'insights-vpn-down', line, { fullPage: false });
	});
});

// Chapter 9 (WK-19): Settings → Workers, a worker's details, and Add worker with its one-time token.
// The token on screen is an obvious example, never a real one. Images go in `images/workers/`.
test.describe('workers', () => {
	test.use({ themeId: 'riverstone-light', colorMode: 'light' });
	test.beforeEach(async ({ page, mock }) => {
		mkdirSync(join(OUT, 'workers'), { recursive: true });
		await freeze(page);
		new SettingsBackend().attach(mock as unknown as MockLike);
		const on = mock.on.bind(mock) as (id: string, f: unknown) => unknown;
		on('listWorkers', () => ({
			status: 200,
			body: workerList([
				worker(1, {
					name: 'garage',
					last_seen_at: NOW - 3,
					external_ips: ['198.51.100.24'],
					clock_skewed: true,
					clock_offset_ms: 95_000
				}),
				worker(2, { name: 'office', last_seen_at: NOW - 2, external_ips: ['203.0.113.7'] }),
				worker(3, {
					name: 'cabin',
					status: 'offline',
					last_seen_at: NOW - 2 * 3600,
					external_ips: ['192.0.2.55'],
					spool_bytes: 41_000_000
				})
			])
		}));
		// The commands copy the strings in crates/api/src/workers.rs (`join_commands`); keep them in step.
		on('createWorkerToken', () => ({
			status: 201,
			body: {
				address: 'https://192.168.1.10:8091',
				name: 'cabin-2',
				expires_at: NOW + 900,
				token: 'lsj1-EXAMPLE-not-a-real-token',
				commands: {
					cli: "printf '%s\\n' 'lsj1-EXAMPLE-not-a-real-token' | lodestar worker --join 'https://192.168.1.10:8091' --token-file -",
					cli_read:
						"( read -rs -p 'Join token: ' LODESTAR_JOIN_TOKEN && echo && printf '%s\\n' \"$LODESTAR_JOIN_TOKEN\" | lodestar worker --join 'https://192.168.1.10:8091' --token-file - )",
					compose: 'services:\n  lodestar-cabin-2:\n    command: worker',
					docker_run:
						"docker run -d --name lodestar-cabin-2 --restart unless-stopped -p 6882:6881/udp -e LODESTAR_JOIN='https://192.168.1.10:8091' -e LODESTAR_TOKEN='lsj1-EXAMPLE-not-a-real-token' -v lodestar-cabin-2:/data ghcr.io/dvortsis/lodestar-v2:latest worker",
					unraid:
						'In the Lodestar Worker template, set Join address to https://192.168.1.10:8091 and Join token to the token above. After it joins, clear the Join token field.',
					windows:
						'In the Lodestar installer, choose "Join an existing Lodestar", then enter https://192.168.1.10:8091 and paste the token above.'
				}
			}
		}));
	});

	test('workers-list', async ({ page, go }) => {
		await go('/settings/workers');
		await expect(page.getByRole('button', { name: 'cabin', exact: true })).toBeVisible();
		await ready(page);
		await capture(page, 'workers/workers-list', page.getByTestId('workers-table'), {
			fullPage: false
		});
	});

	test('workers-drawer', async ({ page, go }) => {
		await go('/settings/workers');
		await page.getByRole('button', { name: 'garage', exact: true }).click();
		const drawer = page.getByRole('dialog', { name: 'garage' });
		await expect(drawer.getByTestId('worker-drawer')).toBeVisible();
		await ready(page);
		await capture(page, 'workers/workers-drawer', drawer.getByTestId('worker-drawer'), {
			fullPage: false
		});
	});

	test('workers-add', async ({ page, go }) => {
		await go('/settings/workers');
		await page.getByTestId('workers-add').click();
		const dialog = page.getByRole('dialog', { name: 'Add a worker' });
		await dialog.getByLabel('Worker name').fill('cabin-2');
		await dialog.getByLabel('Your admin password').fill('docs-example-password');
		await dialog.getByTestId('add-create').click();
		await expect(dialog.getByTestId('add-token')).toBeVisible();
		await dialog.getByText('Docker', { exact: true }).click();
		await expect(dialog.getByTestId('add-command')).toHaveValue(/docker run/);
		await ready(page);
		await capture(page, 'workers/workers-add', dialog.getByTestId('add-token'), {
			fullPage: false
		});
	});
});

// Section 5.4 (X-notify-docs): Settings → Notifications with ntfy set up and every route on it,
// and the digest group in Settings → Insights & digest with its preview open. The values are the
// server's own (its goldens), with ntfy saved and the digest on; the preview text has the
// digest's shape and names no torrent, as the real one never does.
test.describe('notifications', () => {
	test.use({ themeId: 'riverstone-light', colorMode: 'light' });
	test.beforeEach(({ page }) => freeze(page));

	const golden = (name: string) => {
		const raw = readFileSync(
			new URL(`../../../crates/lodestar/src/settings/golden/${name}.txt`, import.meta.url),
			'utf8'
		);
		return JSON.parse(raw.slice(raw.indexOf('\n') + 1));
	};
	const saved = (value: unknown) => ({
		value,
		source: 'db' as const,
		read_only: false,
		restart_required: false,
		env: null
	});
	const backend = () => {
		const notifications = golden('settings_notifications');
		Object.assign(notifications.fields, {
			ntfy_url: saved(null),
			route_alerts: saved(['ntfy']),
			route_updates: saved(['ntfy']),
			route_health: saved(['ntfy'])
		});
		const insights = golden('settings_insights');
		Object.assign(insights.fields, {
			digest: saved('weekly'),
			digest_channels: saved(['ntfy'])
		});
		return new SettingsBackend(golden('settings_index'), [notifications, insights]);
	};

	test('settings-notifications', async ({ page, go, mock }) => {
		backend().attach(mock as unknown as MockLike);
		await liveEvents(page, crawlerEvent());
		await go('/settings/notifications');
		await engage(page);
		// The clock is frozen: let the top bar's own timers run so its status shows.
		await page.clock.runFor(31_000);
		await expect(page.getByRole('heading', { name: 'Where events go', exact: true })).toBeVisible();
		await ready(page);
		const routes = page.getByRole('region', { name: 'Where events go', exact: true });
		await capture(page, 'settings-notifications', routes, { fullPage: true });
	});

	test('settings-insights-digest', async ({ page, go, mock }) => {
		backend().attach(mock as unknown as MockLike);
		mock.on('getDigestPreview', {
			generated_at: NOW,
			html: '<!DOCTYPE html><html><body><h1>Lodestar weekly digest</h1></body></html>',
			period: 'weekly',
			range: { bucket: 'hour', from: NOW - 7 * DAY, to: NOW, tz: 'UTC' },
			subject: 'Lodestar weekly digest: Jan 8, 2026 – Jan 15, 2026',
			text: [
				'Lodestar weekly digest: Jan 8, 2026 – Jan 15, 2026',
				'',
				'Period: Jan 8, 2026, 12:00 – Jan 15, 2026, 12:00 UTC; generated Jan 15, 2026, 12:00 UTC',
				'',
				'Key numbers (changes vs previous 7 days)',
				'- Searchable torrents: 1,200,000; change ▲ +84,210',
				'- New searchable: 84,210; change ▲ +3,120',
				'- Yield: 38.9%',
				'- Time to searchable: ≈ 11 min (p50), ≈ 15 min (p95)',
				'- Health: Running',
				'',
				'Funnel (168 cohorts, 160 final)',
				'- Harvested: ≈ 412,000',
				'- Peer found: 260,410 (63.2% of harvested)',
				'- Metadata fetched: 151,040 (58.0% of peer found)',
				'- Stored: 98,180 (65.0% of metadata fetched)',
				'- Searchable: 84,210 (85.8% of stored)',
				'Biggest losses: Timed out 45%, No peers 27%, Blocked 9%',
				'',
				'Top movers (vs previous 7 days)',
				'- video, by group: ▲ +1,410',
				'- movie, by content type: ▲ +920',
				'- audio, by group: ▼ −210',
				'',
				'Needs attention',
				'Nothing needs attention.',
				'',
				'Open Insights: /insights?range=7d&compare=1'
			].join('\n')
		});
		await liveEvents(page, crawlerEvent());
		await go('/settings/insights');
		await engage(page);
		await page.clock.runFor(31_000);
		await page.getByRole('button', { name: 'Preview digest' }).click();
		await expect(page.getByTestId('digest-preview-text')).toBeVisible();
		await page.setViewportSize({ width: 1366, height: 1800 });
		const region = page.getByRole('region', { name: 'Digest', exact: true });
		await ready(page);
		await capture(page, 'settings-insights-digest', region, { fullPage: false });
	});
});
