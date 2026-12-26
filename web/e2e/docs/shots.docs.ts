// Documentation screenshots (slice S-doc-shots; .claude/skills/user-docs/SKILL.md §4).
// Run with `npm run docs:shots`: the opt-in `docs` project, over the mock fixture data, Riverstone,
// 1366 wide, the clock frozen. Each shot lands in `docs/user/images/<page>-<step>.png`, optimised by
// `./capture.ts`. Excluded from the default run and from CI.
import { mkdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import type { Page } from '@playwright/test';
import type { components } from '../../src/lib/api/schema';
import {
	discoverResponse,
	newest as newestSection,
	showAdultSettings
} from '../../src/lib/features/discover/testing';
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
import { joinCommands, list as workerList, worker } from '../../src/lib/features/workers/fixtures';
import { detail, siblings } from '../detail.fixtures';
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
			['movie', 412],
			['tv', 228]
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
			['mkv', 498],
			['mp4', 142]
		]),
		lang: term([['en', 590]])
	},
	histograms: {
		size: {
			approx: false,
			missing: 0,
			unit: 'bytes',
			bins: [
				{ lo: 0, hi: GiB, count: 160, backfill: false },
				{ lo: GiB, hi: 4 * GiB, count: 330, backfill: false },
				{ lo: 4 * GiB, hi: 16 * GiB, count: 104, backfill: false },
				{ lo: 16 * GiB, hi: null, count: 46, backfill: false }
			]
		},
		discovered: {
			approx: false,
			missing: 0,
			unit: 'week',
			bins: [
				{ lo: NOW - 28 * DAY, hi: NOW - 21 * DAY, count: 250, backfill: true },
				{ lo: NOW - 21 * DAY, hi: NOW - 14 * DAY, count: 200, backfill: false },
				{ lo: NOW - 14 * DAY, hi: NOW - 7 * DAY, count: 100, backfill: false },
				{ lo: NOW - 7 * DAY, hi: NOW, count: 90, backfill: false }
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

/** Made-up torrents for Search and its drawer: what they hold varies as real ones do. */
const TITLES = [
	['Lantern Keeper S01', 'Lantern.Keeper.S01.1080p.WEB-DL.x265', 'tv', 9, 142, 14.2, 2],
	['The Paper Lantern', 'The.Paper.Lantern.2023.1080p.BluRay.x264', 'movie', 3, 88, 8.7, 3],
	['Lantern Bay S02E04', 'Lantern.Bay.S02E04.1080p.WEB.h264', 'tv', 1, 61, 1.9, 5],
	['Harbour Lantern', 'Harbour.Lantern.2019.1080p.WEB-DL', 'movie', 4, 54, 5.3, 8],
	['Lantern Street S03', 'Lantern.Street.S03.COMPLETE.1080p', 'tv', 11, 47, 18.6, 13],
	['A Lantern in the Fog', 'A.Lantern.in.the.Fog.2021.1080p.x265', 'movie', 2, 33, 3.1, 21],
	['The Lantern Makers', 'The.Lantern.Makers.2024.1080p.WEB', 'movie', 3, 29, 4.4, 24],
	['Lantern Keeper S02E01', 'Lantern.Keeper.S02E01.1080p.WEB-DL', 'tv', 2, 26, 2.2, 27],
	['Midnight Lantern', 'Midnight.Lantern.2018.1080p.BluRay', 'movie', 5, 18, 9.6, 30],
	['Lantern Hill', 'Lantern.Hill.2020.1080p.WEB.x264', 'movie', 3, 12, 6.8, 34],
	['The Glass Lantern', 'The.Glass.Lantern.2017.1080p.WEB-DL', 'movie', 2, 11, 3.7, 41],
	['Lantern Bay S01', 'Lantern.Bay.S01.1080p.BluRay.x265', 'tv', 10, 9, 21.4, 45],
	['Two Lanterns', 'Two.Lanterns.2022.1080p.WEB.h264', 'movie', 3, 8, 5.9, 52],
	['Lantern Street S02E07', 'Lantern.Street.S02E07.1080p.WEB', 'tv', 1, 6, 1.6, 58],
	['The Lantern Road', 'The.Lantern.Road.2016.1080p.BluRay', 'movie', 4, 5, 8.1, 63]
] as const;
const SHARES = [96, 99, 100, 94, 97, 99, 92, 100, 95, 98, 99, 97, 96, 100, 93];

const library = (n: number, from = 0) =>
	hits(n, from).map((h, i) => {
		const [title, name, type, files, seeders, gib, days] = TITLES[(from + i) % TITLES.length]!;
		const [size, video] = [Math.round(gib * GiB), SHARES[(from + i) % SHARES.length]!];
		const at = NOW - days * DAY;
		return {
			...h,
			title,
			name,
			content_type: type,
			files,
			seeders,
			size,
			flags: [],
			discovered_at: at,
			metadata_at: at + 60,
			last_seen_at: NOW - DAY,
			last_scrape_at: NOW - 3600,
			composition: [
				{ group: 'video', files: files > 8 ? files - 1 : 1, pct_bytes: video },
				...(video < 100
					? [{ group: 'audio', files: files > 8 ? 1 : files - 1, pct_bytes: 100 - video }]
					: [])
			].map((c) => ({
				...c,
				bytes: Math.round((size * c.pct_bytes) / 100),
				pct_files: Math.round((100 * c.files) / files)
			}))
		} as typeof h;
	});

function serveSearch(mock: Parameters<typeof server>[0]) {
	server(mock, () => body(library(50), { total: 640, next_cursor: 'next' }));
	mock.on('facetsPost', () => facets());
	const [first] = library(1);
	const folder = 'Lantern.Keeper.S01.1080p.WEB-DL.x265';
	const files = [
		...Array.from({ length: 8 }, (_, i) => ({
			path: `${folder}/Lantern.Keeper.S01E0${i + 1}.mkv`,
			size: Math.round((first!.size * 0.96) / 8),
			attrs: []
		})),
		{ path: `${folder}/Extras/Soundtrack.flac`, size: Math.round(first!.size * 0.04), attrs: [] }
	];
	// What Lodestar read from the name, which gives no year.
	const related = siblings(first!.hash);
	mock.on('getTorrentSiblings', {
		...related,
		identity: { ...related.identity, title_words: ['lantern', 'keeper'], years: [] }
	});
	mock.on('getTorrent', {
		...detail(),
		...Object.fromEntries(
			(
				[
					'hash',
					'name',
					'files',
					'size',
					'seeders',
					'flags',
					'composition',
					'discovered_at',
					'metadata_at'
				] as const
			).map((k) => [k, first![k]])
		),
		last_seen_at: first!.last_seen_at,
		last_scrape_at: first!.last_scrape_at,
		magnet: `magnet:?xt=urn:btih:${first!.hash}`,
		file_list: files,
		file_list_total: files.length
	});
}

/** The top bar with its live status, as it looks a moment after the page is used. `searchable` agrees
 *  with what the page itself says. */
async function live(
	page: Page,
	open: () => Promise<void>,
	searchable = 1_234_567,
	run = () => page.clock.runFor(31_000)
) {
	await liveEvents(page, crawlerEvent({ at: NOW, searchable }));
	await open();
	await engage(page);
	// The clock is frozen: let the top bar's own timers run so its status shows.
	await run();
	await expect(page.getByTestId('status-pill-count')).toBeVisible({ timeout: 15_000 });
}
/** What Search's own line says is searchable (the fixtures' index state). */
const GROWING = 84_210;

/** Search with its status. The line above the rows is in before the clock moves: the rows wait for it
 *  only a second, and then go on without it. */
const openSearch = (page: Page, go: (path: string) => Promise<void>) =>
	live(
		page,
		async () => {
			await go('/search?q=lantern+res%3A1080p');
			await expect(page.getByText(/Index still growing/)).toBeVisible({ timeout: 15_000 });
		},
		GROWING
	);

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
			await openSearch(page, go);
			await expect(page.getByTestId('facet-rail')).toBeVisible();
			await expect(page.getByTestId('facet-size-histogram')).toBeVisible();
			await ready(page);
			await capture(page, `search-${mode}`, undefined, { fullPage: false });
		});

		test(`detail-${mode}`, async ({ page, go, mock }) => {
			await page.setViewportSize({ width: 1366, height: 1200 });
			serveSearch(mock);
			await openSearch(page, go);
			await page.getByTestId('result-' + 'a'.repeat(39) + '1').click();
			await expect(page.getByTestId('drawer')).toBeVisible();
			await ready(page);
			await capture(page, `detail-${mode}`, undefined, { fullPage: false });
		});

		test(`discover-${mode}`, async ({ page, go, mock }) => {
			const newest = library(12);
			mock.on(
				'getDiscover',
				discoverResponse({ newest: newestSection({ hits: newest, total: newest.length }) })
			);
			mock.on('getSettings', showAdultSettings(false));
			await live(page, () => go('/discover'), GROWING);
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
						prefix: 'lsk_k7Qd2mXb',
						created_at: NOW - 3 * DAY,
						last_used_at: NOW - 600,
						expires_at: null,
						revoked_at: null,
						saved_search_id: null
					}
				]
			});
			on('listJobs', { jobs: [] });
			// Tall enough for the whole list of screens beside it.
			await page.setViewportSize({ width: 1366, height: 1640 });
			await live(page, () => go('/settings/outputs'));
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

	// Section 2.7, "Do you use a VPN?" (X-setup-vpn-first): the question, then where Yes leads outside
	// a container. The addresses are examples.
	const question = {
		container: false,
		interfaces: [
			{ name: 'wg0', address: '10.8.0.2', vpn: true },
			{ name: 'eth0', address: '192.168.1.5', vpn: false }
		],
		restart_required: false,
		waiting: true
	};
	for (const [name, yes] of [
		['setup-vpn', false],
		['setup-vpn-interface', true]
	] as const)
		test(name, async ({ page, go, mock }) => {
			mock.on('getAuthStatus', { logged_in: true, notice_required: false, setup_required: false });
			mock.on('getCrawlStart', question);
			await page.setViewportSize({ width: 800, height: yes ? 600 : 300 });
			await go('/welcome');
			await expect(page.getByRole('heading', { name: 'Do you use a VPN?' })).toBeVisible();
			let on = page.getByTestId('vpn-no').locator('xpath=..');
			if (yes) {
				await page.getByTestId('vpn-yes').click();
				await page.getByLabel('wg0 (10.8.0.2)').check();
				on = page.getByRole('radiogroup');
			}
			await ready(page);
			await capture(page, name, on);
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
		await live(page, () => go('/settings/crawler'));
		await expect(page.getByRole('heading', { name: 'VPN', exact: true })).toBeVisible();
		const input = page.getByRole('textbox', { name: 'VPN interface', exact: true });
		await input.fill('wg0');
		await expect(page.getByText(/they take your computer's usual route/)).toBeVisible();
		// A window tall enough for the whole section, so the Crawler heading shows and the save
		// bar sits below the field rather than over it.
		await page.setViewportSize({ width: 1366, height: 1640 });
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
		// The list of screens beside it ends between two entries.
		await page.setViewportSize({ width: 1366, height: 836 });
		new SettingsBackend().attach(mock as unknown as MockLike);
		const on = mock.on.bind(mock) as (id: string, f: unknown) => unknown;
		// The counts grow with the page's clock: from two reads the page works out numbers per minute.
		const done = (perMinute: number, at: number) => {
			const minutes = (at - NOW * 1000) / 60_000;
			return {
				claimed: 1.6 * perMinute * minutes,
				fetched: 1.2 * perMinute * minutes,
				processed: perMinute * minutes
			};
		};
		on('listWorkers', async () => {
			const at = await page.evaluate(() => Date.now());
			return {
				status: 200,
				body: workerList([
					worker(1, {
						...done(25, at),
						rss_mb: 140,
						name: 'garage',
						last_seen_at: NOW - 3,
						external_ips: ['198.51.100.24'],
						clock_skewed: true,
						clock_offset_ms: 95_000
					}),
					worker(2, {
						...done(45, at),
						name: 'office',
						last_seen_at: NOW - 2,
						external_ips: ['203.0.113.7']
					}),
					worker(3, {
						name: 'cabin',
						status: 'offline',
						last_seen_at: NOW - 2 * 3600,
						external_ips: ['192.0.2.55'],
						spool_bytes: 41_000_000
					})
				])
			};
		});
		// The status adds the workers up, as the server does.
		on('insightsFleetSummary', {
			fleet: {
				workers: 3,
				online: 2,
				draining: 0,
				paused: 0,
				offline: 1,
				quarantined: 0,
				stored_per_hour: 4200
			}
		});
		on('createWorkerToken', () => ({
			status: 201,
			body: {
				address: 'https://192.168.1.10:8091',
				name: 'cabin-2',
				expires_at: NOW + 900,
				token: 'lsj1-EXAMPLE-not-a-real-token',
				commands: joinCommands(
					'https://192.168.1.10:8091',
					'lsj1-EXAMPLE-not-a-real-token',
					'cabin-2'
				)
			}
		}));
	});

	/** The page asks every 5 s: each answer is in before the clock moves on, so the numbers per minute
	 *  come out the same every time. */
	const open = (page: Page, go: (path: string) => Promise<void>) =>
		live(
			page,
			async () => {
				await go('/settings/workers');
				await expect(page.getByRole('button', { name: 'cabin', exact: true })).toBeVisible();
			},
			undefined,
			async () => {
				for (let i = 0; i < 7; i++) {
					const answer = page.waitForResponse(/\/api\/v1\/workers$/);
					await page.clock.runFor(5_000);
					await (await answer).finished();
				}
			}
		);

	test('workers-list', async ({ page, go }) => {
		await open(page, go);
		await ready(page);
		await capture(page, 'workers/workers-list', page.getByTestId('workers-table'), {
			fullPage: false
		});
	});

	test('workers-drawer', async ({ page, go }) => {
		// Tall enough for the whole drawer.
		await page.setViewportSize({ width: 1366, height: 1400 });
		await open(page, go);
		await page.getByRole('button', { name: 'garage', exact: true }).click();
		const drawer = page.getByRole('dialog', { name: 'garage' });
		await expect(drawer.getByTestId('worker-drawer')).toBeVisible();
		await ready(page);
		await capture(page, 'workers/workers-drawer', drawer.getByTestId('worker-drawer'), {
			fullPage: false
		});
	});

	test('workers-add', async ({ page, go }) => {
		// Tall enough for the whole dialog.
		await page.setViewportSize({ width: 1366, height: 926 });
		await open(page, go);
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
		await page.setViewportSize({ width: 1366, height: 1640 });
		await live(page, () => go('/settings/notifications'));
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
		await live(page, () => go('/settings/insights'));
		await page.getByRole('button', { name: 'Preview digest' }).click();
		await expect(page.getByTestId('digest-preview-text')).toBeVisible();
		await page.setViewportSize({ width: 1366, height: 1800 });
		const region = page.getByRole('region', { name: 'Digest', exact: true });
		await ready(page);
		await capture(page, 'settings-insights-digest', region, { fullPage: false });
	});
});

// Section 8.7: the row of a companion the reader runs and added by its address.
test.describe('companions', () => {
	test.use({ themeId: 'riverstone-light', colorMode: 'light' });

	test('companions-added', async ({ page, go, mock }) => {
		mkdirSync(join(OUT, 'companions'), { recursive: true });
		await freeze(page);
		new SettingsBackend().attach(mock as unknown as MockLike);
		const own = {
			added: { address: 'http://192.168.1.20:8080', confirmed: false, seen: 'answers' },
			available: null,
			credentials: [],
			egress: null,
			failure: null,
			health: null,
			id: 'qbittorrent',
			installed: null,
			interface: null,
			licence: 'GPL-2.0-or-later',
			login: null,
			sign_in_as: null,
			name: 'qBittorrent',
			opt_in: false,
			refusal: 'native_in_container',
			runs: 'yours',
			sandbox: null,
			sandbox_confirmed: null,
			held: null,
			templates: ['compose', 'unraid']
		};
		const on = mock.on.bind(mock) as (id: string, f: unknown) => unknown;
		on('listCompanions', { companions: [own] });
		on('getCompanion', own);
		await page.setViewportSize({ width: 1366, height: 836 });
		await live(page, () => go('/settings/companions'));
		const row = page.locator('[data-companion="qbittorrent"]');
		await expect(row.getByText(/answers as qBittorrent would/)).toBeVisible();
		await ready(page);
		await capture(page, 'companions/companions-added', row, { fullPage: false });
	});
});
