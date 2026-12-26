// A part of a page that can't load (a dropped connection, a server that was updated meanwhile): one
// row per place. No uncaught error, the place says so (or, where nothing is missing without it, the
// page is as good without), and the rest of the page works.
// Name ends in `routes.test.ts` so the `core` project runs it.
import type { Page } from '@playwright/test';
import { discoverFixture } from '../src/lib/features/insights/stages/fixtures';
import { expectNoA11yViolations } from './a11y';
import { HASH, detail, hit, mockTorrent } from './detail.fixtures';
import type { OpenApiMock } from './mock/openapi-mock';
import {
	body,
	expect,
	grid,
	hashOf,
	hits,
	recordClipboard,
	row,
	server
} from './search-results.fixtures';
import { chunk, chunkFile } from './support/chunk';
import { liveEvents } from './support/events-server';
import { test } from './support/test';

const TEXT = "This part of the page couldn't load. Reload the page and try again.";
const line = (page: Page) => page.getByTestId('part-missing');
const toast = (page: Page, text = TEXT) => page.getByTestId('toast').filter({ hasText: text });

/** Fails `modules`' chunks, runs `check`, and expects no uncaught error by the end of it. */
async function without(page: Page, modules: string[], check: () => Promise<void>) {
	const errors: string[] = [];
	page.on('pageerror', (error) => errors.push(error.message));
	const gates = await Promise.all(modules.map((m) => chunk(page, `src/lib/${m}`)));
	for (const gate of gates) gate.mode = 'fail';
	await check();
	for (const [i, gate] of gates.entries())
		await expect.poll(() => gate.asked, modules[i]).toBeGreaterThan(0);
	// What failed has reached the page: a request made after it has been answered.
	await page.evaluate(() => fetch('/robots.txt').then(() => new Promise((r) => setTimeout(r))));
	expect(errors).toEqual([]);
}

const source = {
	id: 2,
	plugin: 'nyaa',
	name: 'Nyaa',
	first: true,
	first_seen_at: 1,
	private: false,
	claim: {
		matches: false,
		name: { claimed: 'Show S01', verified: 'Show.S01.1080p' },
		size: null,
		file_count: null
	}
};
/** A torrent with something in every section. */
const full = () =>
	detail({
		provenance: { network: 'bt', sources: [source], verified: true, withheld: false },
		adult_enrichment: {
			link: null,
			performers: [],
			performers_truncated: false,
			released: null,
			scene_title: 'A Scene',
			source: { id: 7, name: 'ThePornDB', plugin: 'tpdb' },
			studio: 'Example Studio'
		},
		identified_as: {
			alternatives: [
				{
					alt_titles: [],
					canonical_title: 'Show',
					chosen: false,
					confidence: 80,
					genres: [],
					ids: [],
					source: { id: 7, name: 'Wikidata', plugin: 'wikidata' },
					year: null
				}
			],
			resolved_via: null
		}
	});

const SECTIONS = [
	['Contents', 'features/detail/Contents.svelte', 'Contents'],
	['Parsed', 'features/detail/parsed/Parsed.svelte', 'Parsed'],
	['Swarm', 'features/detail/swarm/Swarm.svelte', 'Swarm'],
	['Related', 'features/detail/related/Related.svelte', 'Related'],
	['Technical details', 'features/detail/TechnicalDetails.svelte', null],
	['Adult details', 'features/detail/adult/AdultEnrichment.svelte', null],
	['Identified as', 'features/detail/identified/Identified.svelte', null],
	['Differences', 'features/detail/provenance/Differences.svelte', null]
] as const;

test.describe('a torrent', () => {
	for (const [name, module, heading] of SECTIONS)
		test(`${name}: the line stands in its place`, async ({ page, go, mock }) => {
			mockTorrent(mock, full());
			await without(page, [module], async () => {
				await go(`/t/${HASH}`);
				await expect(line(page)).toHaveText(TEXT);
				await expect(line(page)).toHaveAttribute('role', 'alert');
				if (heading) {
					const section = page.locator('.ls-detail-section', { has: line(page) });
					await expect(section.getByRole('heading', { name: heading })).toBeVisible();
				}
				await expect(page.getByTestId('detail-size')).toHaveText('2.70 GiB');
				await expect(page.locator('.ls-detail [aria-busy="true"]')).toHaveCount(0);
			});
		});

	test('every section at once: a line in each place, said once', async ({ page, go, mock }) => {
		mockTorrent(mock, full());
		await without(
			page,
			SECTIONS.map(([, module]) => module),
			async () => {
				await go(`/t/${HASH}`);
				await expect(line(page)).toHaveCount(SECTIONS.length);
				await expect(line(page).and(page.locator('[role="alert"]'))).toHaveCount(1);
				await expectNoA11yViolations(page);
			}
		);
	});

	test('nothing to show in the sections that depend on the torrent: no line', async ({
		page,
		go,
		mock
	}) => {
		mockTorrent(mock);
		await go(`/t/${HASH}`);
		await expect(page.locator('.ls-detail [aria-busy="true"]')).toHaveCount(0);
		await expect(line(page)).toHaveCount(0);
	});

	test('the error message: the line, not an empty page', async ({ page, go, mock }) => {
		mockTorrent(mock);
		mock.error('getTorrent', 500, 'internal');
		await without(page, ['features/detail/ErrorState.svelte'], async () => {
			await go(`/t/${HASH}`);
			await expect(line(page)).toHaveText(TEXT);
		});
	});

	test('Copy magnet: the press says it got no magnet', async ({ page, go, mock }) => {
		mockTorrent(mock);
		await liveEvents(page);
		await without(page, ['features/detail/magnet.ts'], async () => {
			await go(`/t/${HASH}`);
			await page.getByTestId('detail-copy-magnet').click();
			await expect(toast(page, "Couldn't get the magnet link.")).toBeVisible();
		});
	});

	test('the field to copy a magnet by hand: the press says so', async ({ page, go, mock }) => {
		mockTorrent(mock);
		await liveEvents(page);
		await page.addInitScript(() => {
			Object.defineProperty(navigator, 'clipboard', { value: undefined });
			document.execCommand = () => false;
		});
		await without(page, ['features/detail/manual-mount.ts'], async () => {
			await go(`/t/${HASH}`);
			await page.getByTestId('detail-copy-magnet').click();
			await expect(toast(page)).toBeVisible();
		});
	});
});

test.describe('search', () => {
	test.beforeEach(async ({ page, mock }) => {
		await liveEvents(page);
		await recordClipboard(page);
		await page.setViewportSize({ width: 1366, height: 800 });
		server(mock, () => body(hits(8), { total: 8 }));
		mockTorrent(mock, detail({ hash: hashOf(1) }), hit({ hash: hashOf(1) }));
		server(mock, () => body(hits(8), { total: 8 }));
	});

	/** A new query still works, with its rows if the view shows any. */
	async function goesOn(page: Page, rows = true) {
		const field = page.getByRole('combobox', { name: 'Search torrents' });
		await field.click();
		await page.keyboard.press('End');
		await page.keyboard.type(' keeper');
		await page.keyboard.press('Enter');
		await expect(page).toHaveURL(/[?&]q=[^&]*keeper/);
		if (rows) await expect(row(page, 1)).toBeVisible();
	}

	const places: [
		name: string,
		module: string,
		path: string,
		check: (page: Page, mock: OpenApiMock) => Promise<void>,
		rows?: false
	][] = [
		[
			'the filters',
			'features/search/facets/FacetRail.svelte',
			'/search?q=lantern',
			(page) => expect(page.getByTestId('facet-host').getByTestId('part-missing')).toBeVisible()
		],
		[
			'the table',
			'features/search/table/ResultsTable.svelte',
			'/search?q=lantern&view=table',
			async (page) => {
				await expect(line(page)).toBeVisible();
				// The list's keys have no row to go to.
				await page.locator('[data-keys-ready]').waitFor({ state: 'attached' });
				await page.keyboard.press('j');
				await page.keyboard.press('k');
			},
			false
		],
		[
			'the cards',
			'features/search/cards/CardList.svelte',
			'/search?q=lantern&density=cards',
			async (page) => {
				await expect(line(page)).toBeVisible();
				await page.locator('[data-keys-ready]').waitFor({ state: 'attached' });
				await page.keyboard.press('j');
			},
			false
		],
		[
			'the bar for the selected rows',
			'features/search/bulk/BulkBar.svelte',
			'/search?q=lantern',
			async (page) => {
				await page.getByTestId('select-mode').click();
				await page.getByTestId(`result-${hashOf(1)}-select`).check();
				await expect(toast(page)).toBeVisible();
				await page.getByTestId(`result-${hashOf(2)}-select`).check();
				await expect(toast(page)).toHaveCount(1);
			}
		],
		[
			"the rows' ticks",
			'features/search/bulk/RowPick.svelte',
			'/search?q=lantern',
			async (page) => {
				await page.getByTestId('select-mode').click();
				await expect(toast(page)).toBeVisible();
			}
		],
		[
			'the filter chips',
			'features/search/query/FilterStrip.svelte',
			'/search?q=lantern+res:1080p',
			async (page) => {
				await page.getByRole('combobox', { name: 'Search torrents' }).click();
				await expect(page.locator('[data-live]')).toHaveText(TEXT);
				// Without a filter there is no chip to miss.
				await page.getByRole('combobox', { name: 'Search torrents' }).fill('lantern');
				await expect(page.locator('[data-live]')).toHaveText('');
			}
		],
		[
			'the bar to make an alert',
			'features/alerts/AlertFromSearchBar.svelte',
			'/search?q=lantern&create-alert=1',
			(page) => expect(line(page)).toBeVisible()
		],
		[
			"a row's actions",
			'features/search/results/RowActions.svelte',
			'/search?q=lantern',
			async (page) => {
				await expect(grid(page)).toBeVisible();
				await expect(line(page)).toHaveCount(0);
			}
		],
		[
			'the banner over the rows',
			'features/search/live/LiveHost.svelte',
			'/search?q=lantern',
			async (page) => {
				await expect(grid(page)).toBeVisible();
				await expect(line(page)).toHaveCount(0);
			}
		],
		[
			"a row's More menu",
			'ui/overlays/Menu.svelte',
			'/search?q=lantern',
			async (page) => {
				await row(page, 1).hover();
				await page.getByTestId(`result-${hashOf(1)}-more`).click();
				await expect(toast(page)).toBeVisible();
			}
		],
		[
			"the table's columns",
			'features/search/table/ColumnChooser.svelte',
			'/search?q=lantern&view=table',
			async (page) => {
				await page.getByTestId('table-columns').click();
				await expect(toast(page)).toBeVisible();
			},
			false
		],
		[
			"the drawer's code",
			'features/detail/DetailHostBody.svelte',
			'/search?q=lantern',
			async (page) => {
				await row(page, 1).click();
				await expect(page).toHaveURL(new RegExp(`/t/${hashOf(1)}`));
				await expect(page.locator('#results [role="alert"]')).toContainText('Retry');
				await page.goBack();
				await expect(page.locator('#results [role="alert"]')).toHaveCount(0);
			}
		]
	];
	for (const [name, module, path, check, rows] of places)
		test(`${name}`, async ({ page, mock }) => {
			await without(page, [module], async () => {
				// Without the fixture's own density and theme in the address: a row names its view there.
				await page.goto(path);
				await check(page, mock);
				await goesOn(page, rows);
			});
		});

	test('the table comes back where the browser fetches a failed part again', async ({
		page,
		browser
	}) => {
		const gate = await chunk(page, 'src/lib/features/search/table/ResultsTable.svelte');
		gate.mode = 'fail';
		await page.goto('/search?q=lantern&view=table');
		await expect(line(page)).toBeVisible();
		await gate.release();
		const view = page.getByTestId('view-select');
		await view.selectOption('list');
		await expect(row(page, 1)).toBeVisible();
		await expect(line(page)).toHaveCount(0);
		await view.selectOption('table');
		// The browser decides, not Lodestar: Chromium keeps a failed module until a reload in older
		// versions (CI's 141) and fetches it again in newer ones (seen in 158). Both answers are right,
		// so keep both branches when CI's browser is updated: 141's just stops being used.
		if (Number(browser.version().split('.')[0]) >= 158)
			await expect(page.getByTestId('results-table')).toBeVisible();
		else await expect(line(page)).toBeVisible();
	});

	test('the sheet of filters on a phone: the press says so', async ({ page, go }) => {
		await page.setViewportSize({ width: 390, height: 844 });
		await without(page, ['ui/overlays/Sheet.svelte'], async () => {
			await go('/search?q=lantern');
			await page.getByTestId('facet-open').click();
			await expect(toast(page)).toBeVisible();
			await goesOn(page);
		});
	});

	test('the filters in the sheet on a phone: the line, inside it', async ({ page, go }) => {
		await page.setViewportSize({ width: 390, height: 844 });
		await without(page, ['features/search/facets/FacetRail.svelte'], async () => {
			await go('/search?q=lantern');
			await page.getByTestId('facet-open').click();
			await expect(page.getByRole('dialog').getByTestId('part-missing')).toBeVisible();
			await expectNoA11yViolations(page);
		});
	});
});

test('Insights, per worker', async ({ page, go, mock }) => {
	const worker = { worker: 0, granted: 1000, marginal: 250, rediscovered: 10, dropped: 2 };
	mock.on('getInsightsDiscover', discoverFixture({ by_worker: [worker] }));
	await without(page, ['features/insights/workers/WorkerBreakdown.svelte'], async () => {
		await go('/insights/discover');
		await expect(line(page)).toHaveText(TEXT);
		await expect(page.getByTestId('insights-stage-kpis')).toBeVisible();
	});
});

test("Help's explanations of terms: the topic reads without them", async ({ page, go }) => {
	await without(page, ['ui/help/TermHelp.svelte'], async () => {
		await go('/help/search');
		await expect(page.locator('h1')).toBeVisible();
		await expect(line(page)).toHaveCount(0);
	});
});

test.describe('a restart', () => {
	type Json = Record<string, unknown>;
	const system = (mock: OpenApiMock, over: Json = {}) =>
		({
			...(mock.operations.find((o) => o.id === 'getSystem')?.example?.body as Json),
			restart_required: ['network.dht_port'],
			...over
		}) as never;
	const count = (page: Page) => page.getByTestId('restart-count');
	/** The watch starts on the first interaction: press until `shown` holds. */
	const engage = (page: Page, shown: () => Promise<void>) =>
		expect(async () => {
			await page.keyboard.press('Shift');
			await shown();
		}).toPass({ timeout: 15_000 });
	const PAGE = 'features/restart/RestartingPage.svelte';

	test('the banner: a message', async ({ page, go, mock }) => {
		mock.on('getSystem', system(mock));
		await without(page, ['features/restart/RestartBanner.svelte'], async () => {
			await go('/settings');
			await engage(page, () => expect(toast(page)).toBeVisible({ timeout: 1_000 }));
		});
	});

	for (const [name, module, button] of [
		['Review', 'features/restart/ReviewList.svelte', 'Review'],
		['the confirmation', 'features/restart/RestartDialog.svelte', 'Restart now']
	] as const)
		test(`${name}: the press says so`, async ({ page, go, mock }) => {
			mock.on('getSystem', system(mock));
			await without(page, [module], async () => {
				await go('/settings');
				await engage(page, () => expect(count(page)).toBeVisible({ timeout: 1_000 }));
				await page.getByRole('button', { name: button }).click();
				await expect(toast(page)).toBeVisible();
				await expect(count(page)).toBeVisible();
				await expect(page.getByRole('button', { name: 'Review' })).toHaveAttribute(
					'aria-expanded',
					'false'
				);
			});
		});

	/** Confirms the restart; the server is down from then on. */
	async function restart(page: Page, mock: OpenApiMock) {
		mock.on('restartSystem', {
			status: 202,
			body: { estimated_seconds: 4, restarting: true }
		} as never);
		await page.route('**/healthz', (route) => route.abort());
		await page.getByRole('button', { name: 'Restart now' }).click();
		await page.getByRole('dialog').getByRole('button', { name: 'Restart now' }).click();
	}

	test('the "restarting" page is here before the server goes down', async ({ page, go, mock }) => {
		mock.on('getSystem', system(mock));
		const gate = await chunk(page, `src/lib/${PAGE}`);
		const ahead = page.waitForEvent('requestfinished', (r) =>
			r.url().endsWith(chunkFile(`src/lib/${PAGE}`))
		);
		await go('/settings');
		await engage(page, () => expect(count(page)).toBeVisible({ timeout: 1_000 }));
		await ahead;
		gate.mode = 'fail';
		await restart(page, mock);
		await expect(page.getByTestId('restarting-page')).toBeVisible();
		expect(gate.asked).toBe(0);
	});

	test('the "restarting" page could never load: the line', async ({ page, go, mock }) => {
		mock.on('getSystem', system(mock));
		await without(page, [PAGE], async () => {
			await go('/settings');
			await engage(page, () => expect(count(page)).toBeVisible({ timeout: 1_000 }));
			await restart(page, mock);
			await expect(line(page)).toBeInViewport();
			await expectNoA11yViolations(page);
		});
	});

	test('the question whether to keep a new address: a message', async ({ page, go, mock }) => {
		mock.on(
			'getSystem',
			system(mock, {
				restart_required: [],
				address_change: {
					state: 'awaiting_confirmation',
					kind: 'http_bind',
					previous_url: 'http://192.168.1.5:8090/',
					stored: true,
					url: 'http://192.168.1.5:9000/',
					deadline: Math.floor(Date.now() / 1000) + 300
				}
			})
		);
		await without(page, ['features/restart/AddressPrompt.svelte'], async () => {
			await go('/settings');
			await engage(page, () => expect(toast(page)).toBeVisible({ timeout: 1_000 }));
		});
	});
});
