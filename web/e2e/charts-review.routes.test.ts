// The UI review's chart findings (X-charts; docs/review/2026-11-13-ui-ux/: I8, I20, I24, I26,
// I27, L5, P1), in the real browser against the OpenAPI mock: category colours and sorted loss bars
// on Insights, the chart font and legend, and Discovered's lower edge bin drawn apart with edge
// labels that never touch, even under WCAG 1.4.12 text-spacing overrides.
// Name ends in `routes.test.ts` so the `core` project runs it.
import type { Page } from '@playwright/test';
import type { components } from '../src/lib/api/schema';
import { crawlerFixture, overviewFixture } from '../src/lib/features/insights/overview/fixtures';
import { body, hits, row, server } from './search-results.fixtures';
import { expect, test } from './support/test';

type Facets = components['schemas']['FacetsResponse'];
const DAY = 86_400;
const NOW = Math.floor(Date.now() / 1000);

test.use({ timezoneId: 'UTC', viewport: { width: 1366, height: 1000 } });

/** A token's colour as the page resolves it, for comparing with a computed style. */
const token = (page: Page, prop: 'background-color', name: string) =>
	page.evaluate(
		([p, t]) => {
			const probe = document.createElement('div');
			probe.style.setProperty(p!, `var(${t})`);
			document.body.append(probe);
			const value = getComputedStyle(probe).getPropertyValue(p!);
			probe.remove();
			return value;
		},
		[prop, name]
	);
const fillOf = (page: Page, id: string) =>
	page
		.getByTestId(id)
		.locator('.ins-fill')
		.evaluate((el) => getComputedStyle(el).backgroundColor);

test.describe('Insights', () => {
	test.beforeEach(({ mock }) => {
		mock.on('getInsightsOverview', overviewFixture());
		mock.on('getCrawler', crawlerFixture());
	});

	test('group and type bars use the category colours (I20)', async ({ page, go }) => {
		await go('/insights');
		await expect(page.getByTestId('insights-group-video')).toBeVisible();
		const [video, audio, other] = await Promise.all([
			token(page, 'background-color', '--data-1'),
			token(page, 'background-color', '--data-2'),
			token(page, 'background-color', '--data-other')
		]);
		expect(new Set([video, audio, other]).size).toBe(3);
		expect(await fillOf(page, 'insights-group-video')).toBe(video);
		expect(await fillOf(page, 'insights-group-audio')).toBe(audio);
		expect(await fillOf(page, 'insights-group-unclassified')).toBe(other);
		expect(await fillOf(page, 'insights-type-movie')).toBe(video);
		expect(await fillOf(page, 'insights-type-music')).toBe(audio);
		// The 407 against 409 gap is labelled (I27).
		await expect(page.getByTestId('insights-segments-excluded')).toContainText(
			'adult torrents are left out'
		);
	});

	test('losses are sorted bars, largest first, and the conversion is labelled once (I20, I26)', async ({
		page,
		go
	}) => {
		await go('/insights');
		await expect(page.getByTestId('insights-loss')).toBeVisible();
		await expect(page.getByTestId('insights-losses-bar')).toHaveCount(0);
		const widths = await page
			.getByTestId('insights-loss')
			.locator('.ins-fill')
			.evaluateAll((els) => els.map((e) => e.getBoundingClientRect().width));
		expect(widths.length).toBe(3);
		expect(widths[0]).toBeGreaterThan(widths[1]!);
		expect(widths[1]).toBeGreaterThan(widths[2]!);
		expect(widths[2]).toBeGreaterThan(0);
		await expect(page.getByTestId('insights-funnel-conversion-note')).toHaveText(
			'Each percentage is of the stage before.'
		);
		await expect(page.getByTestId('insights-funnel-stored-sub')).not.toContainText('stage');
		// Side by side, the two panels are equally high (VA-053; I26 had each at its own height).
		const heights = await page
			.getByTestId('insights-funnel-panel')
			.evaluate((el) => [...el.parentElement!.children].map((c) => c.clientHeight));
		expect(heights).toHaveLength(2);
		expect(heights[0]).toBe(heights[1]);
	});

	test('the line charts use the product font and the legend has no dangling colon (I24, P1)', async ({
		page,
		go
	}) => {
		await go('/insights');
		const chart = page.getByTestId('insights-line-new');
		await expect(chart).toHaveAttribute('data-ready', 'true');
		const fonts = await chart.evaluate((el) => {
			const plot = el.querySelector('.uplot')!;
			const sans = getComputedStyle(el).getPropertyValue('--font-sans').trim();
			const probe = document.createElement('span');
			probe.style.fontFamily = sans;
			el.append(probe);
			const want = getComputedStyle(probe).fontFamily;
			probe.remove();
			return { plot: getComputedStyle(plot).fontFamily, want };
		});
		expect(fonts.plot).toBe(fonts.want);
		// Not uPlot's own system stack: the product face leads (its fallbacks may name system-ui).
		expect(fonts.plot).toMatch(/^"?Atkinson Hyperlegible Next"?,/);
		await page.mouse.move(0, 0);
		const colons = await chart
			.locator('.u-legend th')
			.evaluateAll((els) => els.map((e) => getComputedStyle(e, '::after').content));
		expect(colons.length).toBeGreaterThan(0);
		for (const c of colons) expect(c === 'none' || c === 'normal').toBe(true);
	});
});

// Discovered with a lower edge bin over a year before twenty regular days, as in the review (I8).
const day0 = Math.floor(NOW / DAY) * DAY;
function facets(regular = 20): Facets {
	const days = Array.from({ length: regular }, (_, i) => ({
		lo: day0 - (regular - i) * DAY,
		hi: day0 - (regular - 1 - i) * DAY,
		count: 10 + (i % 5) * 7,
		backfill: false
	}));
	return {
		backfill_before: null,
		buckets: { seeders: null, trackers: null },
		canonical: '',
		facets: {},
		histograms: {
			discovered: {
				approx: false,
				missing: 0,
				unit: 'day',
				bins: [
					{ lo: day0 - 400 * DAY + 5 * 3600, hi: day0 - regular * DAY, count: 12, backfill: false },
					...days
				]
			}
		},
		sample_rate: null,
		sampled: false,
		source_names: {},
		stopped: false,
		took_ms: 1,
		total: 500,
		total_approx: false,
		unavailable: ['seeders', 'trackers']
	};
}

/** The drawn edge labels' boxes, left to right. */
const labelBoxes = (page: Page) =>
	page.getByTestId('facet-discovered-histogram-edge').evaluateAll((els) =>
		els
			.map((e) => e.getBoundingClientRect())
			.map((r) => ({ left: r.left, right: r.right }))
			.sort((a, b) => a.left - b.left)
	);

async function discovered(page: Page, go: (path: string) => Promise<unknown>) {
	await go('/search?q=lantern');
	await expect(row(page, 1)).toBeVisible();
	const hist = page.getByTestId('facet-discovered-histogram');
	await expect(hist).toBeVisible();
	return hist;
}

test.describe('the Discovered histogram', () => {
	test.beforeEach(({ mock }) => {
		server(mock, () => body(hits(3)));
		mock.on('facetsPost', () => facets());
	});

	test('draws the lower edge bin apart as "Earlier" (I8)', async ({ page, go }) => {
		await discovered(page, go);
		// Apart: a wider gap between its bar and the first regular one than between regular bars.
		const bars = await page.getByTestId('facet-discovered-histogram-bin').evaluateAll((els) =>
			els.slice(0, 3).map((e) => {
				const r = e.firstElementChild!.getBoundingClientRect();
				return { left: r.left, right: r.right };
			})
		);
		const leadGap = bars[1]!.left - bars[0]!.right;
		expect(leadGap).toBeGreaterThan(bars[2]!.left - bars[1]!.right + 3);
		await expect(page.getByTestId('facet-discovered-histogram-edge').first()).toHaveText('Earlier');
		await expect(page.getByTestId('facet-discovered-histogram-bin').first()).toHaveAttribute(
			'data-lead',
			'true'
		);
		const boxes = await labelBoxes(page);
		for (let i = 1; i < boxes.length; i++) {
			expect(boxes[i]!.left, `label ${i} overlaps the one before`).toBeGreaterThanOrEqual(
				boxes[i - 1]!.right
			);
		}
	});

	test('every bin keeps one width, the lead bin too, with narrow bins (I8)', async ({
		page,
		go,
		mock
	}) => {
		// 60 days in the rail: bins a few pixels wide, narrower than the lead bin's 8 px gap.
		mock.on('facetsPost', () => facets(60));
		await discovered(page, go);
		const bins = page.getByTestId('facet-discovered-histogram-bin');
		await expect(bins).toHaveCount(61);
		const widths = await bins.evaluateAll((els) => els.map((e) => e.getBoundingClientRect().width));
		for (const w of widths) expect(Math.abs(w - widths[1]!)).toBeLessThan(0.5);
		// The lead bar still shows: the gap never takes more than half of it.
		const lead = await bins
			.first()
			.evaluate((e) => e.firstElementChild!.getBoundingClientRect().width);
		expect(lead).toBeGreaterThan(0);
	});

	test('edge labels never touch under text-spacing overrides (L5, WCAG 1.4.12)', async ({
		page,
		go
	}) => {
		// The overrides a user style sheet or extension applies from the start.
		await page.addInitScript(() => {
			const style = document.createElement('style');
			style.textContent =
				'* { line-height: 1.5 !important; letter-spacing: 0.12em !important; word-spacing: 0.16em !important; } p { margin-bottom: 2em !important; }';
			document.documentElement.append(style);
		});
		await discovered(page, go);
		const boxes = await labelBoxes(page);
		expect(boxes.length).toBeGreaterThanOrEqual(2);
		for (let i = 1; i < boxes.length; i++) {
			expect(boxes[i]!.left, `label ${i} overlaps the one before`).toBeGreaterThanOrEqual(
				boxes[i - 1]!.right
			);
		}
	});
});
