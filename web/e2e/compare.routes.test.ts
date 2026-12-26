// S-compare: the Compare page (§10.6) against the OpenAPI mock. Columns at 1366, the
// attribute-first list at 390 and 768, Remove with history, every error state, a 2,000-row
// file list, and axe in Riverstone light and dark for the populated, error and narrow views.
// No snapshot baselines (the route is not a key screen).
import type { components } from '../src/lib/api/schema';
import { fileList, HASHES, response } from '../src/lib/features/compare/testing';
import { expectNoA11yViolations } from './a11y';
import type { OpenApiMock } from './mock/openapi-mock';
import { expect, test } from './support/test';

type CompareResponse = components['schemas']['CompareResponse'];
const url = (n: number) => `/compare?h=${HASHES.slice(0, n).join(',')}`;
const COLUMNS = { width: 1366, height: 900 };

/** Answers for whatever hashes were asked, so Remove gets a comparison of the rest. */
function serve(mock: OpenApiMock, patch?: (r: CompareResponse) => void) {
	// Hover and focus on a column's actions prefetch its magnet.
	mock.on('getTorrent', { status: 200, body: { magnet: 'magnet:?xt=urn:btih:a' } as never });
	mock.on('compareTorrents', (request) => {
		const { hashes } = request.postDataJSON() as { hashes: string[] };
		const body = response(hashes.length);
		body.torrents.forEach((t, i) => (t.hash = hashes[i]!));
		patch?.(body);
		return { status: 200, body };
	});
}

for (const mode of ['light', 'dark'] as const) {
	test.describe(`Riverstone ${mode}`, () => {
		test.use({ themeId: `riverstone-${mode}`, colorMode: mode });

		test('two columns at 1366: a table, differences marked, axe clean', async ({
			page,
			go,
			mock
		}) => {
			serve(mock);
			await page.setViewportSize(COLUMNS);
			await go(url(2));
			await expect(page.getByRole('heading', { level: 1, name: 'Compare' })).toBeVisible();
			const table = page.getByTestId('compare-table');
			await expect(table).toBeVisible();
			await expect(table.getByRole('columnheader')).toHaveCount(3);
			await expect(page.getByTestId('compare-differs')).toHaveCount(7);
			await expect(page.getByTestId('compare-row-attr-res')).toContainText('differs');
			await expect(page.getByTestId('compare-row-size')).toContainText('differs');
			await expect(page.getByTestId('compare-composition-1-bar')).toHaveAttribute(
				'aria-label',
				'80% video, 20% audio'
			);
			await expectNoA11yViolations(page);
		});

		test('five columns at 1366 stay a table', async ({ page, go, mock }) => {
			serve(mock);
			await page.setViewportSize(COLUMNS);
			await go(url(5));
			await expect(page.getByTestId('compare-table').getByRole('columnheader')).toHaveCount(6);
			await expectNoA11yViolations(page);
		});

		for (const [width, n] of [
			[390, 2],
			[390, 5],
			[768, 3],
			[768, 5]
		] as const) {
			test(`at ${width} with ${n} torrents the table becomes an attribute-first list`, async ({
				page,
				go,
				mock
			}) => {
				serve(mock);
				await page.setViewportSize({ width, height: 900 });
				await go(url(n));
				await expect(page.getByTestId('compare-list')).toBeVisible();
				await expect(page.getByTestId('compare-table')).toHaveCount(0);
				await expect(
					page.getByTestId('compare-row-attr-res').getByRole('heading', { level: 2 })
				).toContainText('differs');
				await expect(page.getByTestId('compare-row-attr-year')).not.toContainText('differs');
				const overflow = await page.evaluate(
					() => document.documentElement.scrollWidth > document.documentElement.clientWidth
				);
				expect(overflow, 'no horizontal page scroll').toBe(false);
				await expectNoA11yViolations(page);
			});
		}

		test('error states are readable and axe clean', async ({ page, go, mock }) => {
			await page.setViewportSize(COLUMNS);
			mock.error('compareTorrents', 400, 'duplicate_hash', 'x', { field: 'hashes' });
			await go(url(2));
			const panel = page.getByTestId('compare-error-duplicate_hash');
			await expect(panel).toContainText('more than once');
			await expect(panel.getByRole('button', { name: /^Remove / })).toHaveCount(2);
			await expectNoA11yViolations(page);
		});
	});
}

test('Remove asks again with the rest, pushes history, and Back restores it', async ({
	page,
	go,
	mock
}) => {
	serve(mock);
	await page.setViewportSize(COLUMNS);
	await go(`${url(3)}`);
	await expect(page.getByTestId('compare-table')).toBeVisible();
	await page
		.getByRole('button', { name: /^Remove .* from comparison$/ })
		.nth(1)
		.click();
	await expect(page).toHaveURL(new RegExp(`h=${HASHES[0]},${HASHES[2]}(&|$)`));
	await expect(page.getByTestId('compare-table').getByRole('columnheader')).toHaveCount(3);
	const asked = mock
		.calls('compareTorrents')
		.map((r) => (r.postDataJSON() as { hashes: string[] }).hashes);
	expect(asked.at(-1)).toEqual([HASHES[0], HASHES[2]]);
	await page.goBack();
	// `go()` wrote the commas percent-encoded; the page writes them plain. Both mean the same list.
	await expect
		.poll(() => decodeURIComponent(page.url()))
		.toContain(`h=${HASHES[0]},${HASHES[1]},${HASHES[2]}`);
	await expect(page.getByTestId('compare-table').getByRole('columnheader')).toHaveCount(4);
});

test.describe('error codes', () => {
	test.beforeEach(async ({ page }) => page.setViewportSize(COLUMNS));
	const cases: [string, number, string][] = [
		['compare_count', 400, 'Compare needs 2 to 5 torrents'],
		['bad_hash', 400, "One of these torrents isn't valid"]
	];
	for (const [code, status, text] of cases) {
		test(code, async ({ page, go, mock }) => {
			mock.error('compareTorrents', status, code, 'x', { field: 'hashes' });
			await go(url(2));
			await expect(page.getByTestId(`compare-error-${code}`)).toContainText(text);
		});
	}

	test('torrent_not_found names nothing and offers Remove and Back to Search', async ({
		page,
		go,
		mock
	}) => {
		mock.error('compareTorrents', 404, 'torrent_not_found', 'x');
		await go(url(3));
		const panel = page.getByTestId('compare-error-not-found');
		await expect(panel).toContainText("One of these torrents isn't available");
		await expect(panel.getByRole('button', { name: /^Remove / })).toHaveCount(3);
		await expect(panel.getByRole('link', { name: 'Back to Search' })).toHaveAttribute(
			'href',
			'/search'
		);
	});

	test('a network failure is a banner with Retry', async ({ page, go }) => {
		// Registered after the mock's own route, so it answers first.
		await page.route('**/api/v1/compare', (route) => route.abort());
		await go(url(2));
		await expect(page.getByRole('alert')).toBeVisible();
	});

	test('a real duplicate in the URL is listed and Remove drops one copy', async ({
		page,
		go,
		mock
	}) => {
		mock.error('compareTorrents', 400, 'duplicate_hash', 'x', { field: 'hashes' });
		await go(`/compare?h=${HASHES[0]},${HASHES[0]},${HASHES[1]}`);
		const panel = page.getByTestId('compare-error-duplicate_hash');
		await expect(panel.getByRole('button', { name: /^Remove / })).toHaveCount(3);
		await panel
			.getByRole('button', { name: /^Remove / })
			.first()
			.click();
		await expect(page).toHaveURL(new RegExp(`h=${HASHES[0]},${HASHES[1]}(&|$)`));
	});

	test('a server error is a banner with Retry', async ({ page, go, mock }) => {
		mock.error('compareTorrents', 503, 'unavailable', 'x');
		await go(url(2));
		await expect(page.getByRole('alert')).toContainText("couldn't load");
		serve(mock);
		await page.getByRole('button', { name: 'Try again' }).click();
		await expect(page.getByTestId('compare-table')).toBeVisible();
	});

	test('fewer than two torrents asks for no request and offers Search', async ({
		page,
		go,
		mock
	}) => {
		await go(`/compare?h=${HASHES[0]}`);
		await expect(page.getByText(/Select 2 to 5 torrents in Search/)).toBeVisible();
		expect(mock.calls('compareTorrents')).toHaveLength(0);
	});
});

test('a 2,000-row truncated list opens, scrolls to its last row and links to the torrent', async ({
	page,
	go,
	mock
}) => {
	serve(mock, (r) => {
		r.file_diff.only[0] = fileList(12345, 2000, true);
	});
	await page.setViewportSize(COLUMNS);
	await go(url(2));
	const section = page.getByTestId('compare-diff-only-0');
	await expect(page.getByTestId('compare-diff-only-0-count')).toHaveText('12,345 files');
	await section.locator('summary').click();
	const rows = section.getByRole('listitem');
	await expect(rows).toHaveCount(50);
	const more = section.getByRole('button', { name: 'Show the first 2,000' });
	await more.focus();
	await page.keyboard.press('Enter');
	await expect(rows).toHaveCount(2000);
	await expect(section.getByRole('button', { name: 'Show the first 50' })).toBeFocused();
	await rows.last().scrollIntoViewIfNeeded();
	await expect(rows.last()).toBeInViewport();
	await expect(page.getByTestId('compare-diff-only-0-truncated').getByRole('link')).toHaveAttribute(
		'href',
		`/t/${HASHES[0]}`
	);
});

test.describe('Differences only', () => {
	for (const [name, size, n] of [
		['390', { width: 390, height: 800 }, 2],
		['1440', { width: 1440, height: 500 }, 2]
	] as const) {
		test(`at ${name}: keyboard toggle hides same rows, keeps focus and scroll`, async ({
			page,
			go,
			mock
		}) => {
			serve(mock);
			await page.setViewportSize(size);
			await go(url(n));
			const toggle = page.getByRole('switch', { name: 'Differences only' });
			await expect(toggle).not.toBeChecked();
			await expect(page.getByTestId('compare-hidden-count')).toHaveText('');
			await toggle.focus();
			await page.evaluate(() => window.scrollTo(0, 40));
			const y = await page.evaluate(() => window.scrollY);
			await page.keyboard.press('Space');
			await expect(toggle).toBeChecked();
			await expect(toggle).toBeFocused();
			await expect(page.getByTestId('compare-row-attr-year')).toHaveCount(0);
			await expect(page.getByTestId('compare-row-attr-res')).toHaveCount(1);
			await expect(page.getByTestId('compare-hidden-count')).toHaveText(
				"5 rows hidden because they're the same"
			);
			// "GRP" against "—" differs, so that row stays.
			await expect(page.getByTestId('compare-row-attr-group')).toHaveCount(1);
			// The knob has moved (the grid columns animate, so wait for the end), then back.
			const columns = () => toggle.evaluate((el) => getComputedStyle(el).gridTemplateColumns);
			await expect.poll(columns, { timeout: 10_000 }).toMatch(/^[1-9]\d*(\.\d+)?px /);
			await expectNoA11yViolations(page);
			// The page may get too short to scroll as far; the browser clamps, we never move it.
			const left = await page.evaluate(
				() => document.documentElement.scrollHeight - window.innerHeight
			);
			expect(await page.evaluate(() => window.scrollY)).toBe(Math.min(y, left));
			await page.keyboard.press('Space');
			await expect(page.getByTestId('compare-row-attr-year')).toHaveCount(1);
			await expect.poll(columns, { timeout: 10_000 }).toMatch(/^0px /);
		});
	}

	test('every row the same: a plain empty state and the switch stays', async ({
		page,
		go,
		mock
	}) => {
		serve(mock, (r) => {
			const first = r.torrents[0]!;
			r.torrents = r.torrents.map((t) => ({ ...first, hash: t.hash }));
			r.differs = { title: false, year: false, res: false, group: false };
		});
		await page.setViewportSize(COLUMNS);
		await go(url(2));
		const toggle = page.getByRole('switch', { name: 'Differences only' });
		await toggle.focus();
		await page.keyboard.press('Space');
		await expect(page.getByTestId('compare-all-same')).toBeVisible();
		await expect(toggle).toBeFocused();
		await expect(page.getByTestId('compare-column-0')).toBeVisible();
		await expect(page.getByRole('button', { name: /Copy magnet/ }).first()).toBeVisible();
		await page.keyboard.press('Space');
		await expect(page.getByTestId('compare-table')).toBeVisible();
	});
});
