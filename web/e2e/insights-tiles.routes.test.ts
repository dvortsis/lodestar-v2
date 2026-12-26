// The row of five tiles that Insights starts with, and Health beside Pause (X-va-insights-phone-b,
// §10.9.1). Name ends in `routes.test.ts` so the `core` project runs it.
import type { Page } from '@playwright/test';
import {
	COMPARE_KPI,
	crawlerFixture,
	IMPORT_ANNOTATIONS,
	overviewFixture
} from '../src/lib/features/insights/overview/fixtures';
import { expectNoA11yViolations } from './a11y';
import type { OpenApiMock } from './mock/openapi-mock';
import { expect as base, test } from './support/test';
import { enlarge, enlargeRoot } from './support/text-size';

const expect = base.configure({ timeout: 10_000 });
test.use({ timezoneId: 'UTC' });

const plain = overviewFixture();
/** Every line a tile can have. */
const full = overviewFixture({
	annotations: IMPORT_ANNOTATIONS,
	stages: { ...plain.stages, serve: 8642 },
	serve: { ...plain.serve, searches: 8642 },
	kpi: { ...plain.kpi, ...COMPARE_KPI, new_searchable_imported: 250_000 }
});
function serve(mock: OpenApiMock, overview = full) {
	mock.on('getInsightsOverview', overview);
	mock.on('getCrawler', crawlerFixture());
}
const speak = (page: Page, language: string) =>
	page.addInitScript(
		(language) => localStorage.setItem('lodestar.region', JSON.stringify({ language })),
		language
	);
const tiles = (page: Page) => page.getByTestId('insights-tiles').getByRole('link');
const sideways = (page: Page) =>
	page.evaluate(() => document.documentElement.scrollWidth - innerWidth);

for (const language of ['en', 'zh'])
	for (const size of ['usual', 'text', 'root'] as const)
		for (const [width, columns] of [
			[320, 2],
			[390, 2],
			[768, 3],
			[1440, 5]
		] as const)
			test(`the tiles hold all they show, ${width} px, ${language}, ${size} size`, async ({
				page,
				mock,
				go
			}) => {
				await page.setViewportSize({ width, height: 900 });
				await speak(page, language);
				if (size === 'text') await enlarge(page, 2);
				serve(mock);
				await go('/insights?range=7d&compare=1');
				if (size === 'root') await enlargeRoot(page, 2);
				await expect(tiles(page)).toHaveCount(5);
				await expect(page.getByTestId('insights-kpi-new-imported')).toBeVisible();
				await page.evaluate(() => document.fonts.ready.then(() => undefined));
				const out = await tiles(page).evaluateAll((all) =>
					all.flatMap((tile) => {
						const box = tile.getBoundingClientRect();
						return [...tile.children]
							.filter((c) => !c.classList.contains('sr-only'))
							.filter((c) => {
								const r = document.createRange();
								r.selectNodeContents(c);
								const at = r.getBoundingClientRect();
								return at.right > box.right || at.bottom > box.bottom || at.left < box.left;
							})
							.map((c) => c.textContent);
					})
				);
				expect(out).toEqual([]);
				expect(await sideways(page)).toBeLessThanOrEqual(0);
				if (size !== 'usual') return;
				const tops = await tiles(page).evaluateAll((all) =>
					all.map((t) => Math.round(t.getBoundingClientRect().top))
				);
				expect(tops.filter((t) => t === tops[0])).toHaveLength(columns);
			});

for (const colorMode of ['light', 'dark'] as const)
	test.describe(`a tile is a link, ${colorMode}`, () => {
		test.use({ themeId: `riverstone-${colorMode}`, colorMode });
		test('by its name, under the pointer and with the keyboard', async ({ page, mock, go }) => {
			await page.setViewportSize({ width: 1440, height: 900 });
			serve(mock);
			await go('/insights?range=7d&compare=1');
			const discover = page.getByRole('link', {
				name: /^Discover.*91,234.*Unique keys harvested.*Go to Where torrents are lost$/
			});
			const name = discover.locator('.ins-stage-name');
			await expect(name).toHaveCSS('text-decoration-line', 'none');
			await discover.hover();
			await expect(name).toHaveCSS('text-decoration-line', 'underline');
			await expectNoA11yViolations(page, { include: ['#insights-status'] });
			await page.getByTestId('insights-pause').focus();
			for (
				let i = 0;
				i < 9 && !(await discover.evaluate((el) => el === document.activeElement));
				i++
			)
				await page.keyboard.press('Tab');
			await expect(discover).toBeFocused();
			await expect(discover).toHaveCSS('outline-style', 'solid');
			await page.keyboard.press('Enter');
			await expect(page.locator('#insights-funnel-heading')).toBeFocused();
		});
	});

for (const [stage, section] of [
	['discover', 'funnel'],
	['fetch', 'funnel'],
	['understand', 'segments'],
	['index', 'movement'],
	['serve', 'serve']
])
	test(`${stage} goes to ${section}`, async ({ page, mock, go }) => {
		serve(mock);
		await go('/insights');
		await page.getByTestId(`insights-stage-${stage}`).click();
		await expect(page.locator(`#insights-${section}-heading`)).toBeFocused();
		await expect(page.locator(`#insights-${section}-heading`)).toBeInViewport();
	});

test('a changed share is in points, and grouped digits stay grouped in Chinese', async ({
	page,
	mock,
	go
}) => {
	await speak(page, 'zh');
	serve(mock);
	await go('/insights?range=7d&compare=1');
	await expect(page.getByTestId('insights-kpi-yield-delta')).toHaveText(
		/^\s*−3\.2\s*百分点，较上一周期$/
	);
	await expect(page.getByTestId('insights-kpi-new-value')).toHaveText('7,891');
	await expect(page.getByTestId('insights-kpi-new-delta')).toContainText('+1,234');
});

for (const language of ['en', 'zh'])
	for (const width of [320, 1024, 1440])
		test(`Health stands beside Pause with its longest reason, ${width} px, ${language}`, async ({
			page,
			mock,
			go
		}) => {
			await page.setViewportSize({ width, height: 900 });
			await speak(page, language);
			serve(
				mock,
				overviewFixture({
					kpi: { ...plain.kpi, health: { state: 'degraded', reason: 'writer_stalled' } }
				})
			);
			await go('/insights');
			const health = page.getByTestId('insights-health');
			await expect(page.getByTestId('insights-health-reason')).toBeVisible();
			await page.evaluate(() => document.fonts.ready.then(() => undefined));
			const at = (await health.boundingBox())!;
			expect(at.x + at.width).toBeLessThanOrEqual(width);
			expect(await sideways(page)).toBeLessThanOrEqual(0);
			if (width < 1024) return; // Pause is in the row that stays, Health under it
			const pause = (await page.getByTestId('insights-pause').boundingBox())!;
			expect(at.x - pause.x - pause.width).toBeLessThanOrEqual(16);
			expect(at.height, 'on one line').toBeLessThanOrEqual(pause.height);
			expect(Math.abs(at.y + at.height / 2 - pause.y - pause.height / 2)).toBeLessThanOrEqual(1);
		});

test('Health and the button agree as soon as either says paused', async ({ page, mock, go }) => {
	await page.setViewportSize({ width: 1440, height: 900 });
	let paused = false;
	let release!: () => void;
	let late: Promise<void> | undefined;
	// The overview's answer is held back after each press, and still says what was so before it.
	const hold = () => (late = new Promise<void>((r) => (release = r)));
	mock.on('getCrawler', () => ({
		status: 200,
		body: crawlerFixture({ paused, state: paused ? 'paused' : 'running' })
	}));
	mock.on('getInsightsOverview', async () => {
		const health = paused
			? { state: 'paused' as const, reason: 'paused' }
			: { state: 'running' as const, reason: null };
		await late;
		return { status: 200, body: overviewFixture({ kpi: { ...plain.kpi, health } }) };
	});
	for (const [id, now] of [
		['pauseCrawler', true],
		['resumeCrawler', false]
	] as const)
		mock.on(id, () => {
			paused = now;
			return {
				status: 200,
				body: crawlerFixture({ paused, state: paused ? 'paused' : 'running' })
			};
		});
	await go('/insights');
	const state = page.getByTestId('insights-health-state');
	await expect(state).toHaveText('Running');
	hold();
	await page.getByTestId('insights-pause').click();
	await expect(page.getByTestId('insights-resume')).toBeVisible();
	expect(await state.textContent()).toBe('Paused');
	release();
	await expect(page.getByTestId('insights-resume')).toBeEnabled();
	hold();
	await page.getByTestId('insights-resume').click();
	await expect(page.getByTestId('insights-pause')).toBeVisible();
	expect(await state.textContent()).toBe('Running');
	release();
});
