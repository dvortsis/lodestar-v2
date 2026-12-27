// X-row-actions-room: a result row's actions load as a part of their own, just after the first rows.
// The row keeps their room from its first frame, so nothing in it moves or drops out when they come,
// or when they can't. Name ends in `routes.test.ts` so the `core` project runs it.
import type { Page } from '@playwright/test';
import { body, expect, hashOf, hits, row, server } from './search-results.fixtures';
import { chunk } from './support/chunk';
import { test } from './support/test';

const ACTIONS = 'src/lib/features/search/results/RowActions.svelte';

/** Every layout shift inside the results, from the page's start (`hadRecentInput` ones aside). */
const watchShift = (page: Page) =>
	page.addInitScript(() => {
		const w = window as unknown as { __moved: number };
		w.__moved = 0;
		new PerformanceObserver((list) => {
			for (const e of list.getEntries() as unknown as {
				value: number;
				hadRecentInput: boolean;
				sources?: { node?: Node | null }[];
			}[])
				if (
					!e.hadRecentInput &&
					(e.sources ?? []).some(({ node }) =>
						(node instanceof Element ? node : node?.parentElement)?.closest('.rr-row')
					)
				)
					w.__moved += e.value;
		}).observe({ type: 'layout-shift', buffered: true });
	});

/** Where each part of the rows is, but for what the actions themselves hold. */
const boxes = (page: Page) =>
	page.locator('.rr-row').evaluateAll((rows) =>
		rows.map((r) =>
			[r, ...r.querySelectorAll('.rr-main, .rr-main *, .rr-actions, .rr-action')].map((el) => {
				const { x, y, width, height } = el.getBoundingClientRect();
				return `${el.classList[0] ?? el.tagName} ${[x, y, width, height].map((n) => n.toFixed(2)).join(' ')}`;
			})
		)
	);
const frames = (page: Page) =>
	page.evaluate(
		() => new Promise<void>((r) => requestAnimationFrame(() => requestAnimationFrame(() => r())))
	);

for (const touch of [false, true])
	for (const [width, font] of [
		[320, 20],
		[700, 16],
		[1440, 16]
	] as const)
		for (const density of ['comfortable', 'compact'] as const)
			test.describe(`${width} px, ${font} px text, ${touch ? 'touch' : 'mouse'}, ${density}`, () => {
				test.use({ viewport: { width, height: 900 }, hasTouch: touch, isMobile: touch, density });

				const open = async (page: Page, go: (path: string) => Promise<void>) => {
					await watchShift(page);
					await page.addInitScript(
						(px) =>
							document.addEventListener('DOMContentLoaded', () => {
								document.documentElement.style.fontSize = `${px}px`;
							}),
						font
					);
					const gate = await chunk(page, ACTIONS);
					gate.mode = 'hold';
					await go('/search?q=lantern');
					await expect(row(page, 3)).toBeVisible();
					await expect.poll(() => gate.asked).toBeGreaterThan(0);
					await page.evaluate(() => document.fonts.ready.then(() => undefined));
					await expect(page.locator('.rr-discovered').first()).toBeAttached();
					await frames(page);
					return gate;
				};

				test('nothing in a row moves when its actions come', async ({ page, go, mock }) => {
					server(mock, () => body(hits(3)));
					const gate = await open(page, go);
					const copy = page.getByTestId(`result-${hashOf(1)}-copy`);
					await expect(copy).toHaveCount(0);
					const before = await boxes(page);
					await gate.release();
					await expect(copy).toBeAttached();
					await frames(page);
					expect(await boxes(page)).toEqual(before);
					expect(
						await page.evaluate(() => (window as unknown as { __moved: number }).__moved)
					).toBe(0);
				});

				test("the row stays as it is when they can't come", async ({ page, go, mock }) => {
					server(mock, () => body(hits(3)));
					const gate = await open(page, go);
					const before = await boxes(page);
					const failed = page.waitForEvent('requestfailed');
					gate.refuse();
					await failed;
					await frames(page);
					expect(await boxes(page)).toEqual(before);
					// Their room is there (two icons' at least), and empty: nothing to see, press or hear.
					expect((await row(page, 1).locator('.rr-actions').boundingBox())!.width).toBeGreaterThan(
						40
					);
					await expect(row(page, 1).getByRole('button', { name: /Copy|More/ })).toHaveCount(0);
				});
			});
