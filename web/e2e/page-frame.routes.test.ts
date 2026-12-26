// The page frame (X-page-frame, §10.2): every destination has exactly one `h1`, and the `h1` starts
// at the same left edge on every destination at each width. Settings is the one place where the
// edge differs by design: from 1024 px its sections sit right of the section list, so its `h1`s
// share an edge with each other (and with every other width's gutter below 1024).
// `PAGE_FRAME_TABLE=1` prints the measurements as a Markdown table (the decisions file's numbers).
// Waits are conditions with a 10 s deadline; no fixed sleeps. (Named `.routes.test.ts` so the
// `core` project picks it up.)
import type { Page } from '@playwright/test';
import {
	SettingsBackend,
	type MockLike
} from '../src/lib/features/settings/form/testing/e2e-backend';
import { discoverFixture } from '../src/lib/features/insights/stages/fixtures';
import type { components } from '../src/lib/api/schema';
import type { OpenApiMock } from './mock/openapi-mock';
import { liveLogs, logLine } from './logs.stream';
import { freezeClock } from './snapshot';
import { ROUTES } from './support/routes';
import { expect as baseExpect, test } from './support/test';

const expect = baseExpect.configure({ timeout: 10_000 });
const WIDTHS = [390, 1024, 1440, 1920, 2560] as const;
// Two widths, both centred (X-va-page-frame): these fill the shell's 1920 px, every other page 1536.
const WIDE = new Set(['search', 'discover', 'logs']);
// Pages with no Help link of their own: on Search, Syntax is the help, and Help is Help.
const NO_HELP = new Set(['search', 'help', 'help-chapter']);

interface Destination {
	name: string;
	path: string;
	/** The tab's title before " · Lodestar". */
	title: string;
	settings?: true;
	/** A selector that exists only once the screen has loaded (its own heading or root). */
	ready?: string;
	mock?: (mock: OpenApiMock) => void;
	/** Started before the page loads (a live stream). */
	before?: (page: Page) => Promise<unknown>;
}

const settingsMock =
	(extra: (on: (id: string, f: unknown) => unknown) => void) => (mock: OpenApiMock) => {
		new SettingsBackend(
			{ sections: [] } as unknown as components['schemas']['SettingsIndex'],
			[]
		).attach(mock as unknown as MockLike);
		extra(mock.on.bind(mock) as (id: string, f: unknown) => unknown);
	};

// The app's destinations: the routes of `support/routes.ts` behind the top bar, and the Settings
// screens that had no `h1`. The sign-in, setup and welcome pages have their own bare frame.
const BARE = new Set(['login', 'setup', 'welcome', 'insights-stage']);
const DESTINATIONS: Destination[] = [
	...ROUTES.filter((r) => !BARE.has(r.name)).map((r): Destination => ({
		name: r.name,
		path: r.path,
		title: r.name === 'torrent' ? 'Show' : r.heading!,
		settings: r.path.startsWith('/settings') ? true : undefined,
		// Its title and actions change width when the torrent is in.
		ready: r.name === 'torrent' ? '[data-testid="detail-size"]' : undefined,
		mock: r.mock
	})),
	{
		name: 'insights-stage',
		path: '/insights/discover?range=30d',
		title: 'Discover · Insights',
		mock: (m) => m.on('getInsightsDiscover', discoverFixture())
	},
	{ name: 'help', path: '/help', title: 'Help' },
	{ name: 'help-chapter', path: '/help/torrent', title: 'Torrent details' },
	{
		name: 'logs',
		path: '/logs',
		title: 'Live log',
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
	{
		name: 'settings-keyboard',
		path: '/settings/keyboard',
		title: 'Keyboard',
		settings: true,
		ready: '[data-testid="keyboard-screen"]',
		mock: settingsMock((on) =>
			on('getSettings', {
				section: 'preferences',
				revision: 3,
				restart_required: [],
				fields: {
					shortcuts: {
						value: true,
						env: null,
						read_only: false,
						restart_required: false,
						source: 'db'
					},
					shortcut_keys: {
						value: {},
						env: null,
						read_only: false,
						restart_required: false,
						source: 'db'
					}
				}
			})
		)
	},
	{
		name: 'settings-overview',
		path: '/settings',
		title: 'Settings',
		settings: true,
		mock: settingsMock(() => {})
	},
	{
		name: 'settings-companions',
		path: '/settings/companions',
		title: 'Companions',
		settings: true,
		ready: '#companions-heading',
		mock: settingsMock((on) => on('listCompanions', { companions: [] }))
	},
	{
		name: 'settings-outputs',
		path: '/settings/outputs',
		title: 'Outputs',
		settings: true,
		ready: '#outputs-torznab',
		mock: settingsMock((on) => {
			on('listKeys', { keys: [] });
			on('listJobs', { jobs: [] });
		})
	}
];

interface Measure {
	h1: number;
	left: number;
	right: number;
	count: number;
	inFrame: number;
	busy: number;
	overflow: boolean;
	help: { right: number; last: boolean } | null;
	headerRight: number;
}

/** Where the top bar's first control starts, and where its line runs from and to. */
const barEdges = () => {
	const bar = document.querySelector('header')!;
	const first = [...bar.querySelectorAll('a, button, span.btn')].find(
		(e) => e.getBoundingClientRect().width > 0
	)!;
	const line = bar.getBoundingClientRect();
	return [first.getBoundingClientRect().left, line.left, line.right];
};

async function measure(page: Page): Promise<Measure> {
	return page.evaluate(() => {
		const heads = [...document.querySelectorAll('main h1')];
		const frame = document.querySelector('main [data-page-frame]');
		const inner = frame?.firstElementChild ?? null;
		const box = (el: Element | null) => el?.getBoundingClientRect();
		const link = [...document.querySelectorAll('main a[href*="/help/"]')].find(
			(a) => a.textContent!.trim() === 'Help' && box(a)!.width > 1
		);
		// The header row (PAGE_HEADER, where the title can have a badge beside it), or Logs' single one.
		const row = heads[0]?.closest('.justify-between') ?? heads[0]?.parentElement ?? null;
		const inRow = link && row?.contains(link);
		return {
			count: heads.length,
			inFrame: document.querySelectorAll('main [data-page-frame] h1').length,
			busy: document.querySelectorAll('main [role="status"][aria-busy="true"]').length,
			overflow: document.documentElement.scrollWidth > document.documentElement.clientWidth,
			h1: box(heads[0])?.left ?? -1,
			left: box(inner)?.left ?? -1,
			right: box(inner)?.right ?? -1,
			help: inRow
				? {
						right: box(link)!.right,
						last: ![...row!.querySelectorAll('a, button')].some(
							(e) => link.compareDocumentPosition(e) & Node.DOCUMENT_POSITION_FOLLOWING
						)
					}
				: null,
			headerRight: box(row)?.right ?? -1
		};
	});
}

const rows: string[] = [];
test.afterAll(() => {
	if (process.env.PAGE_FRAME_TABLE && rows.length) console.log(rows.join('\n'));
});

for (const width of WIDTHS) {
	test.describe(`at ${width} px`, () => {
		test.use({ viewport: { width, height: 900 } });
		const edges = new Map<string, number>();

		for (const d of DESTINATIONS) {
			test(`${d.name}: one h1, on the shared edge`, async ({ page, go, mock }) => {
				await freezeClock(page);
				d.mock?.(mock);
				await d.before?.(page);
				await go(d.path);
				if (d.ready) await expect(page.locator(d.ready)).toBeAttached();
				// The static boot page has an h1 too, and a lazy screen shows a placeholder h1 at the
				// shell's edge while it loads: wait for the app's own frame, one h1 inside it, and no
				// loading status, so the screen's own heading is what gets measured.
				let m: Measure | undefined;
				await expect
					.poll(
						async () => (
							(m = await measure(page)),
							m.count === 1 && m.inFrame === 1 && m.busy === 0 && m.left >= 0
						),
						{ message: 'one h1 inside the page frame, loaded' }
					)
					.toBe(true);
				const got = m!;
				rows.push(`| ${d.name} | ${width} | ${got.h1} | ${got.left} | ${got.right} |`);
				edges.set(d.name, got.h1);
				// Its own title, so the last page's never stays (and isn't read out here).
				await expect(page).toHaveTitle(`${d.title} · Lodestar`);
				if (width === 390) expect(got.overflow, 'no horizontal scroll at 390 px').toBe(false);

				// The gutter: 16 px below `large` (640), 24 px from it. Then the box, in the middle.
				const gutter = width >= 640 ? 24 : 16;
				const shell = Math.min(width, 1920) - 2 * gutter;
				const box = WIDE.has(d.name) ? shell : Math.min(shell, 1536);
				const edge = (width - box) / 2;
				expect(got.left).toBe(edge);
				expect(got.right).toBe(width - edge);
				expect(got.h1).toBe(d.settings && width >= 1024 ? edge + 288 : edge);
				// The top bar's contents share the shell's box, 8 px further out than its pages'.
				const bar = (width - Math.min(width, 1920)) / 2 + 16;
				expect(await page.evaluate(barEdges)).toEqual([bar, 0, width]);
				// One order: the title, the page's actions, Help last at the row's end.
				if (!d.settings && !NO_HELP.has(d.name)) {
					expect(got.help, "Help is in the title's row").not.toBeNull();
					expect(got.help!.last, 'nothing after Help in its row').toBe(true);
					if (width >= 640) expect(got.help!.right).toBeCloseTo(got.headerRight, 0);
				}
			});
		}

		test('every Settings screen shares one h1 edge', () => {
			const settings = DESTINATIONS.filter((d) => d.settings).map((d) => edges.get(d.name));
			// Runs after the tests above in this file (serial within a describe at one worker); skip
			// when a filter ran only some of them.
			test.skip(
				settings.some((e) => e === undefined),
				'filtered run'
			);
			expect(new Set(settings).size).toBe(1);
		});
	});
}

test('each page is read out by its own title on arrival, late ones too', async ({
	page,
	go,
	mock
}) => {
	for (const d of DESTINATIONS) if (!d.settings) d.mock?.(mock);
	settingsMock(() => {})(mock);
	await go('/alerts');
	await expect(page.locator('main#main h1')).toHaveText('Alerts');
	for (const [to, title] of [
		['/insights', 'Insights'],
		['/discover', 'Discover'],
		['/insights/discover', 'Discover · Insights'],
		['/settings', 'Settings'],
		['/search', 'Search'],
		['/alerts', 'Alerts']
	] as const) {
		await page.evaluate((href) => {
			const a = document.createElement('a');
			a.href = href;
			document.querySelector('#main')!.append(a);
			a.click();
		}, to);
		await expect(page.locator('#svelte-announcer')).toHaveText(`${title} · Lodestar`);
	}
});

for (const name of ['login', 'setup', 'welcome'])
	test(`${name} sets its own title`, async ({ page, go, mock }) => {
		const route = ROUTES.find((r) => r.name === name)!;
		route.mock?.(mock);
		await go(route.path);
		await expect(page.getByRole('heading', { level: 1, name: route.heading! })).toBeVisible();
		await expect(page).toHaveTitle(`${route.heading} · Lodestar`);
	});

test('the ways back above a title look the same', async ({ page, go, mock }) => {
	await page.setViewportSize({ width: 390, height: 900 });
	for (const d of DESTINATIONS) if (!d.settings) d.mock?.(mock);
	settingsMock(() => {})(mock);
	const looks: string[] = [];
	for (const [path, name] of [
		['/alerts/1', 'Back to Alerts'],
		['/help/torrent', 'All help topics'],
		[DESTINATIONS.find((d) => d.name === 'torrent')!.path, 'Back to Search'],
		['/settings/companions', 'Back to Settings']
	] as const) {
		if (path.startsWith('/settings'))
			DESTINATIONS.find((d) => d.name === 'settings-companions')!.mock!(mock);
		await go(path);
		const back = page.getByRole('main').getByRole('link', { name, exact: true });
		await expect(back).toBeVisible();
		looks.push(
			await back.evaluate((a) => {
				const s = getComputedStyle(a);
				return [s.fontSize, s.fontWeight, s.color, s.textDecorationLine].join(' ');
			})
		);
	}
	expect(new Set(looks).size, looks.join(' | ')).toBe(1);
});
