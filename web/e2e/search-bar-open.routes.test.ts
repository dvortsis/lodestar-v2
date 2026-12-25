// X-va-search-bar-open (§10.4, visual audit VA-004 and VA-012): Builder and Natural phrasing are
// under the query field from the first paint, so the results never move at the first click; and the
// results toolbar's text sizes. Name ends in `routes.test.ts` so the `core` project runs it.
import type { Page } from '@playwright/test';
import { body, expect, grid, hits, server } from './search-results.fixtures';
import { test } from './support/test';
import { enlarge } from './support/text-size';

const bar = (page: Page) => page.locator('[data-search-bar]');
const field = (page: Page) => page.getByRole('combobox', { name: 'Search torrents' });
const button = (page: Page, name: string) => bar(page).getByRole('button', { name, exact: true });
/** Assist has loaded: it is what used to bring the buttons, at the first focus. */
const assisted = (page: Page) => expect(field(page)).toHaveAttribute('aria-controls', /./);
const top = (page: Page) => grid(page).evaluate((el) => el.getBoundingClientRect().top + scrollY);
/** The text size, in px, of what an element's own text is drawn in. */
const size = (page: Page, selector: string) =>
	page
		.locator(selector)
		.first()
		.evaluate((el) => parseFloat(getComputedStyle(el).fontSize));

for (const touch of [false, true])
	test.describe(touch ? 'touch' : 'mouse', () => {
		test.use({ hasTouch: touch, isMobile: touch });
		for (const width of [320, 390, 768, 1366])
			test(`the first click in the bar moves nothing, ${width} px`, async ({ page, go, mock }) => {
				server(mock, () => body(hits(20)));
				await page.setViewportSize({ width, height: 800 });
				await go('/search?q=lantern');
				await expect(grid(page)).toBeVisible();
				await expect(button(page, 'Builder')).toBeVisible();
				await expect(button(page, 'Natural phrasing')).toBeEnabled();
				const [before, height] = [await top(page), (await bar(page).boundingBox())!.height];
				await field(page).click();
				await assisted(page);
				expect(await top(page)).toBe(before);
				expect((await bar(page).boundingBox())!.height).toBe(height);
				if (touch)
					expect((await button(page, 'Builder').boundingBox())!.height).toBeGreaterThanOrEqual(44);
			});
	});

test('both buttons work as the first thing pressed', async ({ page, go, mock }) => {
	server(mock, () => body(hits(3)));
	await go('/search');
	await expect(button(page, 'Natural phrasing')).toBeDisabled(); // nothing to read yet
	await button(page, 'Builder').click();
	await expect(page.getByRole('region', { name: 'Query builder' })).toBeVisible();
	await expect(button(page, 'Builder')).toHaveAttribute('aria-expanded', 'true');
	await button(page, 'Builder').click();
	await expect(page.getByRole('region', { name: 'Query builder' })).toHaveCount(0);
	await go('/search?q=lantern');
	await button(page, 'Natural phrasing').click();
	await expect(page.getByRole('region', { name: 'Natural phrasing preview' })).toBeVisible();
	await expect(button(page, 'Natural phrasing')).toHaveAttribute('aria-expanded', 'true');
});

test('an error shows whole at 320 px, on a line of its own', async ({ page, go, mock }) => {
	server(mock, () => body(hits(3)));
	await page.setViewportSize({ width: 320, height: 800 });
	await go('/search?q=%22lantern');
	const message = page.locator('#search-query-message');
	await expect(message).toContainText('unclosed quote');
	const under = async () => {
		const [text, builder] = [
			await message.boundingBox(),
			await button(page, 'Builder').boundingBox()
		];
		return text!.y - builder!.y - builder!.height;
	};
	await expect.poll(under).toBeGreaterThanOrEqual(0);
	expect(await message.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
	const text = (await message.boundingBox())!;
	expect(text.x + text.width).toBeLessThanOrEqual(320);
});

for (const text of [1, 2])
	test(`a low phone window keeps results in view, ${text * 100}% text`, async ({
		page,
		go,
		mock
	}) => {
		server(mock, () => body(hits(20)));
		await page.setViewportSize({ width: 320, height: 480 });
		if (text > 1) await enlarge(page, text);
		await go('/search?q=lantern');
		await expect(grid(page)).toBeVisible();
		await field(page).click();
		await assisted(page);
		await page.keyboard.press('Escape');
		// Down in the rows, with the bar pinned: at least one whole row is in the window under it.
		await grid(page).evaluate((el) => scrollBy(0, el.getBoundingClientRect().top + 200));
		const whole = () =>
			page.evaluate(() => {
				const under = document.querySelector('[data-search-bar]')!.getBoundingClientRect().bottom;
				return [...document.querySelectorAll('[role=grid] [role=row]')].filter((row) => {
					const r = row.getBoundingClientRect();
					return r.top >= under && r.bottom <= innerHeight;
				}).length;
			});
		await expect.poll(whole).toBeGreaterThanOrEqual(1);
	});

test('the toolbar has two text sizes, and room before the banner', async ({ page, go, mock }) => {
	server(mock, () => body(hits(20)));
	await page.setViewportSize({ width: 1366, height: 800 });
	await go('/search?q=lantern');
	await expect(page.getByTestId('results-cold-start')).toBeVisible();
	expect(await size(page, '.tb-count')).toBe(14);
	for (const part of ['.tb-group', '.tb-lbl > span', '.tb select', '.tb .btn'])
		expect(await size(page, part), part).toBe(12);
	expect((await page.locator('.tb-group').boundingBox())!.height).toBe(32);
	const gap = async () => {
		const [tb, banner] = [
			await page.locator('.tb').boundingBox(),
			await page.locator('.rp-growing').boundingBox()
		];
		return banner!.y - tb!.y - tb!.height;
	};
	await expect.poll(gap).toBe(8);
});
