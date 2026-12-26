// X-va-search-bar-open (§10.4, visual audit VA-004 and VA-012): Builder and Natural phrasing are
// under the query field from the first paint, so the results never move at the first click; and the
// results toolbar's text sizes. Name ends in `routes.test.ts` so the `core` project runs it.
import { readdirSync, readFileSync } from 'node:fs';
import type { Page } from '@playwright/test';
import { body, expect, grid, hits, server } from './search-results.fixtures';
import { pressLikeSafari } from './support/safari-press';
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

test('spaces alone are nothing for Natural phrasing to read', async ({ page, go }) => {
	await go('/search');
	await field(page).click();
	await page.keyboard.type('   ');
	await expect.poll(() => field(page).evaluate((el) => el.textContent?.length)).toBe(3);
	await expect(button(page, 'Natural phrasing')).toBeDisabled();
	await page.keyboard.type('a');
	await expect(button(page, 'Natural phrasing')).toBeEnabled();
});

/** What only one part's chunk contains. */
const PART = {
	editor: '<p data-live',
	Builder: 'assist-grow',
	'Natural phrasing': 'assist-chips',
	Syntax: 'Search syntax'
};

/** Holds, or fails, one part's chunk while it is set; `release` lets a held one go, and waits until
 * it's there. Every other script passes: the shell and the results still load theirs meanwhile. */
async function chunk(page: Page, part: keyof typeof PART) {
	const dir = new URL('../build/_app/immutable/chunks/', import.meta.url);
	const names = readdirSync(dir).filter(
		(name) => name.endsWith('.js') && readFileSync(new URL(name, dir), 'utf8').includes(PART[part])
	);
	expect(names, `the chunk with ${PART[part]}`).toHaveLength(1);
	const held: (() => void)[] = [];
	const gate = {
		mode: 'pass' as 'pass' | 'hold' | 'fail',
		asked: 0,
		release: async () => {
			gate.mode = 'pass';
			const waiting = held.splice(0);
			if (!waiting.length) return;
			const loaded = page.waitForEvent('requestfinished', (r) => r.url().endsWith(names[0]!));
			waiting.forEach((go) => go());
			await loaded;
		}
	};
	await page.route(`**/_app/immutable/chunks/${names[0]}`, async (route) => {
		if (gate.mode === 'pass') return route.fallback();
		gate.asked++;
		if (gate.mode === 'fail') return route.abort();
		await new Promise<void>((go) => held.push(go));
		return route.fallback();
	});
	return gate;
}

// Whether a second press can fetch a part that failed depends on the browser (Chromium 141 never asks
// again), so what holds everywhere is tested: the bar says so, and after a reload the press works.
for (const [name, late] of [
	['Builder', false],
	['Builder', true],
	['Natural phrasing', true],
	['Syntax', true]
] as const)
	test(`${name} that can't load says so${late ? ', the bar in use' : ''}`, async ({
		page,
		go,
		mock
	}) => {
		server(mock, () => body(hits(3)));
		const errors: string[] = [];
		page.on('pageerror', (error) => errors.push(error.message));
		// On a bare page the press needs the editor first.
		const gate = await chunk(page, late ? name : 'editor');
		await go(late ? '/search?q=lantern' : '/search');
		if (late) {
			await field(page).click();
			await assisted(page);
			await page.keyboard.press('Escape'); // the open suggestions lie over the buttons
		}
		const message = page.locator('#search-query-message');
		const opened =
			name === 'Syntax'
				? page.getByRole('dialog', { name: 'Search syntax' })
				: page.getByRole('region', {
						name: name === 'Builder' ? 'Query builder' : 'Natural phrasing preview'
					});
		gate.mode = 'fail';
		await button(page, name).click();
		await expect(message).toContainText('Reload the page');
		await expect(opened).toHaveCount(0);
		expect(errors).toEqual([]);
		await gate.release();
		await page.reload();
		await button(page, name).click();
		await expect(opened).toBeVisible();
		await expect(message).toHaveText('');
	});

test('a panel that loads slowly leaves someone typing alone', async ({ page, go, mock }) => {
	server(mock, () => body(hits(3)));
	const gate = await chunk(page, 'Natural phrasing');
	await go('/search?q=lantern');
	await field(page).click();
	await assisted(page);
	await page.keyboard.press('Escape');
	gate.mode = 'hold';
	await button(page, 'Natural phrasing').click();
	await expect.poll(() => gate.asked).toBeGreaterThan(0);
	await field(page).click();
	await page.keyboard.type(' keeper');
	await expect(field(page)).toHaveText(/keeper/);
	await gate.release();
	await expect(field(page)).toBeFocused();
	await expect(page.getByRole('region', { name: 'Natural phrasing preview' })).toHaveCount(0);
});

for (const safari of [false, true])
	test(`the button pressed last wins, whichever loads first${safari ? ', in Safari' : ''}`, async ({
		page,
		go,
		mock
	}) => {
		server(mock, () => body(hits(3)));
		const gate = await chunk(page, 'Builder');
		await go('/search?q=lantern');
		await field(page).click();
		await assisted(page);
		await page.keyboard.press('Escape');
		if (safari) await pressLikeSafari(page);
		gate.mode = 'hold';
		await button(page, 'Builder').click();
		await expect.poll(() => gate.asked).toBeGreaterThan(0);
		await button(page, 'Natural phrasing').click();
		const natural = page.getByRole('region', { name: 'Natural phrasing preview' });
		await expect(natural).toBeVisible();
		await gate.release();
		await expect(natural).toBeVisible();
		await expect(page.getByRole('region', { name: 'Query builder' })).toHaveCount(0);
	});

for (const width of [640, 768])
	test(`an error at 200% text has room to be read, ${width} px`, async ({ page, go, mock }) => {
		server(mock, () => body(hits(3)));
		await page.setViewportSize({ width, height: 800 });
		await enlarge(page, 2);
		await go('/search?q=%22lantern');
		const message = page.locator('#search-query-message');
		await expect(message).toContainText('unclosed quote');
		// Most of the bar's width, not the narrow room beside the buttons.
		const share = async () =>
			(await message.boundingBox())!.width / (await bar(page).boundingBox())!.width;
		await expect.poll(share).toBeGreaterThan(0.6);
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

for (const [what, query] of [
	[
		'long query',
		'lantern keeper res:1080p codec:x265 size:>=4000 lang:en -cam audio:flac group:foo'
	],
	['240-character word', 'lantern'.repeat(35).slice(0, 240)]
] as const)
	for (const width of [320, 768])
		test(`a ${what} stays inside the bar, ${width} px`, async ({ page, go, mock }) => {
			server(mock, () => body(hits(3)));
			await page.setViewportSize({ width, height: 800 });
			await go(`/search?q=${encodeURIComponent(query)}`);
			await expect(page.locator('#search-query-message[data-live]')).toHaveCount(1);
			await expect(field(page)).toHaveText(query);
			expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width);
			const syntax = (await button(page, 'Syntax').boundingBox())!;
			expect(syntax.x + syntax.width).toBeLessThanOrEqual(width);
		});

for (const [name, role, title] of [
	['Builder', 'region', 'Query builder'],
	['Natural phrasing', 'region', 'Natural phrasing preview'],
	['Syntax', 'dialog', 'Search syntax']
] as const)
	test(`${name} opens at the first press in Safari`, async ({ page, go, mock }) => {
		server(mock, () => body(hits(3)));
		await go('/search?q=lantern');
		await expect(grid(page)).toBeVisible();
		await pressLikeSafari(page);
		await button(page, name).click();
		await expect(page.getByRole(role, { name: title })).toBeVisible();
	});

test('Escape closes the column chooser after a press in Safari', async ({ page, go, mock }) => {
	server(mock, () => body(hits(3)));
	await page.setViewportSize({ width: 1440, height: 900 });
	await go('/search?q=lantern&view=table');
	await expect(page.getByTestId('results-table')).toBeVisible();
	await pressLikeSafari(page);
	await page.getByTestId('table-columns').click();
	const chooser = page.getByTestId('table-chooser');
	await chooser.getByTestId('table-col-leechers').click();
	await expect(page.getByTestId('table-th-leechers')).toBeVisible();
	await page.keyboard.press('Escape');
	await expect(chooser).toHaveCount(0);
});

test("Enter says so when the editor can't load, and searches after a reload", async ({
	page,
	go,
	mock
}) => {
	server(mock, () => body(hits(3)));
	const gate = await chunk(page, 'editor');
	await go('/search');
	gate.mode = 'fail';
	await field(page).click();
	await page.keyboard.type('lantern');
	const asked = gate.asked;
	await page.keyboard.press('Enter');
	await expect(page.locator('#search-query-message')).toContainText('Reload the page');
	expect(asked).toBeGreaterThan(0);
	await gate.release();
	await page.reload();
	await field(page).click();
	await page.keyboard.type('lantern');
	await page.keyboard.press('Enter');
	await expect(page).toHaveURL(/[?&]q=lantern/);
	await expect(grid(page)).toBeVisible();
});

for (const width of [320, 768, 1366, 2560])
	test(`Builder starts where the field's text does, ${width} px`, async ({ page, go, mock }) => {
		server(mock, () => body(hits(3)));
		await page.setViewportSize({ width, height: 800 });
		await go('/search?q=lantern');
		await expect(page.locator('#search-query-message[data-live]')).toHaveCount(1);
		/** The left edge of an element's own text. */
		const left = (el: Element) => {
			const range = document.createRange();
			range.selectNodeContents(el);
			return range.getBoundingClientRect().left;
		};
		expect(await button(page, 'Builder').evaluate(left)).toBeCloseTo(
			await field(page).evaluate(left),
			0
		);
	});

test("a part that couldn't load is no longer said after a search", async ({ page, go, mock }) => {
	server(mock, () => body(hits(3)));
	const gate = await chunk(page, 'Builder');
	await go('/search?q=lantern');
	await field(page).click();
	await assisted(page);
	await page.keyboard.press('Escape');
	const message = page.locator('#search-query-message');
	gate.mode = 'fail';
	await button(page, 'Builder').click();
	await expect(message).toContainText('Reload the page');
	await gate.release();
	await field(page).click();
	await page.keyboard.press('End');
	await page.keyboard.type(' keeper');
	await page.keyboard.press('Enter');
	await expect(page).toHaveURL(/[?&]q=lantern\+keeper/);
	await expect(message).toHaveText('');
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
