// Alerts (architecture §10.8): the list, one alert with its "New since …" mark, live updates,
// pausing, the save and delete dialogs, and the error states. The API is the OpenAPI mock, typed
// from schema.d.ts; live events come from `liveEvents`.
import type { Page } from '@playwright/test';
import type { components } from '../src/lib/api/schema';
import { expectNoA11yViolations } from './a11y';
import { dialogSettled } from './support/dialog';
import { liveEvents } from './support/events-server';
import { heightAfterSettling, shifts, watchShifts } from './support/layout-shift';
import {
	body as resultsBody,
	copied,
	hits,
	recordClipboard,
	server
} from './search-results.fixtures';
import { expect, test } from './support/test';
import type { OpenApiMock } from './mock/openapi-mock';

type Saved = components['schemas']['SavedSearchView'];
type Row = components['schemas']['AlertRow'];
type Hit = components['schemas']['SearchHit'];

// A page error (an effect loop, say) can leave the page looking fine: fail on any.
const pageErrors: Error[] = [];
test.beforeEach(({ page }) => {
	pageErrors.length = 0;
	page.on('pageerror', (error) => pageErrors.push(error));
});
test.afterEach(() => expect(pageErrors).toEqual([]));

const T0 = 1_700_000_000;

const saved = (over: Partial<Saved> & Pick<Saved, 'id' | 'name'>): Saved => ({
	alert: true,
	alerts: 0,
	ast: { op: 'all' },
	created_at: T0,
	last_alert_at: null,
	paused: false,
	q: '',
	rss: false,
	sort: null,
	unread: 0,
	updated_at: T0,
	...over
});

const hash = (n: number) => n.toString(16).padStart(40, '0');
const hit = (n: number, over: Partial<Hit> = {}): Hit => ({
	adult_kind: null,
	completed: 12,
	composition: [
		{ group: 'video', bytes: 900, files: 2, pct_bytes: 82, pct_files: 40 },
		{ group: 'audio', bytes: 100, files: 3, pct_bytes: 11, pct_files: 60 }
	],
	content_type: 'video',
	discovered_at: T0 + n * 60,
	files: 5,
	flags: [],
	hash: hash(n),
	hash_v2: null,
	id: n,
	junk_reasons: [],
	junk_score: 0,
	last_scrape_at: T0,
	leechers: 3,
	matched_files: undefined,
	metadata_at: T0,
	name: `Lantern.Keeper.S01E0${n}.1080p.WEB-DL`,
	piece_len: 262144,
	resolution: null,
	resolved_via: null,
	score: 0,
	seeders: 40 + n,
	seeders_approx: false,
	swarm_suspect: false,
	last_seen_at: T0,
	size: 2_147_483_648,
	title: `Lantern Keeper S01E0${n}`,
	trackers_checked: 20,
	trackers_reporting: 4,
	...over
});
const row = (id: number, read: boolean, over: Partial<Hit> = {}): Row => ({
	id,
	created_at: T0 + id * 60,
	read,
	torrent: hit(id, over)
});

const LANTERN = saved({
	id: 1,
	name: 'Lantern Keeper releases',
	q: 'lantern keeper 1080p',
	unread: 2,
	alerts: 5,
	last_alert_at: T0 + 300
});
const FLAC = saved({
	id: 2,
	name: 'New FLAC albums',
	q: 'flac',
	rss: true,
	alerts: 3,
	last_alert_at: T0 + 100
});
const FILMS = saved({ id: 3, name: 'Films to check', q: 'type:movie', paused: true, alert: false });
const ALL = [LANTERN, FLAC, FILMS];

// Two unread (5, 4) above three read (3, 2, 1).
const MIXED: Row[] = [row(5, false), row(4, false), row(3, true), row(2, true), row(1, true)];

function listMocks(mock: OpenApiMock, searches: Saved[] = ALL) {
	mock.on('listSavedSearches', searches);
}
function detailMocks(mock: OpenApiMock, s: Saved = LANTERN, rows: Row[] = MIXED) {
	mock.on('getSavedSearch', s);
	mock.on('listAlerts', { items: rows, next_cursor: null });
	mock.on('markAlertsRead', { ok: true });
}
const body = (request: import('@playwright/test').Request) => request.postDataJSON() as unknown;

async function connected(page: Page) {
	await expect
		.poll(() => page.evaluate(() => window.__sse?.requests.length ?? 0), { timeout: 10_000 })
		.toBeGreaterThan(0);
}

/** Thirty frames: time for a list that asks on and on to do so. */
const frames = (page: Page) =>
	page.evaluate(
		() =>
			new Promise((done) => {
				let left = 30;
				const next = () => (--left ? requestAnimationFrame(next) : done(null));
				next();
			})
	);

test.describe('the list', () => {
	test.use({ viewport: { width: 1366, height: 800 } });

	test("shows each saved search with the server's numbers and states", async ({
		page,
		go,
		mock
	}) => {
		listMocks(mock);
		await go('/alerts');
		await expect(page.getByRole('heading', { level: 1, name: 'Alerts' })).toBeVisible();
		await expect(page.getByTestId('alerts-table')).toBeVisible();
		await expect(page.getByTestId('alerts-unread-1')).toHaveText('2');
		await expect(page.getByTestId('alerts-unread-2')).toHaveText('0');
		await expect(page.getByTestId('alerts-name-1')).toHaveAttribute('href', /^\/alerts\/1/);
		const flac = page.getByTestId('alerts-row-2');
		await expect(flac).toContainText('In the app');
		await expect(flac).toContainText('RSS');
		await expect(flac.getByTestId('alerts-last-2')).not.toHaveText('—');
		const films = page.getByTestId('alerts-row-3');
		await expect(films.getByTestId('alerts-paused-3')).toHaveText('Paused');
		await expect(films).toContainText('None');
		await expect(films.getByTestId('alerts-last-3')).toContainText('No alerts yet');
		// The switch is labelled for its on state: a paused alert's "Active" is off.
		await expect(page.getByRole('switch', { name: 'Active: Films to check' })).not.toBeChecked();
		await expect(
			page.getByRole('switch', { name: 'Active: Lantern Keeper releases' })
		).toBeChecked();
	});

	test('an empty query reads “Every new torrent”', async ({ page, go, mock }) => {
		listMocks(mock, [saved({ id: 1, name: 'Everything' })]);
		await go('/alerts');
		await expect(page.getByTestId('alerts-row-1')).toContainText('Every new torrent');
	});

	test('an alerts event refetches the list once and updates it in place', async ({
		page,
		go,
		mock
	}) => {
		const events = await liveEvents(page);
		listMocks(mock);
		await go('/alerts');
		await expect(page.getByTestId('alerts-unread-1')).toHaveText('2');
		await connected(page);
		listMocks(mock, [{ ...LANTERN, unread: 3, alerts: 6 }, FLAC, FILMS]);
		const before = mock.calls('listSavedSearches').length;
		await events.send('alerts', { saved_search: 1, matched: 1, alert: 6, max_id: 6, notify: true });
		await events.send('alerts', {
			saved_search: 2,
			matched: 1,
			alert: 7,
			max_id: 7,
			notify: false
		});
		await expect(page.getByTestId('alerts-unread-1')).toHaveText('3');
		expect(mock.calls('listSavedSearches').length - before).toBeLessThanOrEqual(2);
		await expect(page.getByTestId('alerts-name-1')).toBeVisible();
	});

	test('pausing and resuming is a toggle with no confirmation', async ({ page, go, mock }) => {
		listMocks(mock);
		mock.on('patchSavedSearch', (request) => ({
			status: 200,
			body: { ...LANTERN, paused: (body(request) as { paused: boolean }).paused }
		}));
		await go('/alerts');
		const toggle = page.getByRole('switch', { name: 'Active: Lantern Keeper releases' });
		await toggle.uncheck();
		await expect(page.getByTestId('alerts-paused-1')).toBeVisible();
		expect(body(mock.calls('patchSavedSearch')[0]!)).toEqual({ paused: true });
		await expect(toggle).not.toBeChecked();
		await toggle.check();
		await expect(page.getByTestId('alerts-paused-1')).toHaveCount(0);
		await expect(toggle).toBeChecked();
		expect(body(mock.calls('patchSavedSearch')[1]!)).toEqual({ paused: false });
		await expect(page.getByTestId('alerts-resume-help-1')).toHaveText(
			'Resuming skips torrents indexed while it was paused.'
		);
		expect(mock.calls('patchSavedSearch')).toHaveLength(2);
	});

	test('a failed pause goes back with an error toast', async ({ page, go, mock }) => {
		listMocks(mock);
		mock.error('patchSavedSearch', 500, 'internal', 'boom');
		await go('/alerts');
		const toggle = page.getByRole('switch', { name: 'Active: Lantern Keeper releases' });
		// click, not uncheck(): the toggle may already be back by the time uncheck() looks.
		await toggle.click();
		await expect(toggle).toBeChecked();
		await expect(
			page.getByText("Couldn't change “Lantern Keeper releases”", { exact: false })
		).toBeVisible();
	});

	test('with no alerts it offers one next step', async ({ page, go, mock }) => {
		listMocks(mock, []);
		await go('/alerts');
		await expect(page.getByRole('heading', { name: 'No alerts yet' })).toBeVisible();
		await expect(page.getByRole('button', { name: 'Create alert' })).toHaveCount(1);
	});

	test('a failed load shows a banner with Retry, and a retry recovers', async ({
		page,
		go,
		mock
	}) => {
		mock.error('listSavedSearches', 500, 'internal', 'boom');
		await go('/alerts');
		await expect(page.getByRole('alert')).toContainText("Couldn't load your alerts");
		listMocks(mock);
		await page.getByRole('button', { name: 'Retry' }).click();
		await expect(page.getByTestId('alerts-row-1')).toBeVisible();
	});
});

test.describe('layout by width', () => {
	for (const [width, table] of [
		[390, false],
		[768, true],
		[1366, true]
	] as const) {
		test(`${width} px shows ${table ? 'a table' : 'a stacked list'}`, async ({
			page,
			go,
			mock
		}) => {
			await page.setViewportSize({ width, height: 800 });
			listMocks(mock);
			await go('/alerts');
			await expect(page.getByTestId('alerts-row-1')).toBeVisible();
			await expect(page.getByTestId('alerts-table')).toHaveCount(table ? 1 : 0);
			await expect(page.getByTestId('alerts-stack')).toHaveCount(table ? 0 : 1);
			const overflow = await page.evaluate(
				() => document.documentElement.scrollWidth > document.documentElement.clientWidth
			);
			expect(overflow).toBe(false);
		});
	}
});

test.describe('one alert', () => {
	test.use({ viewport: { width: 1366, height: 900 } });

	test('opens from the list, shows the mark where the flags change and marks read', async ({
		page,
		go,
		mock
	}) => {
		listMocks(mock);
		detailMocks(mock);
		await go('/alerts');
		await page.getByTestId('alerts-name-1').click();
		await expect(page).toHaveURL(/\/alerts\/1/);
		await expect(
			page.getByRole('heading', { level: 1, name: 'Lantern Keeper releases' })
		).toBeVisible();
		await expect(page.getByTestId('alert-opened-unread')).toHaveText('2 new');
		const mark = page.getByRole('heading', { level: 2, name: /^New since / });
		await expect(mark).toBeVisible();
		const y = async (loc: ReturnType<Page['locator']>) => (await loc.boundingBox())!.y;
		const above = await y(page.getByTestId('alert-row-4'));
		const mid = await y(mark);
		const below = await y(page.getByTestId('alert-row-3'));
		expect(above).toBeLessThan(mid);
		expect(mid).toBeLessThan(below);
		await expect.poll(() => mock.calls('markAlertsRead').length).toBe(1);
		expect(body(mock.calls('markAlertsRead')[0]!)).toEqual({ saved_search: 1, through: 5 });
		await expect(page.getByTestId('alert-row-5-title')).toHaveText('Lantern Keeper S01E05');
		await expect(page.getByTestId('alert-row-5-raw')).toContainText('Lantern.Keeper.S01E05');
		await expect(page.getByTestId('alert-row-5-size')).toHaveText('2.00 GiB');
		await expect(page.getByTestId('alert-row-5-trackers')).toHaveCount(0); // the drawer's (UI review U11)
		await expect(page.getByTestId('alert-open-search')).toHaveAttribute(
			'href',
			/^\/search\?q=lantern\+keeper\+1080p/
		);
	});

	test('on a phone the row still shows when it matched (its own fact comes first)', async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width: 390, height: 800 });
		detailMocks(mock, { ...LANTERN, unread: 0 }, [row(3, true), row(2, true)]);
		await go('/alerts/1');
		const matched = page.getByTestId('alert-row-3-matched');
		await expect(matched).toBeVisible();
		const box = (await matched.boundingBox())!;
		expect(box.x).toBeGreaterThanOrEqual(0);
		expect(box.x + box.width).toBeLessThanOrEqual(390);
		// Inside the row, which clips its facts line at its own edge.
		const rowBox = (await page.getByTestId('alert-row-3').boundingBox())!;
		expect(box.x + box.width).toBeLessThanOrEqual(rowBox.x + rowBox.width);
		// Without a warning the facts are one line, so the row's text stands in its middle.
		const facts = page.getByTestId('alert-row-3').locator('.rr-facts');
		await expect(facts.locator('> .rr-extra + .rr-badges > .rr-optional').first()).toBeAttached();
		expect((await facts.boundingBox())!.height).toBeLessThan(24);
	});

	test('with nothing unread there is no mark and nothing is marked', async ({ page, go, mock }) => {
		detailMocks(mock, { ...LANTERN, unread: 0 }, [row(3, true), row(2, true)]);
		await go('/alerts/1');
		await expect(page.getByTestId('alert-row-3')).toBeVisible();
		await expect(page.getByTestId('alert-divider')).toHaveCount(0);
		expect(mock.calls('markAlertsRead')).toHaveLength(0);
	});

	test('an event raises the banner; Show reloads, re-places the mark and marks read', async ({
		page,
		go,
		mock
	}) => {
		const events = await liveEvents(page);
		detailMocks(mock);
		await go('/alerts/1');
		await expect(page.getByTestId('alert-row-5')).toBeVisible();
		await connected(page);
		await expect.poll(() => mock.calls('markAlertsRead').length).toBe(1);
		// Another search's event does nothing here: it comes first, then this search's, so by the
		// time the banner shows the first has been handled (events arrive in order).
		await events.send('alerts', { saved_search: 2, matched: 1, alert: 9, max_id: 9, notify: true });
		mock.on('getSavedSearch', { ...LANTERN, unread: 1, alerts: 6 });
		await events.send('alerts', { saved_search: 1, matched: 1, alert: 6, max_id: 6, notify: true });
		await expect(page.getByTestId('alert-banner')).toHaveText('1 new alert');
		expect(mock.calls('getSavedSearch')).toHaveLength(2); // the page's own load, then one event
		await expect(page.getByTestId('alert-live')).toHaveText('1 new alert');
		// The list stays as it was until Show.
		await expect(page.getByTestId('alert-row-6')).toHaveCount(0);

		mock.on('listAlerts', {
			items: [row(6, false), ...MIXED.map((r) => ({ ...r, read: true }))],
			next_cursor: null
		});
		await page.getByTestId('alert-show').click();
		await expect(page.getByTestId('alert-row-6')).toBeVisible();
		await expect(page.getByTestId('alert-banner')).toHaveCount(0);
		await expect.poll(() => mock.calls('markAlertsRead').length).toBe(2);
		expect(body(mock.calls('markAlertsRead')[1]!)).toEqual({ saved_search: 1, through: 6 });
		await expect(page.getByTestId('alert-divider')).toBeVisible();
	});

	test('the empty states say what to expect', async ({ page, go, mock }) => {
		detailMocks(mock, { ...LANTERN, unread: 0 }, []);
		await go('/alerts/1');
		await expect(page.getByTestId('alert-empty')).toHaveText(
			'No matches yet. New torrents that match appear here.'
		);
		detailMocks(mock, { ...LANTERN, unread: 0, paused: true }, []);
		await go('/alerts/1');
		await expect(page.getByTestId('alert-empty')).toHaveText('Paused: no new alerts are recorded.');
	});

	test('an RSS alert shows its whole feed address, selects it on focus and copies it', async ({
		page,
		go,
		mock
	}) => {
		await recordClipboard(page);
		detailMocks(mock, { ...FLAC, unread: 0 }, []);
		await go('/alerts/2');
		const feed = page.getByTestId('alert-feed');
		const address = `${new URL(page.url()).origin}/api/v1/feeds/2`;
		await expect(feed).toHaveValue(address);
		await feed.focus();
		const selected = await feed.evaluate((el: HTMLInputElement) =>
			el.value.slice(el.selectionStart ?? 0, el.selectionEnd ?? 0)
		);
		expect(selected).toBe(address);
		await page.getByRole('button', { name: 'Copy', exact: true }).click();
		await expect(page.getByText('Address copied')).toBeVisible();
		expect(await copied(page)).toBe(address);
		await expect(page.getByRole('link', { name: 'Settings → Security' })).toHaveAttribute(
			'href',
			/^\/settings\/security/
		);
	});

	test('a missing alert says so and links back', async ({ page, go, mock }) => {
		mock.error('getSavedSearch', 404, 'saved_search_not_found');
		mock.error('listAlerts', 404, 'saved_search_not_found');
		await go('/alerts/77');
		await expect(
			page.getByRole('heading', { level: 1, name: "This alert doesn't exist any more" })
		).toBeVisible();
		await expect(page.getByRole('link', { name: 'Back to Alerts' })).toHaveAttribute(
			'href',
			/^\/alerts/
		);
	});

	test('a bad id is a 404', async ({ page, go }) => {
		await go('/alerts/abc');
		await expect(page.getByTestId('state-screen')).toBeVisible();
	});

	test('a failed load keeps the page honest, and Retry recovers', async ({ page, go, mock }) => {
		mock.error('getSavedSearch', 500, 'internal', 'boom');
		mock.error('listAlerts', 500, 'internal', 'boom');
		await go('/alerts/1');
		await expect(page.getByRole('alert')).toContainText("Couldn't load your alerts");
		const back = page.getByRole('link', { name: 'Back to Alerts' });
		await expect(back).toBeVisible();
		detailMocks(mock);
		await page.getByRole('button', { name: 'Retry' }).click();
		await expect(page.getByTestId('alert-row-5')).toBeVisible();
		await expect(back).toHaveCount(1);
	});

	test('the way back above the name goes to Alerts', async ({ page, go, mock }) => {
		detailMocks(mock);
		mock.on('listSavedSearches', []);
		await go('/alerts/1');
		await expect(page.getByTestId('alert-row-5')).toBeVisible();
		const back = page.getByRole('link', { name: 'Back to Alerts' });
		const [link, name] = [
			await back.boundingBox(),
			await page.getByTestId('alert-name').boundingBox()
		];
		expect(link!.y + link!.height).toBeLessThanOrEqual(name!.y);
		await back.click();
		await expect(page).toHaveURL(/\/alerts(\?|$)/);
		await expect(page.getByRole('heading', { level: 1, name: 'Alerts' })).toBeVisible();
	});

	test('a list that can’t start over asks once, and Retry starts it', async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width: 1366, height: 800 });
		mock.on('getSavedSearch', { ...LANTERN, unread: 0 });
		mock.on('markAlertsRead', { ok: true });
		let expired = false;
		let failing = true;
		mock.on('listAlerts', (request) => {
			if (new URL(request.url()).searchParams.get('cursor')) {
				if (expired) return { items: [row(4, true)], next_cursor: null };
				expired = true;
				return { status: 410, body: { error: { code: 'cursor_expired', message: 'expired' } } };
			}
			return expired && failing
				? { status: 502, body: { error: { code: 'bad_gateway', message: 'bad gateway' } } }
				: { items: [row(6, true), row(5, true)], next_cursor: 'c1' };
		});
		await go('/alerts/1');
		const retry = page.getByRole('button', { name: 'Retry' });
		await expect(retry).toBeVisible();
		// The first page, page 2, the first page again; then nothing until the reader asks.
		const asked = () => mock.calls('listAlerts').length;
		expect(asked()).toBe(3);
		await frames(page);
		expect(asked()).toBe(3);
		await expect(page.getByTestId('alert-row-5')).toBeVisible();
		failing = false;
		await retry.click();
		await expect(retry).toHaveCount(0);
		await expect(page.getByTestId('alert-row-4')).toBeVisible(); // the next page comes again
		expect(asked()).toBe(5);
	});

	for (const bad of [2, 3])
		test(`page ${bad} always refused: the list starts over once, then asks`, async ({
			page,
			go,
			mock
		}) => {
			mock.on('getSavedSearch', { ...LANTERN, unread: 0 });
			mock.on('markAlertsRead', { ok: true });
			mock.on('listAlerts', (request) => {
				// The cursor is the page it asks for.
				const asks = Number(new URL(request.url()).searchParams.get('cursor') ?? 1);
				return asks === bad
					? { status: 410, body: { error: { code: 'cursor_expired', message: 'expired' } } }
					: {
							items: [row(8 - 2 * asks, true), row(7 - 2 * asks, true)],
							next_cursor: `${asks + 1}`
						};
			});
			await go('/alerts/1');
			const retry = page.getByRole('button', { name: 'Retry' });
			const asked = () => mock.calls('listAlerts').length;
			// Every page up to the refused one, twice; then nothing until the reader asks.
			const steady = async (n: number) => {
				await expect(retry).toBeVisible();
				await expect.poll(asked, { intervals: [200, 200, 200, 200, 200] }).toBe(n);
				await frames(page);
				expect(asked()).toBe(n);
			};
			await steady(2 * bad);
			await expect(page.getByTestId('alert-row-5')).toBeVisible();
			await retry.click();
			// The refused page, then all of them: a Retry starts the list over once more.
			await expect.poll(asked).toBe(3 * bad + 1);
			await steady(3 * bad + 1);
		});

	test('a later page appends; a bad cursor starts over', async ({ page, go, mock }) => {
		mock.on('getSavedSearch', { ...LANTERN, unread: 0 });
		mock.on('markAlertsRead', { ok: true });
		let pages = 0;
		mock.on('listAlerts', (request) => {
			const cursor = new URL(request.url()).searchParams.get('cursor');
			pages++;
			if (cursor === null) return { items: [row(6, true), row(5, true)], next_cursor: 'c1' };
			if (cursor === 'c1' && pages <= 3)
				return { status: 400, body: { error: { code: 'bad_cursor', message: 'bad' } } };
			return { items: [row(4, true)], next_cursor: null };
		});
		await go('/alerts/1');
		await expect(page.getByTestId('alert-row-6')).toBeVisible();
		// The list pages by itself once its end is reached; the bad cursor restarts from page 1.
		// Then the next page comes: it stayed out for good when the new page 1 was as long as the old.
		await expect(page.getByTestId('alert-row-4')).toBeVisible();
		expect(pages).toBe(4);
	});

	test('deleting from the page asks first, then goes to the list', async ({ page, go, mock }) => {
		detailMocks(mock, { ...FLAC, unread: 0 }, []);
		mock.on('deleteSavedSearch', { ok: true });
		mock.on('listSavedSearches', [LANTERN]);
		await go('/alerts/2');
		await page.getByTestId('alert-delete').click();
		const dialog = page.getByRole('dialog', { name: "Delete 'New FLAC albums' and its history?" });
		await expect(dialog).toContainText('Its matches are deleted, and its RSS feed stops working.');
		await expect(dialog.getByRole('button', { name: 'Cancel' })).toBeFocused();
		await dialog.getByRole('button', { name: 'Delete' }).click();
		await expect(page).toHaveURL(/\/alerts(\?|$)/);
		expect(mock.calls('deleteSavedSearch')).toHaveLength(1);
		await expect(page.getByText('Deleted “New FLAC albums”').first()).toBeVisible();
	});
});

// Create alert starts on Search (U18): the list's button goes there with the bar, and the dialog
// opens from the bar with the shown query.
async function openCreate(page: Page, go: (path: string) => Promise<unknown>, mock: OpenApiMock) {
	server(mock, () => resultsBody(hits(3)));
	await go('/search?q=nature+4k&create-alert=1');
	await page.getByTestId('alert-from-search').getByRole('button', { name: 'Create alert' }).click();
}

test.describe('Create alert from a search (X-alert-noun)', () => {
	test.use({ viewport: { width: 1366, height: 800 } });

	test('the list button opens Search with the bar, the query and its match count', async ({
		page,
		go,
		mock
	}) => {
		listMocks(mock);
		server(mock, () => resultsBody(hits(3)));
		await go('/alerts');
		await page.getByTestId('alerts-new').click();
		await expect(page).toHaveURL(/\/search\?.*create-alert=1/);
		const bar = page.getByTestId('alert-from-search');
		await expect(bar.getByRole('heading', { name: 'Create alert from this search' })).toBeVisible();
		await expect(bar.getByTestId('alert-bar-empty')).toBeVisible();
		await expect(bar.getByRole('button', { name: 'Create alert' })).toBeDisabled();
		await go('/search?q=lantern&create-alert=1');
		await expect(bar.getByText('lantern')).toBeVisible();
		await expect(bar.getByTestId('alert-bar-matches')).toContainText('torrents match now');
		await expect(bar.getByRole('button', { name: 'Create alert' })).toBeEnabled();
	});

	test('the bar stays while you type another query', async ({ page, go, mock }) => {
		server(mock, () => resultsBody(hits(3)));
		await go('/search?q=lantern&create-alert=1');
		const bar = page.getByTestId('alert-from-search');
		await expect(bar.getByText('lantern')).toBeVisible();
		const input = page.getByRole('combobox').first();
		await input.fill('nature 4k');
		await input.press('Enter');
		await expect(page).toHaveURL(/q=nature/);
		await expect(page).toHaveURL(/create-alert=1/);
		await expect(bar.getByText('nature 4k')).toBeVisible();
	});

	test('the bar goes when you leave the flow inside the app', async ({ page, go, mock }) => {
		server(mock, () => resultsBody(hits(3)));
		await go('/search?q=lantern&create-alert=1');
		const bar = page.getByTestId('alert-from-search');
		await expect(bar).toBeVisible();
		await page.getByRole('link', { name: 'Search', exact: true }).click();
		await expect(page).not.toHaveURL(/create-alert/);
		await expect(bar).toHaveCount(0);
	});

	test('no bar without the parameter', async ({ page, go, mock }) => {
		server(mock, () => resultsBody(hits(3)));
		await go('/search?q=lantern');
		await expect(page.getByTestId('results-count')).toBeVisible();
		await expect(page.getByTestId('alert-from-search')).toHaveCount(0);
	});

	test('the toast says "Alert created" and View links to the alert', async ({ page, go, mock }) => {
		listMocks(mock);
		mock.on('createSavedSearch', (request) => ({
			status: 201,
			body: saved({ id: 9, ...(body(request) as object), name: 'Nature docs' })
		}));
		mock.on('getSavedSearch', saved({ id: 9, name: 'Nature docs' }));
		mock.on('listAlerts', { items: [], next_cursor: null });
		await openCreate(page, go, mock);
		const dialog = page.getByRole('dialog', { name: 'Create alert' });
		await dialog.getByLabel('Name').fill('Nature docs');
		await dialog.getByRole('button', { name: 'Create alert' }).click();
		const toast = page.getByTestId('toast');
		await expect(toast).toContainText('Alert created');
		await toast.getByRole('link', { name: 'View' }).click();
		await expect(page).toHaveURL(/\/alerts\/9/);
	});
});

test.describe('the alert page header at 320 px (DR-a-18)', () => {
	test.use({ viewport: { width: 320, height: 800 } });

	test('Active and Delete share one row under the query', async ({ page, go, mock }) => {
		detailMocks(mock);
		await go('/alerts/1');
		const actions = page.getByTestId('alert-actions');
		await expect(actions).toBeVisible();
		await expect(actions.getByTestId('alert-delete')).toBeVisible();
		await expect
			.poll(
				async () => {
					const [a, b] = await Promise.all([
						actions.getByRole('switch').boundingBox(),
						actions.getByTestId('alert-delete').boundingBox()
					]);
					return a && b ? Math.abs(a.y + a.height / 2 - (b.y + b.height / 2)) < 8 : null;
				},
				{ timeout: 10_000 }
			)
			.toBe(true);
		expect(
			await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)
		).toBe(true);
		// X-notify-dispatch: the link shows, and leads to where alerts are routed.
		await expect(page.getByTestId('alert-notifications-link')).toHaveAttribute(
			'href',
			/\/settings\/notifications(\?|$)/
		);
	});
});

test.describe('the dialogs', () => {
	test.use({ viewport: { width: 1366, height: 800 } });

	test('save: fields, defaults, and the toast’s View opens the new alert', async ({
		page,
		go,
		mock
	}) => {
		listMocks(mock);
		mock.on('createSavedSearch', (request) => ({
			status: 201,
			body: saved({ id: 9, name: 'Nature docs', ...(body(request) as object) })
		}));
		mock.on('getSavedSearch', saved({ id: 9, name: 'Nature docs', rss: true }));
		mock.on('listAlerts', { items: [], next_cursor: null });
		await openCreate(page, go, mock);
		const dialog = page.getByRole('dialog', { name: 'Create alert' });
		await expect(dialog.getByLabel('Name')).toBeVisible();
		await expect(dialog.getByLabel('Query')).toHaveValue('nature 4k');
		await expect(dialog.getByText('Alerts cover torrents indexed from now on')).toBeVisible();
		await expect(dialog.getByRole('checkbox', { name: 'In the app' })).toBeChecked();
		await expect(dialog.getByRole('checkbox', { name: 'RSS feed' })).not.toBeChecked();
		await dialog.getByLabel('Name').fill('Nature docs');
		await dialog.getByRole('checkbox', { name: 'RSS feed' }).check();
		await dialog.getByRole('button', { name: 'Create alert' }).click();
		await expect(page.getByTestId('toast-action')).toHaveAttribute('href', /^\/alerts\/9(\?|$)/);
		expect(body(mock.calls('createSavedSearch')[0]!)).toEqual({
			name: 'Nature docs',
			q: 'nature 4k',
			alert: true,
			rss: true
		});
	});

	test('save: an empty name is caught before sending', async ({ page, go, mock }) => {
		listMocks(mock);
		await openCreate(page, go, mock);
		const dialog = page.getByRole('dialog', { name: 'Create alert' });
		await dialog.getByRole('button', { name: 'Create alert' }).click();
		await expect(dialog.getByTestId('field-error')).toContainText('1 to 200 characters');
		expect(mock.calls('createSavedSearch')).toHaveLength(0);
	});

	test('save: a query syntax error is shown on the query and its span is selected', async ({
		page,
		go,
		mock
	}) => {
		listMocks(mock);
		mock.error('createSavedSearch', 400, 'query_syntax', 'Unmatched ")" at position 6.', {
			start: 6,
			end: 7
		});
		await openCreate(page, go, mock);
		const dialog = page.getByRole('dialog', { name: 'Create alert' });
		await dialog.getByLabel('Name').fill('Broken');
		await dialog.getByLabel('Query').fill('lantern) 1080p');
		await dialog.getByRole('button', { name: 'Create alert' }).click();
		await expect(dialog.getByTestId('field-error')).toContainText('Unmatched ")" at position 6.');
		await expect(dialog.getByLabel('Query')).toBeFocused();
		const sel = await dialog
			.getByLabel('Query')
			.evaluate((el: HTMLInputElement) => [el.selectionStart, el.selectionEnd]);
		expect(sel).toEqual([6, 7]);
		await expect(dialog).toBeVisible();
	});

	test('save: too many saved searches is a form-level message', async ({ page, go, mock }) => {
		listMocks(mock);
		mock.error('createSavedSearch', 409, 'too_many_saved_searches');
		await openCreate(page, go, mock);
		const dialog = page.getByRole('dialog', { name: 'Create alert' });
		await dialog.getByLabel('Name').fill('One more');
		await dialog.getByRole('button', { name: 'Create alert' }).click();
		await expect(dialog.getByRole('alert')).toContainText(
			'You have 1,000 alerts, the most Lodestar keeps. Delete one to add another.'
		);
		await expect(dialog.getByLabel('Name')).toHaveValue('One more');
	});

	test('delete from the list: a specific question, then focus moves to the next row', async ({
		page,
		go,
		mock
	}) => {
		listMocks(mock);
		mock.on('deleteSavedSearch', { ok: true });
		await go('/alerts');
		await page.getByTestId('alerts-delete-2').click();
		const dialog = page.getByRole('dialog', { name: "Delete 'New FLAC albums' and its history?" });
		await expect(dialog.getByRole('button', { name: 'Cancel' })).toBeFocused();
		mock.on('listSavedSearches', [LANTERN, FILMS]);
		await dialog.getByRole('button', { name: 'Delete' }).click();
		await expect(page.getByTestId('alerts-row-2')).toHaveCount(0);
		await expect(page.getByTestId('alerts-name-3')).toBeFocused();
	});

	test('delete: an alert that is already gone counts as deleted', async ({ page, go, mock }) => {
		listMocks(mock);
		mock.error('deleteSavedSearch', 404, 'saved_search_not_found');
		await go('/alerts');
		await page.getByTestId('alerts-delete-3').click();
		const dialog = page.getByRole('dialog');
		await expect(dialog).toContainText(
			"Its matches are deleted. This can't be undone.".replace('’', "'")
		);
		mock.on('listSavedSearches', [LANTERN, FLAC]);
		await dialog.getByRole('button', { name: 'Delete' }).click();
		await expect(page.getByTestId('alerts-row-3')).toHaveCount(0);
		await expect(page.getByTestId('alerts-name-2')).toBeFocused();
	});
});

for (const [name, themeId, colorMode] of [
	['Riverstone light', 'riverstone-light', 'light'],
	['Riverstone dark', 'riverstone-dark', 'dark']
] as const) {
	test.describe(`axe, ${name}`, () => {
		test.use({ themeId, colorMode, viewport: { width: 1366, height: 900 } });

		test('the list, the empty list and a failed load', async ({ page, go, mock }) => {
			listMocks(mock);
			await go('/alerts');
			await expect(page.getByTestId('alerts-row-1')).toBeVisible();
			await expectNoA11yViolations(page);
			await page.setViewportSize({ width: 390, height: 800 });
			await expect(page.getByTestId('alerts-stack')).toBeVisible();
			await expectNoA11yViolations(page);

			listMocks(mock, []);
			await go('/alerts');
			await expect(page.getByRole('heading', { name: 'No alerts yet' })).toBeVisible();
			await expectNoA11yViolations(page);

			mock.error('listSavedSearches', 500, 'internal', 'boom');
			await go('/alerts');
			await expect(page.getByRole('alert')).toBeVisible();
			await expectNoA11yViolations(page);
		});

		test('one alert, its banner and a missing one', async ({ page, go, mock }) => {
			const events = await liveEvents(page);
			detailMocks(mock);
			await go('/alerts/1');
			await expect(page.getByTestId('alert-divider')).toBeVisible();
			await expectNoA11yViolations(page);
			await connected(page);
			mock.on('getSavedSearch', { ...LANTERN, unread: 2 });
			await events.send('alerts', {
				saved_search: 1,
				matched: 2,
				alert: 7,
				max_id: 7,
				notify: true
			});
			await expect(page.getByTestId('alert-banner')).toBeVisible();
			await expectNoA11yViolations(page);

			mock.error('getSavedSearch', 404, 'saved_search_not_found');
			mock.error('listAlerts', 404, 'saved_search_not_found');
			await go('/alerts/77');
			await expect(page.getByRole('link', { name: 'Back to Alerts' })).toBeVisible();
			await expectNoA11yViolations(page);
		});

		test('both dialogs open', async ({ page, go, mock }) => {
			listMocks(mock);
			await openCreate(page, go, mock);
			await dialogSettled(page, 'Create alert');
			await expectNoA11yViolations(page);
			await page.keyboard.press('Escape');
			await expect(page.getByRole('dialog')).toHaveCount(0);
			listMocks(mock); // Search's mock answers the saved-search list too
			await go('/alerts');
			await page.getByTestId('alerts-delete-2').click();
			await dialogSettled(page);
			await expectNoA11yViolations(page);
		});
	});
}

test.describe('under a coarse pointer', () => {
	test.use({ hasTouch: true, isMobile: true, viewport: { width: 390, height: 800 } });
	test('an alert name is a 44 px target', async ({ page, go, mock }) => {
		listMocks(mock);
		await go('/alerts');
		const box = (await page.getByTestId('alerts-name-1').boundingBox())!;
		expect(box.height).toBeGreaterThanOrEqual(44);
	});
});

test.describe('X-narrow-states-2: no blank card', () => {
	for (const [name, rows, query] of [
		['two matches', [row(2, true), row(1, true)], ''],
		['unread matches (a mark row)', [row(2, false), row(1, true)], ''],
		['compact density', [row(2, false), row(1, true)], '?density=compact']
	] as const) {
		for (const width of [320, 390]) {
			for (const root of [16, 20]) {
				test(`${name} at ${width} px, ${root} px root font: the list ends where the rows end, with no layout shift`, async ({
					page,
					go,
					mock
				}) => {
					await page.setViewportSize({ width, height: 844 });
					// The root font size, set before the page's own scripts read their tokens.
					await page.addInitScript((px) => {
						const set = () => (document.documentElement.style.fontSize = `${px}px`);
						if (document.documentElement) set();
						else document.addEventListener('readystatechange', set, { once: true });
					}, root);
					await watchShifts(page, '.al-list');
					detailMocks(mock, { ...LANTERN, unread: 0 }, [...rows]);
					await go(`/alerts/1${query}`);
					await expect(page.getByTestId('alert-row-2')).toBeVisible();
					expect(
						await page.evaluate(() => getComputedStyle(document.documentElement).fontSize)
					).toBe(`${root}px`);
					const sized = await heightAfterSettling(page, '.al-list');
					expect(sized.after).toBe(sized.before);
					const m = await page.evaluate(() => {
						const list = document.querySelector('.al-list')!.getBoundingClientRect();
						const last = document
							.querySelector('[data-testid="alert-row-1"]')!
							.getBoundingClientRect();
						const grid = document.querySelector('.al-list [role="grid"]') as HTMLElement;
						return {
							blank: list.bottom - last.bottom,
							scrollHeight: grid.scrollHeight,
							clientHeight: grid.clientHeight
						};
					});
					// Only the card's border and the row's own padding sit below the last row: not a
					// band, and never a clipped row (a negative gap) or a scroll.
					expect(m.blank).toBeGreaterThanOrEqual(0);
					expect(m.blank).toBeLessThan(24);
					expect(m.scrollHeight).toBe(m.clientHeight);
					// A "since you last looked" mark that doesn't fit is cut with an ellipsis, never mid-word.
					const mark = page.getByTestId('alert-divider');
					if (await mark.count()) {
						const css = await mark.evaluate((el) => {
							const c = getComputedStyle(el);
							return [c.textOverflow, c.overflow, c.whiteSpace];
						});
						expect(css).toEqual(['ellipsis', 'hidden', 'nowrap']);
					}
					expect(await shifts(page)).toEqual([]);
				});
			}
		}
	}
});

for (const width of [320, 390]) {
	test(`a suspect torrent's warning shows beside the alert's own fact at ${width} px`, async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width, height: 800 });
		detailMocks(mock, LANTERN, [
			row(2, true, { swarm_suspect: true }),
			row(1, true, { swarm_suspect: true, verified: false })
		]);
		await go('/alerts/1');
		for (const id of [1, 2]) {
			const badge = page.getByTestId(`alert-row-${id}-suspect-badge`);
			await expect(badge).toHaveText('Suspect seeders');
			await expect
				.poll(() =>
					badge.evaluate((el) => {
						const line = el.closest('.rr-facts')!.getBoundingClientRect();
						// The icon and the words, whole (standards §4).
						const words = el.querySelector('span')!;
						return [el.querySelector('svg')!, words].every((part) => {
							const r = part.getBoundingClientRect();
							return (
								r.width > 8 &&
								r.bottom <= line.bottom + 1 &&
								r.right <= line.right + 1 &&
								words.scrollWidth <= words.clientWidth
							);
						});
					})
				)
				.toBe(true);
			await expect(page.getByTestId(`alert-row-${id}-matched`)).toBeInViewport();
		}
	});
}
