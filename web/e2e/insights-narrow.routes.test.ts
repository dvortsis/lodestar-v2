// Insights on narrow screens and its line charts (X-va-insights-phone; VA-017 to 021, 023, 053, 054).
import type { Page } from '@playwright/test';
import {
	crawlerFixture,
	NOW,
	overviewFixture
} from '../src/lib/features/insights/overview/fixtures';
import { discoverFixture } from '../src/lib/features/insights/stages/fixtures';
import { expectNoA11yViolations } from './a11y';
import type { OpenApiMock } from './mock/openapi-mock';
import { expect as base, test } from './support/test';
import { enlarge, enlargeRoot } from './support/text-size';

const expect = base.configure({ timeout: 10_000 });
const HOUR = 3600;
test.use({ timezoneId: 'UTC' });

/** Seven days by the hour; the last is still running, with next to nothing in it. */
const trend = (last: number, back = 0) =>
	Array.from({ length: 168 }, (_, i) => ({
		at: NOW - (167 - i) * HOUR - back,
		searchable: i === 167 ? last : 300,
		harvested: i === 167 ? last : 900,
		searchable_imported: 0
	}));
function serve(mock: OpenApiMock, over = {}) {
	mock.on(
		'getInsightsOverview',
		overviewFixture({ trend: trend(2), updated_at: NOW + 600, exceptions: [], ...over })
	);
	mock.on('getCrawler', crawlerFixture());
}
const top = (page: Page) => page.getByTestId('insights-bar-top');
const chart = (page: Page) => page.getByTestId('insights-line-new');
const drawn = (page: Page) => expect(chart(page)).toHaveAttribute('data-ready', 'true');
/** Brings the first chart to the middle of the window. */
const toChart = async (page: Page) => {
	await drawn(page);
	await chart(page).evaluate((el) => scrollBy(0, el.getBoundingClientRect().top - innerHeight / 3));
};

for (const [name, touch] of [
	['mouse', false],
	['touch', true]
] as const) {
	test.describe(`the sticky row, ${name}`, () => {
		test.use({ hasTouch: touch, isMobile: touch });
		for (const language of ['en', 'zh']) {
			for (const width of [320, 360, 390, 560, 768]) {
				test(`one row with the range and Pause, ${width} px, ${language}`, async ({
					page,
					mock,
					go
				}) => {
					await page.setViewportSize({ width, height: 800 });
					await page.addInitScript(
						(language) => localStorage.setItem('lodestar.region', JSON.stringify({ language })),
						language
					);
					serve(mock);
					await go('/insights');
					await expect(page.locator('html')).toHaveAttribute('lang', language);
					await toChart(page);
					await page.evaluate(() => document.fonts.ready.then(() => undefined));
					const pause = top(page).getByTestId('insights-pause');
					await expect(pause).toHaveAccessibleName(
						language === 'en' ? 'Pause crawler' : '暂停爬取'
					);
					await expect(pause).toBeInViewport({ ratio: 1 });
					const at = await top(page).evaluate((row) => {
						const box = (el: Element) => el.getBoundingClientRect();
						const range = row.querySelector('[role="radiogroup"]')!;
						const radios = [...range.querySelectorAll('[role="radio"]')].map(box);
						const button = box(row.querySelector(':scope > button')!);
						return {
							y: box(row).top,
							high: box(row).height,
							lines: new Set(radios.map((r) => `${r.top} ${r.height}`)).size,
							apart: button.left - box(range).right,
							inside: box(row).right - button.right,
							small: Math.min(button.width, button.height),
							wide: document.documentElement.scrollWidth - innerWidth
						};
					});
					expect(at.y).toBe(0);
					expect(at.high).toBeLessThanOrEqual(68);
					expect(at.lines).toBe(1);
					expect(at.apart).toBeGreaterThanOrEqual(8);
					expect(at.inside).toBeGreaterThan(0);
					expect(at.small).toBeGreaterThanOrEqual(44);
					expect(at.wide).toBeLessThanOrEqual(0);
					// What a stray tap could change has scrolled away.
					await expect(page.getByTestId('insights-intensity')).not.toBeInViewport();
					await expect(page.getByTestId('insights-compare')).not.toBeInViewport();
				});
			}
		}
	});
}

for (const [how, name] of [
	['text', 'text twice the size'],
	['root', 'a default font twice the size']
] as const) {
	for (const language of ['en', 'zh']) {
		for (const width of [320, 390]) {
			test(`${name}: the range wraps, Pause stays, nothing goes past the page, ${width} px, ${language}`, async ({
				page,
				mock,
				go
			}) => {
				await page.setViewportSize({ width, height: 844 });
				await page.addInitScript(
					(language) => localStorage.setItem('lodestar.region', JSON.stringify({ language })),
					language
				);
				if (how === 'text') await enlarge(page, 2);
				serve(mock);
				mock.on('getInsightsDiscover', discoverFixture());
				for (const path of ['/insights', '/insights/discover']) {
					await go(path);
					if (how === 'root') await enlargeRoot(page, 2);
					await expect(page.locator('[data-ready="true"]').first()).toBeVisible();
					// Everything is there to be measured, the last to load included.
					for (const id of path === '/insights'
						? ['insights-annotations', 'insights-cohorts-panel', 'insights-by-source-panel']
						: ['insights-stage-more-na'])
						await expect(page.getByTestId(id)).toBeVisible();
					await page.evaluate(() => scrollTo(0, 1200));
					for (const one of await page.locator('.ins-bar-top button').all())
						await expect(one).toBeInViewport({ ratio: 1 });
					expect(
						await page.evaluate(() => document.documentElement.scrollWidth - innerWidth)
					).toBeLessThanOrEqual(0);
					// A value goes under its label before it leaves its card.
					const past = await page.locator('.ins-item-row').evaluateAll((rows) =>
						rows
							.filter((row) => {
								const end = row.getBoundingClientRect().right + 1;
								return [...row.children].some((c) => c.getBoundingClientRect().right > end);
							})
							.map((row) => row.textContent)
					);
					expect(past).toEqual([]);
				}
			});
		}
	}
}

test('a Pause that fails says so where it was pressed', async ({ page, mock, go }) => {
	await page.setViewportSize({ width: 390, height: 800 });
	serve(mock);
	mock.error('pauseCrawler', 500, 'internal', 'boom');
	await go('/insights');
	await toChart(page);
	await page.getByTestId('insights-pause').click();
	await expect(page.getByTestId('insights-crawler-error')).toHaveCount(1);
	await expect(page.getByTestId('insights-crawler-error')).toBeInViewport({ ratio: 1 });
	await expect(page.getByTestId('insights-pause')).toBeInViewport({ ratio: 1 });
});

test('the keyboard goes from the range to Pause, then to what scrolls away', async ({
	page,
	mock,
	go
}) => {
	await page.setViewportSize({ width: 390, height: 800 });
	serve(mock);
	await go('/insights');
	const pause = page.getByTestId('insights-pause');
	await expect(pause).toBeVisible();
	await page.getByRole('radio', { name: '7 d' }).focus();
	for (const next of [
		pause,
		page.getByTestId('insights-compare'),
		page.getByRole('radio', { name: 'Balanced' })
	]) {
		await page.keyboard.press('Tab');
		await expect(next).toBeFocused();
	}
});

test('from 1024 px the whole bar stays, with one Pause in it', async ({ page, mock, go }) => {
	await page.setViewportSize({ width: 1024, height: 800 });
	serve(mock);
	await go('/insights');
	await toChart(page);
	await expect(page.getByTestId('insights-pause')).toHaveCount(1);
	for (const id of ['insights-pause', 'insights-compare'])
		await expect(page.getByTestId(id)).toBeInViewport({ ratio: 1 });
	await expect(page.getByRole('radio', { name: 'Aggressive' })).toBeInViewport({ ratio: 1 });
});

for (const [path, width] of [
	['/insights', 390],
	['/insights/discover', 390],
	['/insights', 1440],
	['/insights/discover', 1440]
] as const) {
	test(`what takes focus isn't under what stays, ${path}, ${width} px`, async ({
		page,
		mock,
		go
	}) => {
		await page.setViewportSize({ width, height: 800 });
		serve(mock);
		mock.on('getInsightsDiscover', discoverFixture());
		await go(path);
		const link = page.locator('main a[download]').first();
		await expect(link).toBeVisible();
		// In the window, but behind the row: the browser alone would leave it there.
		await link.evaluate((el) => scrollBy(0, el.getBoundingClientRect().top - 10));
		await link.focus();
		await expect
			.poll(() =>
				page.evaluate(
					(stays) => {
						const row = document.querySelector(stays)!.getBoundingClientRect();
						return document.activeElement!.getBoundingClientRect().top - row.bottom;
					},
					width < 1024 ? '.ins-bar-top' : '.ins-bar'
				)
			)
			.toBeGreaterThanOrEqual(0);
	});
}

test('at 390 px the tiles are two to a row and the chart is mostly plot', async ({
	page,
	mock,
	go
}) => {
	await page.setViewportSize({ width: 390, height: 800 });
	serve(mock);
	await go('/insights');
	await drawn(page);
	const tiles = await page
		.getByTestId('insights-strip')
		.locator('li')
		.evaluateAll((els) => els.map((e) => Math.round(e.getBoundingClientRect().top)));
	expect(tiles[0]).toBe(tiles[1]);
	expect(tiles[2]).toBe(tiles[3]);
	expect(new Set(tiles).size).toBe(3);
	const share = await chart(page).evaluate(
		(el) => el.querySelector('.u-over')!.clientWidth / el.clientWidth
	);
	expect(share).toBeGreaterThan(0.7); // it was 0.52
});

for (const width of [390, 1440]) {
	test(`the period still running is never drawn as a fall, ${width} px`, async ({
		page,
		mock,
		go
	}) => {
		await page.setViewportSize({ width, height: 900 });
		serve(mock);
		await go('/insights');
		await toChart(page);
		await page.evaluate(() => document.fonts.ready.then(() => undefined));
		/** Canvas rows holding the line's colour in the plot's last 12 px: at the level line, and under it. */
		const ends = () =>
			chart(page).evaluate((el) => {
				const canvas = el.querySelector('canvas')!;
				const probe = document.createElement('i');
				probe.style.color = 'var(--data-1)';
				el.append(probe);
				const [r, g, b] = getComputedStyle(probe)
					.color.match(/[\d.]+/g)!
					.map(Number);
				probe.remove();
				const from = canvas.getBoundingClientRect();
				const plot = el.querySelector('.u-over')!.getBoundingClientRect();
				const k = canvas.width / from.width;
				const x = Math.round((plot.right - from.left - 12) * k);
				const wide = Math.round(12 * k);
				const rows = (top: number, bottom: number) => {
					const y = Math.round((top - from.top) * k);
					const high = Math.round((bottom - top) * k);
					const px = canvas.getContext('2d')!.getImageData(x, y, wide, high).data;
					let n = 0;
					for (let row = 0; row < high; row++)
						for (let i = 4 * row * wide; i < 4 * (row + 1) * wide; i += 4)
							if (Math.hypot(px[i]! - r!, px[i + 1]! - g!, px[i + 2]! - b!) < 30) {
								n++;
								break;
							}
					return n;
				};
				// 300 of an axis that ends at 330; the ring and its words are in the last 45 px.
				const line = plot.top + plot.height * (1 - 300 / 330);
				return { line: rows(line - 4, line + 4), under: rows(line + 5, plot.bottom - 45) };
			});
		await expect.poll(async () => (await ends()).line).toBeGreaterThan(0);
		expect((await ends()).under).toBe(0);

		const card = page.getByTestId('insights-chart-new');
		await expect(card.getByTestId('insights-chart-new-summary')).toContainText(
			'The latest hour is still running.'
		);
		await expect(chart(page)).toHaveAccessibleName(/The latest hour is still running\.$/);
		await card.getByTestId('insights-chart-new-toggle').click();
		const rows = page.getByTestId('insights-chart-new-table').locator('tbody tr');
		await expect(rows.last()).toContainText('(so far)');
		await expect(rows.filter({ hasText: 'so far' })).toHaveCount(1);
	});
}

test('a range that has ended says nothing about "so far"', async ({ page, mock, go }) => {
	serve(mock, { updated_at: NOW + 2 * HOUR });
	await go('/insights');
	await drawn(page);
	await expect(page.getByTestId('insights-chart-new-summary')).not.toContainText('still running');
	await expect(page.getByTestId('insights-chart-new-table')).not.toContainText('so far');
});

test('forced colours keep the legend’s keys to the drawn lines', async ({ page, mock, go }) => {
	await page.emulateMedia({ forcedColors: 'active' });
	serve(mock);
	await go('/insights');
	await drawn(page);
	const key = chart(page).locator('.u-series:not(:first-child) .u-marker').first();
	expect(await key.evaluate((el) => getComputedStyle(el).backgroundColor)).toBe(
		await key.evaluate((el) => {
			const probe = document.createElement('i');
			probe.style.cssText = 'forced-color-adjust: none; background: var(--data-1)';
			el.after(probe);
			const colour = getComputedStyle(probe).backgroundColor;
			probe.remove();
			return colour;
		})
	);
});

test('cards in a stack are 12 px apart, and a pair is equally high', async ({ page, mock, go }) => {
	await page.setViewportSize({ width: 1366, height: 900 });
	serve(mock);
	await go('/insights');
	for (const [pair, below] of [
		['insights-funnel-panel', 'insights-cohorts-panel'],
		['insights-by-group-panel', 'insights-by-source-panel']
	] as const) {
		await expect(page.getByTestId(below)).toBeVisible();
		const at = await page.getByTestId(pair).evaluate((el, below) => {
			const all = [...el.parentElement!.children].map((c) => c.getBoundingClientRect());
			const next = document.querySelector(`[data-testid="${below}"]`)!.getBoundingClientRect();
			return { high: all.map((r) => r.height), gap: next.top - all[0]!.bottom };
		}, below);
		expect(at.high[0]).toBe(at.high[1]);
		expect(Math.round(at.gap)).toBe(12);
	}
});

for (const mode of ['light', 'dark'] as const) {
	test.describe(`axe, Riverstone ${mode}`, () => {
		test.use({ themeId: `riverstone-${mode}`, colorMode: mode });
		for (const width of [320, 768]) {
			test(`the bar, the tiles and a comparison, ${width} px`, async ({ page, mock, go }) => {
				await page.setViewportSize({ width, height: 800 });
				serve(mock, { previous: { trend: trend(280, 168 * HOUR) } });
				await go('/insights?compare=1');
				await drawn(page);
				await expect(chart(page).locator('tr.line-previous')).toContainText('Previous period');
				await expectNoA11yViolations(page);
				await go('/insights/discover');
				await expect(page.getByTestId('insights-stage-more-na')).toBeVisible();
				await expectNoA11yViolations(page);
			});
		}
	});
}
