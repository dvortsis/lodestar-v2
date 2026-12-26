// X-va-large-text: every page holds at twice the text size (WCAG 1.4.4, 1.4.10). Nothing is cut off at
// the side, and the page doesn't scroll sideways, from a phone to a wide screen.
import type { Page } from '@playwright/test';
import { liveLogs, logLine } from './logs.stream';
import { isBareRoute } from '../src/lib/shell/chrome';
import type { OpenApiMock } from './mock/openapi-mock';
import { liveEvents } from './support/events-server';
import { ROUTES } from './support/routes';
import { SCREEN_IDS, mockAllSettings } from './support/settings-screens';
import { expect as base, test } from './support/test';
import { enlarge } from './support/text-size';

const expect = base.configure({ timeout: 10_000 });
const WIDTHS = [320, 390, 1024, 1100, 1366, 1920];

/** What each page shows once its own answers are in: nothing here is on a page still loading. */
const SHOWS: Record<string, string[]> = {
	search: ['Start typing'],
	discover: ['12 seeders'],
	alerts: ['No alerts yet'],
	'alert-detail': ['No matches yet'],
	insights: ['Searches, latency and alerts.'],
	'insights-stage': ['Rediscovered'],
	'insights-fetch': ['Fetched encrypted (MSE)'],
	'insights-understand': ['Junk score'],
	'insights-index': ['Rebuild'],
	'insights-serve': ['Top queries with no results'],
	compare: ['Only in B'],
	login: ['Enter the admin password'],
	setup: ['Read the full Legal Notice'],
	welcome: ['Other nodes see you as'],
	torrent: ['Similar payloads'],
	help: ["Something's wrong?"],
	'help-chapter': ['Read the full guide'],
	'not-found': ['Go to Search'],
	logs: ['message 2'],
	settings: ['Workers offline: 1', 'Errors to the Windows Event Log'],
	'settings-about': ['Copy version info', 'Data formats'],
	'settings-appearance': ['LODESTAR_SHOW_ADULT'],
	'settings-blocklists': ['Lists are downloaded directly'],
	'settings-companions': ['Running', 'Choose one'],
	'settings-crawler': ['VPN interface'],
	'settings-filters': ['Nothing is waiting for review'],
	'settings-general': ['LODESTAR_DATA_DIR', 'Download saved settings'],
	'settings-import': ['If files stay in the folder'],
	'settings-insights': ['Clear usage data'],
	'settings-integrations': ['No download client yet', 'Test connection'],
	'settings-jobs': ['Export #7'],
	'settings-keyboard': ['Question mark'],
	'settings-language': ['Where calendars start'],
	'settings-logging': ['Delete all log files'],
	'settings-network': ['LODESTAR_DHT_ENABLED'],
	'settings-notifications': ['ntfy topic address', 'When saving stops'],
	'settings-outputs': ['Torznab address', 'To import the file'],
	'settings-search': ['Enable search'],
	'settings-security': ['Regenerate', 'LODESTAR_SECURE_COOKIES'],
	'settings-sources': ['Mainline DHT', 'Overlay'],
	'settings-storage': ['Keep raw metadata'],
	'settings-trackers': ['One address per tracker'],
	'settings-updates': ['No updates yet'],
	'settings-workers': ['w-2']
};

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
		// Text cut off at the top or bottom: a button's, or in a box that hides what doesn't fit (a title
		// kept to a number of lines says so, and ends in "…"). Not the row's facts, which drop whole (row.css),
		// or Search's hint, whose box has a fixed height (`--query-bar-height`): not this slice's.
		for (const e of document.querySelectorAll('main *')) {
			const css = getComputedStyle(e);
			if (
				e.clientHeight > 1 &&
				e.scrollHeight > e.clientHeight + 1 &&
				css.webkitLineClamp === 'none' &&
				!e.matches(
					'.sr-only, .rr-facts, [data-testid="query-editor"], [data-testid="query-editor"] ~ span'
				) &&
				(e.matches('.btn') || ['hidden', 'clip'].includes(css.overflowY))
			)
				boxes.push(
					`text past its box: ${e.getAttribute('class')} "${e.textContent!.trim().slice(0, 40)}"`
				);
		}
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
			await liveEvents(page); // the full top bar comes too
			await enlarge(page, 2);
			await go(p.path);
			// Loaded, and the page itself rather than its error.
			const main = page.locator('main');
			for (const text of SHOWS[p.name]!) await expect(main).toContainText(text);
			await p.ready?.(page);
			if (!isBareRoute(p.path)) await expect(page.getByTestId('status-pill-count')).toBeAttached();
			await expect(main.locator('[aria-busy="true"], [data-testid="skeleton"]')).toHaveCount(0);
			await expect(main).not.toContainText(/Loading|Couldn.t load/);
			await page.evaluate(() => document.fonts.ready);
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
			// Still at 200%: nothing on the page has put the sizes back.
			expect(
				await page.evaluate(() => [
					getComputedStyle(document.documentElement).getPropertyValue('--text-body'),
					getComputedStyle(document.body).fontSize
				])
			).toEqual(['28px', '32px']);
		});
	});
