// X-dra-search-toolbar: the Filters button never overlaps what is below it (DR-a-02), the 320 px
// toolbar is two lines (DR-a-08), browse with nothing set has no Clear all (DR-a-09) and the
// "still growing" banner says its count is the whole index (DR-a-05). Name ends in `routes.test.ts`
// so the `core` project runs it.
import type { Page } from '@playwright/test';
import { body, expect, hits, indexState, row, server } from './search-results.fixtures';
import { test } from './support/test';

type Box = { x: number; y: number; width: number; height: number; bottom: number; right: number };
const box = async (loc: ReturnType<Page['locator']>): Promise<Box> => {
	const b = await loc.evaluate((el) => {
		const r = el.getBoundingClientRect();
		return { x: r.x, y: r.y, width: r.width, height: r.height, bottom: r.bottom, right: r.right };
	});
	return b;
};

function growing(mock: Parameters<typeof server>[0]) {
	server(mock, () => body(hits(3), { total: 3 }));
	mock.on(
		'searchIndexState',
		indexState(2208, { growing: true, growth_per_hour: 2104.5 }) as never
	);
}

async function open(page: Page, go: (p: string) => Promise<void>, path: string) {
	await go(path);
	await expect(row(page, 1)).toBeVisible({ timeout: 30_000 });
	await expect(page.getByTestId('results-cold-start')).toBeVisible();
}

for (const width of [700, 768, 900, 1000]) {
	test(`the Filters button clears the banner at ${width} px`, async ({ page, go, mock }) => {
		await page.setViewportSize({ width, height: 900 });
		growing(mock);
		await open(page, go, '/search?q=lantern');
		const filters = page.locator('#search-rail').getByRole('button', { name: 'Filters' });
		const banner = page.locator('.rp-growing');
		await expect
			.poll(async () => (await box(banner)).y - (await box(filters)).bottom, { timeout: 10_000 })
			.toBeGreaterThanOrEqual(0);
		// The controls share the button's top, not the row's middle (the row is taller than they are).
		const sort = await box(page.getByRole('combobox', { name: 'Sort' }));
		expect(Math.abs(sort.y - (await box(filters)).y)).toBeLessThanOrEqual(1);
		// The first row is below the button too.
		const first = await box(row(page, 1));
		expect(first.y).toBeGreaterThanOrEqual((await box(filters)).bottom);
	});
}

test('with no banner the rows keep the space the panel keeps without a toolbar at 768 px', async ({
	page,
	go,
	mock
}) => {
	await page.setViewportSize({ width: 768, height: 900 });
	server(mock, () => body(hits(3), { total: 3 }));
	mock.on('searchIndexState', indexState(2208, { growing: false }) as never);
	await go('/search?q=lantern');
	await expect(row(page, 1)).toBeVisible({ timeout: 30_000 });
	const filters = page.locator('#search-rail').getByRole('button', { name: 'Filters' });
	await expect(page.locator('.rp-growing')).toHaveCount(0);
	// The button's height and the 24 px gap above the first row, as without a toolbar.
	const first = await box(row(page, 1));
	expect(first.y - (await box(filters)).bottom).toBeGreaterThanOrEqual(24);
});

for (const width of [320, 360])
	test(`at ${width} px the toolbar is two lines: controls, then the count with More at its end`, async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width, height: 900 });
		growing(mock);
		await open(page, go, '/search?q=lantern');
		const filters = await box(
			page.locator('#search-rail').getByRole('button', { name: 'Filters' })
		);
		const sort = await box(page.getByRole('combobox', { name: 'Sort' }));
		const view = await box(page.getByTestId('view-select'));
		const count = await box(page.getByTestId('results-count'));
		const more = await box(
			page.getByTestId('results-toolbar').getByRole('button', { name: 'More', exact: true })
		);
		// Line 1: Filters, Sort and View share it.
		for (const b of [sort, view])
			expect(Math.abs(b.y + b.height / 2 - (filters.y + filters.height / 2))).toBeLessThan(2);
		expect(filters.height).toBe(sort.height);
		expect(view.right).toBeGreaterThanOrEqual(width - 16 - 1);
		expect(view.right).toBeLessThanOrEqual(width - 16 + 1);
		// Line 2: the count from the left edge, More at the end of the same line, below the button.
		expect(count.x).toBeLessThanOrEqual(16 + 1);
		expect(count.y).toBeGreaterThanOrEqual(filters.bottom);
		expect(Math.abs(more.y + more.height / 2 - (count.y + count.height / 2))).toBeLessThan(10);
		expect(more.right).toBeGreaterThanOrEqual(width - 16 - 1);
		// The first result starts higher than the 387 px of three lines (365 px until Builder and Natural
		// phrasing got their row, 14 px, and the banner its gap, 8 px: X-va-search-bar-open).
		expect((await box(row(page, 1))).y).toBeLessThanOrEqual(371);
	});

test('at 320 px "Relevance" fits before its arrow beside the longest view', async ({
	page,
	go,
	mock
}) => {
	await page.setViewportSize({ width: 320, height: 900 });
	server(mock, () => body(hits(3), { total: 3 }));
	await open(page, go, '/search?q=lantern');
	await page.getByTestId('view-select').selectOption('compact');
	for (const select of [
		page.getByRole('combobox', { name: 'Sort' }),
		page.getByTestId('view-select')
	])
		await expect
			.poll(() =>
				select.evaluate((el: HTMLSelectElement) => {
					const css = getComputedStyle(el);
					const probe = document.createElement('span');
					probe.style.cssText = `position:absolute;white-space:nowrap;font:${css.font}`;
					probe.textContent = el.selectedOptions[0]!.text;
					document.body.append(probe);
					const need = probe.getBoundingClientRect().width;
					probe.remove();
					const room = el.clientWidth - parseFloat(css.paddingLeft) - parseFloat(css.paddingRight);
					return room - need;
				})
			)
			.toBeGreaterThanOrEqual(-0.5);
});

test('at 320 px a long filter chip wraps inside the page', async ({ page, go, mock }) => {
	await page.setViewportSize({ width: 320, height: 900 });
	server(mock, () => body(hits(3), { total: 3 }));
	await go(`/search?q=lantern+res%3A${'w'.repeat(60)}`);
	const strip = page.getByTestId('filter-strip');
	const remove = strip.getByRole('button', { name: /^Remove filter: / });
	await expect(remove).toBeVisible();
	const at = await box(remove);
	expect(at.right).toBeLessThanOrEqual(320 - 16);
	expect(at.width, 'the long words leave the button whole').toBe(24);
});

test('at 768 px the Filters button is as tall as the controls beside it', async ({
	page,
	go,
	mock
}) => {
	await page.setViewportSize({ width: 768, height: 900 });
	server(mock, () => body(hits(3), { total: 3 }));
	await open(page, go, '/search?q=lantern');
	const filters = await box(page.locator('#search-rail').getByRole('button', { name: 'Filters' }));
	const sort = await box(page.getByRole('combobox', { name: 'Sort' }));
	expect(filters.height).toBe(sort.height);
	expect(filters.y).toBe(sort.y);
});

test('browse with nothing set has no Clear all; a filter brings it back', async ({
	page,
	go,
	mock
}) => {
	server(mock, () => body(hits(3), { total: 3 }));
	await go('/search?browse=1');
	await expect(row(page, 1)).toBeVisible({ timeout: 30_000 });
	await expect(page.getByRole('button', { name: 'Clear all', exact: true })).toHaveCount(0);
	await expect(page.getByTestId('filter-strip')).toHaveCount(0);
	await go('/search?browse=1&q=type%3Amovie');
	await expect(page.getByRole('button', { name: 'Clear all', exact: true })).toBeVisible();
});

test('the growing banner says the count is the whole index, in words for a screen reader', async ({
	page,
	go,
	mock
}) => {
	growing(mock);
	await open(page, go, '/search?q=lantern');
	await expect(page.getByTestId('results-cold-start')).toContainText('2,208 searchable in all');
	await expect(page.getByTestId('results-growing-note')).toContainText(
		"Includes torrents a search leaves out: unverified ones, ones a filter rule hid, and Adult while it's hidden"
	);
});

// The same checks under other themes and a coarse pointer: control heights come from tokens, so
// the button, the toolbar row and the banner must still line up (DR-a-02).
for (const [name, themeId, colorMode] of [
	['riverstone dark', 'riverstone-dark', 'dark'],
	['ayu dark', 'ayu-dark', 'dark'],
	['high contrast light', 'high-contrast-light', 'light']
] as const) {
	test.describe(`the Filters button, ${name}`, () => {
		test.use({ themeId, colorMode, viewport: { width: 768, height: 900 } });
		test('clears the banner', async ({ page, go, mock }) => {
			growing(mock);
			await open(page, go, '/search?q=lantern');
			const filters = page.locator('#search-rail').getByRole('button', { name: 'Filters' });
			await expect
				.poll(
					async () => (await box(page.locator('.rp-growing'))).y - (await box(filters)).bottom,
					{
						timeout: 10_000
					}
				)
				.toBeGreaterThanOrEqual(0);
		});
	});
}

test.describe('a coarse pointer', () => {
	test.use({ hasTouch: true, isMobile: true, viewport: { width: 768, height: 900 } });
	test('the 44 px Filters button clears the banner', async ({ page, go, mock }) => {
		growing(mock);
		await open(page, go, '/search?q=lantern');
		const filters = page.locator('#search-rail').getByRole('button', { name: 'Filters' });
		expect((await box(filters)).height).toBeGreaterThanOrEqual(44);
		await expect
			.poll(async () => (await box(page.locator('.rp-growing'))).y - (await box(filters)).bottom, {
				timeout: 10_000
			})
			.toBeGreaterThanOrEqual(0);
	});
});
