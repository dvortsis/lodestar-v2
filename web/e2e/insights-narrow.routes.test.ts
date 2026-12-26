// Insights on narrow screens and its line charts (X-va-insights-phone; VA-017 to 021, 023, 053, 054).
import type { Locator, Page } from '@playwright/test';
import {
	crawlerFixture,
	NOW,
	overviewFixture
} from '../src/lib/features/insights/overview/fixtures';
import { discoverFixture, indexFixture } from '../src/lib/features/insights/stages/fixtures';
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
const top = (page: Page) => page.locator('.ins-bar-top');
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

for (const width of [320, 390]) {
	test(`a stage tile's jump stays at its section while that loads, ${width} px`, async ({
		page,
		mock,
		go
	}) => {
		await page.setViewportSize({ width, height: 900 });
		// The funnel loads only after the jump, whatever the machine's speed: a level loads when it's near
		// the window or the browser is idle, so the one is held for the funnel, and the other is off.
		await page.addInitScript(() => {
			const w = window as unknown as { release: () => void };
			const waiting: (() => void)[] = [];
			let held = true;
			w.release = () => {
				held = false;
				waiting.forEach((go) => go());
			};
			window.requestIdleCallback = () => 0;
			window.IntersectionObserver = class extends IntersectionObserver {
				constructor(seen: IntersectionObserverCallback, options?: IntersectionObserverInit) {
					super((entries, self) => {
						const go = () => seen(entries, self);
						if (held && entries.some((e) => e.target.closest('#insights-funnel'))) waiting.push(go);
						else go();
					}, options);
				}
			};
		});
		serve(mock);
		await go('/insights');
		await page.getByTestId('insights-stage-fetch').click();
		const heading = page.locator('#insights-funnel-heading');
		await expect(heading).toBeFocused();
		const below = () =>
			page.evaluate(() => {
				const row = document.querySelector('.ins-bar-top')!.getBoundingClientRect().bottom;
				return Math.round(
					document.querySelector('#insights-funnel-heading')!.getBoundingClientRect().top - row
				);
			});
		// Right under the row: the gap is 16 px, less the row's border.
		await expect.poll(below).toBe(14);
		await expect(page.getByTestId('insights-cohorts-panel')).toHaveCount(0);
		await page.evaluate(() => (window as unknown as { release: () => void }).release());
		await expect(page.getByTestId('insights-cohorts-panel')).toBeVisible();
		await expect.poll(below).toBe(14);
	});
}

for (const [how, open] of [
	['tapped', (page: Page) => page.getByRole('radio', { name: 'Custom' }).click()],
	['by the arrow keys', (page: Page) => page.keyboard.press('ArrowRight')]
] as const) {
	test(`"Custom" in the row that stays shows its form, ${how}`, async ({ page, mock, go }) => {
		await page.setViewportSize({ width: 390, height: 800 });
		serve(mock);
		await go('/insights?range=all');
		await toChart(page);
		if (how !== 'tapped') {
			await page.getByRole('radio', { name: '30 d' }).focus();
			await page.getByRole('radio', { name: 'All' }).focus();
			await page.keyboard.press('ArrowLeft');
			await page.keyboard.press('ArrowRight');
			await expect(page.getByRole('radio', { name: 'All' })).toBeFocused();
			await toChart(page);
		}
		await open(page);
		const from = page.getByTestId('insights-custom-from');
		await expect(from).toBeInViewport({ ratio: 1 });
		// A tap goes into the form. The arrows may only be passing "Custom": they keep their place.
		await expect(
			how === 'tapped' ? from : page.getByRole('radio', { name: 'Custom' })
		).toBeFocused();
		const [form, row] = [(await from.boundingBox())!, (await top(page).boundingBox())!];
		expect(form.y).toBeGreaterThanOrEqual(row.y + row.height);
	});
}

for (const [name, path] of [
	['its form already open', '/insights'],
	['a custom range in use', '/insights?range=custom&from=1700000000&to=1700600000']
] as const) {
	test(`"Custom" tapped again further down goes to its form, ${name}`, async ({
		page,
		mock,
		go
	}) => {
		await page.setViewportSize({ width: 390, height: 800 });
		serve(mock);
		await go(path);
		const custom = page.getByRole('radio', { name: 'Custom' });
		const from = page.getByTestId('insights-custom-from');
		if (path === '/insights') await custom.click();
		await expect(from).toBeVisible();
		for (let time = 0; time < 2; time++) {
			await toChart(page);
			await expect(from).not.toBeInViewport();
			await custom.click();
			await expect(from).toBeFocused();
			await expect(from).toBeInViewport({ ratio: 1 });
			const [form, row] = [(await from.boundingBox())!, (await top(page).boundingBox())!];
			expect(form.y).toBeGreaterThanOrEqual(row.y + row.height);
		}
	});
}

test('the row is as high before Pause arrives', async ({ page, mock, go }) => {
	await page.setViewportSize({ width: 390, height: 800 });
	serve(mock);
	let release = () => {};
	const held = new Promise<void>((done) => (release = done));
	mock.on('getCrawler', async () => {
		await held;
		return crawlerFixture();
	});
	await go('/insights');
	await drawn(page);
	await expect(page.getByTestId('insights-pause')).toHaveCount(0);
	const before = (await top(page).boundingBox())!.height;
	release();
	await expect(page.getByTestId('insights-pause')).toBeVisible();
	expect((await top(page).boundingBox())!.height).toBe(before);
});

for (const [id, path] of [
	['insights-pause', '/insights'],
	['insights-compare', '/insights'],
	['insights-stage-compare', '/insights/discover']
] as const) {
	test(`${id} keeps focus, and the page its place, when the window crosses 1024 px`, async ({
		page,
		mock,
		go
	}) => {
		await page.setViewportSize({ width: 1180, height: 800 });
		serve(mock);
		mock.on('getInsightsDiscover', discoverFixture());
		await go(path);
		if (path === '/insights') await drawn(page);
		await page.getByTestId(id).focus();
		// A tap can leave focus here, with the reader far down the page.
		await expect
			.poll(() =>
				page.evaluate(() => {
					scrollTo(0, 1400);
					return scrollY;
				})
			)
			.toBeGreaterThan(900);
		for (const width of [820, 1180]) {
			await page.setViewportSize({ width, height: 800 });
			await expect(page.locator(`.ins-bar-top [data-testid="${id}"]`)).toHaveCount(
				(id === 'insights-pause') === width < 1024 ? 1 : 0
			);
			await expect(page.getByTestId(id)).toBeFocused();
			expect(await page.evaluate(() => scrollY)).toBeGreaterThan(700);
		}
	});
}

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

test("the bar's own controls aren't under the row once they scroll", async ({ page, mock, go }) => {
	await page.setViewportSize({ width: 390, height: 800 });
	serve(mock);
	await go('/insights?range=custom&from=1700000000&to=1700600000');
	await drawn(page);
	for (const control of [
		page.getByTestId('insights-compare'),
		page.getByTestId('insights-custom-from'),
		page.getByRole('radio', { name: 'Balanced' })
	]) {
		// In the window, but behind the row.
		await control.evaluate((el) => scrollBy(0, el.getBoundingClientRect().top - 10));
		await control.focus();
		await expect
			.poll(async () => {
				const row = (await top(page).boundingBox())!;
				return (await control.boundingBox())!.y - row.y - row.height;
			})
			.toBeGreaterThanOrEqual(0);
	}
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

test.describe('the page moves only for a control the keyboard put behind the row', () => {
	const y = (page: Page) => page.evaluate(() => scrollY);
	/** Two frames: the move, if there is one, comes in the next. */
	const settled = (page: Page) =>
		page.evaluate(
			() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))
		);
	/** Scrolls `el`'s top to `by` px under the row's end (over it, if negative). */
	const place = (page: Page, el: Locator, by: number) =>
		el.evaluate((node, gap) => {
			const row = document.querySelector('.ins-bar-top')!;
			scrollTo(0, 400);
			for (let i = 0; i < 3; i++)
				scrollBy(0, node.getBoundingClientRect().top - row.getBoundingClientRect().bottom - gap);
		}, by);

	test.beforeEach(async ({ page, mock, go }) => {
		await page.setViewportSize({ width: 390, height: 800 });
		serve(mock);
		await go('/insights?range=custom&from=1700000000&to=1700600000');
		await drawn(page);
		await expect(page.getByTestId('insights-custom-to')).toBeVisible();
	});

	test('not for a press on a date half behind it, nor for one already clear', async ({ page }) => {
		const to = page.getByTestId('insights-custom-to');
		const box = (await to.boundingBox())!;
		await place(page, to, -10);
		const pressed = await y(page);
		await to.click({ position: { x: 12, y: box.height - 6 } });
		await expect(to).toBeFocused();
		await settled(page);
		expect(await y(page)).toBe(pressed);

		await to.blur();
		await place(page, to, 2);
		const clear = await y(page);
		await to.focus();
		await settled(page);
		expect(await y(page)).toBe(clear);

		// The same date, behind the row and by the keyboard: it moves.
		await to.blur();
		await place(page, to, -10);
		await to.focus();
		await expect.poll(() => y(page)).toBeLessThan(clear);
	});

	test('not for what is taller than the room', async ({ page }) => {
		const link = page.locator('main a[download]').first();
		await link.evaluate((el) => {
			el.style.display = 'block';
			el.style.height = '900px';
		});
		await place(page, link, -10);
		const before = await y(page);
		// The browser's own scroll set aside: this is about the page's.
		await link.evaluate((el) => el.focus({ preventScroll: true }));
		await settled(page);
		expect(await y(page)).toBe(before);
	});

	test('not for what is in the row or the bar', async ({ page }) => {
		for (const [width, id] of [
			[390, 'insights-pause'],
			[1440, 'insights-pause'],
			[1440, 'insights-compare']
		] as const) {
			await page.setViewportSize({ width, height: 800 });
			await toChart(page);
			const before = await y(page);
			expect(before).toBeGreaterThan(100);
			await page.getByTestId(id).focus();
			await settled(page);
			expect(await y(page)).toBe(before);
			await page.getByTestId(id).blur();
		}
	});

	test('not when the window crosses 1024 px', async ({ page }) => {
		const compare = page.getByTestId('insights-compare');
		await place(page, compare, -10);
		const at = await y(page);
		const cross = async (focus: boolean) => {
			await page.setViewportSize({ width: 1180, height: 800 });
			await expect(page.locator('.ins-bar-top [data-testid="insights-compare"]')).toHaveCount(1);
			await page.evaluate((top) => scrollTo(0, top), at);
			if (focus) await compare.focus();
			await page.setViewportSize({ width: 390, height: 800 });
			await expect(page.locator('.ins-bar-top [data-testid="insights-compare"]')).toHaveCount(0);
			if (focus) await expect(compare).toBeFocused();
			await settled(page);
			return y(page);
		};
		const without = await cross(false);
		// The browser keeps what's on screen in place as the controls are drawn anew, and may land a few
		// pixels apart with a control focused. The page's own move would be 26 px.
		expect(Math.abs((await cross(true)) - without)).toBeLessThanOrEqual(8);
	});
});

test('the page stops listening when Insights goes', async ({ page, mock, go }) => {
	await page.addInitScript(() => {
		const signals: AbortSignal[] = [];
		Object.assign(window, { gone: () => signals.map((s) => s.aborted) });
		const add = document.addEventListener.bind(document);
		document.addEventListener = (type: string, ...rest: [never, never]) => {
			const signal = (rest[1] as AddEventListenerOptions | undefined)?.signal;
			if (type === 'focusin' && signal) signals.push(signal);
			add(type, ...rest);
		};
	});
	serve(mock);
	const gone = () => page.evaluate(() => (window as unknown as { gone: () => boolean[] }).gone());
	await go('/insights');
	await expect.poll(gone).toEqual([false]);
	await page.getByRole('link', { name: 'Alerts' }).first().click();
	await expect(page.getByTestId('insights-page')).toHaveCount(0);
	await expect.poll(gone).toEqual([true]);
});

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

test('one whole hour before the open one is a dot', async ({ page, mock, go }) => {
	await page.setViewportSize({ width: 1440, height: 900 });
	serve(mock, {
		trend: trend(60).map((p, i) => ({ ...p, searchable: i < 166 ? null : i === 166 ? 500 : 60 }))
	});
	await go('/insights');
	await toChart(page);
	// The line's colour, at the height of 500 on an axis that ends at 550, in the plot's last 12 px.
	await expect
		.poll(() =>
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
				const y = plot.top + plot.height * (1 - 500 / 550);
				const px = canvas
					.getContext('2d')!
					.getImageData(
						(plot.right - from.left - 12) * k,
						(y - 4 - from.top) * k,
						12 * k,
						8 * k
					).data;
				let n = 0;
				for (let i = 0; i < px.length; i += 4)
					if (Math.hypot(px[i]! - r!, px[i + 1]! - g!, px[i + 2]! - b!) < 30) n++;
				return n;
			})
		)
		.toBeGreaterThan(12);
});

test('stage pages: "so far" on counts, not on a reading; several series compare as dashed lines', async ({
	page,
	mock,
	go
}) => {
	const index = indexFixture({ updated_at: NOW - 600, stale: null });
	mock.on('getInsightsIndex', index);
	await go('/insights/index');
	// Searchable torrents is read at the end of each hour; new and removed ones are counted.
	const total = page.getByTestId('insights-chart-index-total');
	await expect(total).toBeVisible();
	await expect(page.getByTestId('insights-chart-index-total-summary')).not.toContainText(
		'still running'
	);
	await expect(page.getByTestId('insights-chart-index-total-table')).not.toContainText('so far');
	const counted = page.locator('[data-testid^="insights-chart-index-"][data-testid$="-summary"]', {
		hasText: 'The latest hour is still running.'
	});
	await expect(counted.first()).toBeVisible();

	const discover = discoverFixture({ updated_at: NOW - 600 });
	mock.on('getInsightsDiscover', {
		...discover,
		previous: { kpi: discover.kpi, range: discover.range, trend: discover.trend }
	});
	await go('/insights/discover?compare=1');
	const keys = (id: string) =>
		page
			.getByTestId(`insights-line-${id}`)
			.locator('tr.line-previous .u-marker')
			.evaluateAll((els) =>
				els.map((el) => {
					const css = getComputedStyle(el);
					return `${css.borderTopStyle} ${css.backgroundColor === 'rgba(0, 0, 0, 0)' ? 'line' : 'band'}`;
				})
			);
	await expect.poll(() => keys('discover-harvested')).toEqual(['dashed band']);
	await expect.poll(() => keys('discover-reported')).toEqual(Array(3).fill('dashed line'));
	await expect(page.getByTestId('insights-chart-discover-reported-table')).toContainText(
		'(so far)'
	);
});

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

test('at 320 px the updated time starts at the page’s edge, its zone beside it', async ({
	page,
	mock,
	go
}) => {
	await page.setViewportSize({ width: 320, height: 800 });
	await page.clock.setFixedTime((NOW + 600) * 1000);
	serve(mock);
	await go('/insights');
	await expect(page.locator('.ins-updated')).toHaveText(/Updated\s+just now/);
	await expect(page.getByTestId('insights-tz')).toHaveText('Times in UTC');
	const at = await page.evaluate(() => {
		const range = document.createRange();
		range.selectNodeContents(document.querySelector('.ins-updated')!);
		const time = range.getBoundingClientRect();
		const zone = document.querySelector('[data-testid="insights-tz"]')!.getBoundingClientRect();
		const edge = document.querySelector('main h1')!.getBoundingClientRect().x;
		return { start: time.x - edge, down: zone.y - time.y };
	});
	expect(Math.abs(at.start)).toBeLessThanOrEqual(1);
	expect(Math.abs(at.down)).toBeLessThanOrEqual(2);
});
