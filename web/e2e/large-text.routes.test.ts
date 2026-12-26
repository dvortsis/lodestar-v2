// X-va-large-text: every page holds at twice the text size (WCAG 1.4.4, 1.4.10). Nothing is cut off at
// the side, and the page doesn't scroll sideways, from a phone to a wide screen.
import type { Page } from '@playwright/test';
import { liveLogs, logLine } from './logs.stream';
import type { OpenApiMock } from './mock/openapi-mock';
import { ROUTES } from './support/routes';
import { SCREEN_IDS, mockAllSettings } from './support/settings-screens';
import { expect as base, test } from './support/test';
import { enlargeText } from './support/text-size';

const expect = base.configure({ timeout: 10_000 });
const WIDTHS = [320, 390, 1024, 1100, 1366, 1920];

const PAGES: {
	name: string;
	path: string;
	mock?: (mock: OpenApiMock) => void;
	before?: (page: Page) => Promise<unknown>;
	ready?: (page: Page) => Promise<void>;
}[] = [
	...ROUTES.filter((r) => !r.path.startsWith('/settings')),
	...['fetch', 'understand', 'index', 'serve'].map((s) => ({
		name: `insights-${s}`,
		path: `/insights/${s}`
	})),
	{ name: 'help', path: '/help' },
	{ name: 'help-chapter', path: '/help/torrent' },
	{ name: 'not-found', path: '/zzword' },
	{
		name: 'logs',
		path: '/logs',
		before: liveLogs,
		mock: (m) => {
			m.on('getLogHistory', {
				lines: [logLine(2), logLine(1)],
				more: false,
				next_cursor: null,
				unreadable: 0
			});
			m.on('getLogCatalog', { status: 403, body: { error: { code: 'forbidden', message: 'no' } } });
		}
	},
	{ name: 'settings', path: '/settings', mock: mockAllSettings },
	...SCREEN_IDS.map((id) => ({
		name: `settings-${id}`,
		path: `/settings/${id}`,
		mock: mockAllSettings
	}))
];

/** How far the page goes past the window and what does it, or a box that scrolls sideways by itself
 *  (a table or a code block may, and a strip of tabs: they're named, or take the focus). */
const past = (page: Page) =>
	page.evaluate(() => {
		const root = document.documentElement;
		const boxes = [...document.querySelectorAll('main *')]
			.filter(
				(e) =>
					['auto', 'scroll'].includes(getComputedStyle(e).overflowX) &&
					e.scrollWidth > e.clientWidth + 1 &&
					!e.matches('[tabindex="0"], :has(> table), pre, .dsc-tabs-box, input, textarea')
			)
			.map((e) => `box ${e.getAttribute('class')} +${e.scrollWidth - e.clientWidth}`);
		for (const b of document.querySelectorAll('main .btn'))
			if (b.clientHeight && b.scrollHeight > b.clientHeight + 1)
				boxes.push(`text past its button: ${b.textContent!.trim()}`);
		if (root.scrollWidth <= root.clientWidth) return boxes;
		const scrolls = (e: Element | null): boolean =>
			!!e &&
			e !== document.body &&
			(getComputedStyle(e).overflowX !== 'visible' || scrolls(e.parentElement));
		const wide = [...document.querySelectorAll('body *')]
			.filter(
				(e) => e.getBoundingClientRect().right > root.clientWidth + 1 && !scrolls(e.parentElement)
			)
			.map(
				(e) =>
					`${e.tagName.toLowerCase()}.${String(e.getAttribute('class')).slice(0, 60)} +${Math.round(e.getBoundingClientRect().right - root.clientWidth)} "${(e.textContent ?? '').trim().slice(0, 30)}"`
			);
		return [`${root.scrollWidth - root.clientWidth} px`, ...wide.slice(-4)];
	});

// Settings again with touch, where a button's least height is the target's.
for (const [p, touch] of [
	...PAGES.map((p) => [p, false] as const),
	...PAGES.filter((p) => p.name.startsWith('settings')).map((p) => [p, true] as const)
])
	test.describe(touch ? 'touch' : 'mouse', () => {
		test.use({ hasTouch: touch, isMobile: touch });
		test(`${p.name} holds at 200% text`, async ({ page, go, mock }) => {
			p.mock?.(mock);
			await p.before?.(page);
			await go(p.path);
			await expect(page.locator('main h1').first()).toBeAttached();
			await p.ready?.(page);
			// Loaded, and the page itself rather than its error.
			const main = page.locator('main');
			await expect(main.locator('[aria-busy="true"], [data-testid="skeleton"]')).toHaveCount(0);
			await expect(main).not.toContainText(/Loading|Couldn.t load/);
			await page.evaluate(() => document.fonts.ready);
			await enlargeText(page, 2);
			const found: Record<string, string[]> = {};
			for (const width of WIDTHS) {
				await page.setViewportSize({ width, height: 900 });
				// Polled, as the layout follows the new width in a frame or two. All widths, then the verdict.
				await expect
					.poll(() => past(page), { timeout: 2000 })
					.toEqual([])
					.catch(async () => (found[`${width} px`] = await past(page)));
			}
			expect(found).toEqual({});
		});
	});
