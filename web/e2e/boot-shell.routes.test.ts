// The first-paint shell in src/app.html: the page paints from HTML and CSS before any script runs
// (§10.1, LCP), and the app takes it over in place. These specs keep the static markup honest: it
// must be there without JS, match what the app renders box for box (no shift when it is swapped),
// and stay out of the way where it would be wrong (sign-in screens, other languages).
// Name ends in `routes.test.ts` so the `core` project runs it.
import type { Locator, Page, Route } from '@playwright/test';
import { liveEvents } from './support/events-server';
import { interact } from './support/interact';
import { expect, test } from './support/test';

// Only the scripts: the stylesheet is what paints the static shell.
const blockApp = (page: Page) => page.route('**/_app/immutable/**/*.js', (route) => route.abort());

interface Box {
	x: number;
	y: number;
	width: number;
	height: number;
}

/** The boxes that must not move: the header, the brand, each destination, the page heading and
 *  the query bar. */
async function boxes(page: Page): Promise<Record<string, Box | null>> {
	const grab = async (loc: Locator) =>
		(await loc.count()) ? await loc.first().boundingBox() : null;
	const out: Record<string, Box | null> = {
		header: await grab(page.locator('header').first()),
		brand: await grab(page.getByRole('link', { name: 'Lodestar, home' })),
		menu: await grab(page.locator('header .x-large\\:hidden').first()),
		h1: await grab(page.locator('main h1').first()),
		// The search page's query bar is painted statically too (S-search-1).
		bar: await grab(page.locator('main [data-testid="query-editor"]').first())
	};
	for (const name of ['Search', 'Discover', 'Alerts', 'Insights', 'Settings']) {
		out[`nav ${name}`] = await grab(page.locator(`header nav a:has-text("${name}")`));
	}
	return out;
}

for (const [label, viewport] of [
	['desktop', { width: 1366, height: 768 }],
	['phone', { width: 390, height: 844 }],
	['a wide desktop', { width: 2560, height: 1440 }]
] as const) {
	test.describe(`boot shell at ${label}`, () => {
		test.use({ viewport });

		test('paints with no app script: skip link, bar, links, current page and heading', async ({
			page,
			go
		}) => {
			await blockApp(page);
			await go('/search');
			await expect(page.locator('#boot')).toBeVisible();
			await expect(page.getByRole('link', { name: 'Skip to main content' })).toBeAttached();
			await expect(page.getByRole('link', { name: 'Lodestar, home' })).toBeVisible();
			// Landmarks for a screen-reader user who never presses a key and before any script has run.
			await expect(page.getByRole('banner')).toBeVisible();
			await expect(page.getByRole('main')).toBeVisible();
			await expect(page.locator('#boot-h1 h1')).toHaveText('Search');
			await expect(page.locator('#boot-h1 [data-testid="query-editor"]')).toBeVisible();
			await expect(page.locator('#boot-h1')).toBeVisible();
			if (label !== 'phone') {
				await expect(page.getByRole('navigation', { name: 'Main' })).toBeVisible();
				const links = page.locator('#boot-header nav a');
				await expect(links).toHaveText(['Search', 'Discover', 'Alerts', 'Insights', 'Settings']);
				await expect(page.locator('#boot-header nav a[aria-current="page"]')).toHaveText('Search');
				for (const a of await links.all()) {
					expect(await a.getAttribute('href')).toMatch(/^\//); // real anchors
				}
			}
		});

		test('marks the current destination on other routes and shows no heading there', async ({
			page,
			go
		}) => {
			await blockApp(page);
			await go('/insights/harvest');
			await expect(page.locator('#boot-h1')).toBeHidden();
			if (label !== 'phone') {
				await expect(page.locator('#boot-header nav a[aria-current="page"]')).toHaveText(
					'Insights'
				);
			}
		});

		test('is replaced by the app in place: same boxes, and #boot is gone', async ({
			page,
			go,
			context
		}) => {
			// 1. The static shell, with the app's scripts blocked.
			const frozen = await context.newPage();
			await blockApp(frozen);
			await frozen.setViewportSize(viewport);
			await frozen.goto('/search');
			await expect(frozen.locator('#boot-h1')).toBeVisible();
			const before = await boxes(frozen);
			await frozen.close();

			// 2. The same page once the app and the full chrome have taken over.
			await liveEvents(page);
			await go('/search');
			await expect(page.getByTestId('status-pill')).toHaveAttribute('data-state', 'crawling');
			await expect(page.locator('#boot')).toHaveCount(0);
			const after = await boxes(page);

			for (const [name, box] of Object.entries(before)) {
				const now = after[name];
				if (!box) {
					// Hidden by the viewport in the static shell (e.g. the menu button on desktop).
					continue;
				}
				expect(now, `${name} exists after the app mounts`).not.toBeNull();
				for (const key of ['x', 'y', 'width', 'height'] as const) {
					expect(
						Math.abs(box[key] - now![key]),
						`${name}.${key}: static ${box[key]} vs app ${now![key]}`
					).toBeLessThanOrEqual(1);
				}
			}
		});
	});
}

test.describe('where the static shell must not show', () => {
	test('the sign-in and setup screens drop it before first paint', async ({ page, go }) => {
		await blockApp(page);
		for (const path of ['/login', '/setup', '/welcome']) {
			await go(path);
			await expect(page.locator('#boot')).toHaveCount(0);
		}
	});

	// The app picks a browser language once its catalogue is complete (zh is, since H-zh), so a zh
	// browser gets the Chinese app and the English static shell must not show for it.
	test.describe('another language, auto-selected once complete', () => {
		test.use({ locale: 'zh-CN' });
		test('drops the static shell, because the app will show Chinese', async ({ page, go }) => {
			await blockApp(page);
			await go('/search');
			await expect(page.locator('#boot')).toHaveCount(0);
		});
	});
});

/** The sources of the last `cumulativeShift` read, for a guard's failure message. */
let lastShifts = '';
async function cumulativeShift(page: Page) {
	const sources = await page.evaluate(
		() => (window as unknown as { __shifts: unknown[] }).__shifts
	);
	await test.info().attach('layout-shift-sources', {
		body: JSON.stringify(sources, null, 2),
		contentType: 'application/json'
	});
	// A failing guard names what moved, so a timing flake explains itself.
	lastShifts = JSON.stringify(sources);
	return page.evaluate(() => (window as unknown as { __cls: number }).__cls);
}

/** Half the 0.001 guard (X-shell-pill-width): the pill's reserved width removed the biggest shift,
 *  so the handoff keeps a margin on a slow runner. Main measured 0.00086 (en) and 0.00094 (zh). */
const SHIFT_MARGIN = 0.0005;
async function watchShift(page: Page) {
	await page.addInitScript(() => {
		const state = window as unknown as { __cls: number; __shifts: unknown[] };
		state.__cls = 0;
		state.__shifts = [];
		new PerformanceObserver((list) => {
			for (const e of list.getEntries() as unknown as {
				value: number;
				startTime: number;
				hadRecentInput: boolean;
				sources: { node?: Element; previousRect: DOMRectReadOnly; currentRect: DOMRectReadOnly }[];
			}[]) {
				if (!e.hadRecentInput) {
					state.__cls += e.value;
					state.__shifts.push({
						value: e.value,
						startTime: e.startTime,
						sources: e.sources.map((source) => ({
							tag: source.node?.nodeName,
							id: source.node?.id,
							className: source.node?.className,
							previous: source.previousRect.toJSON(),
							current: source.currentRect.toJSON()
						}))
					});
				}
			}
		}).observe({ type: 'layout-shift', buffered: true });
	});
}

test('adds no layout shift: CLS stays 0 across the swap', async ({ page, go }) => {
	await watchShift(page);
	await liveEvents(page);
	await go('/search');
	await expect(page.getByTestId('status-pill')).toHaveAttribute('data-state', 'crawling');
	expect(await cumulativeShift(page)).toBeLessThan(SHIFT_MARGIN);
});

test('no layout shift on the sign-in and setup screens, where the shell is dropped', async ({
	page,
	go,
	mock
}) => {
	await watchShift(page);
	for (const path of ['/login', '/setup', '/welcome']) {
		// Measure each intended screen, not an auth redirect to another screen.
		mock.on('getAuthStatus', {
			logged_in: path === '/welcome',
			notice_required: false,
			setup_required: path === '/setup'
		});
		await go(path);
		await expect(page.getByRole('main')).toBeVisible();
		await page.waitForLoadState('networkidle');
		expect(new URL(page.url()).pathname).toBe(path);
		const shift = await cumulativeShift(page);
		expect(shift, `${path}: ${lastShifts}`).toBeLessThan(0.001);
	}
});

// /welcome's step list is a row of text: it must not reflow when Atkinson replaces the fallback face
// after the wizard is up (X-flake-welcome-cls). The font is held until the screen has had its chance
// to paint, then released (well inside the screen's 2 s wait for it); the guard is the same 0.001.
test('the welcome wizard keeps its layout when the font arrives late at 768px', async ({
	page,
	mock
}) => {
	await page.setViewportSize({ width: 768, height: 844 });
	mock.on('getAuthStatus', { logged_in: true, notice_required: false, setup_required: false });
	let releaseFont!: () => void;
	let blockedFonts = 0;
	const fontReady = new Promise<void>((resolve) => (releaseFont = resolve));
	await page.route('**/fonts/*.woff2', async (route) => {
		blockedFonts++;
		await fontReady;
		await route.continue();
	});
	await watchShift(page);
	// The auth answer has to be in before the font is released: otherwise the wizard mounts after
	// the font and nothing shifts, with or without the wait.
	const authAnswered = page.waitForResponse((r) => new URL(r.url()).pathname.endsWith('/auth'));
	const painted = () =>
		page.evaluate(
			() =>
				new Promise<void>((resolve) =>
					requestAnimationFrame(() => requestAnimationFrame(() => resolve()))
				)
		);
	try {
		await page.goto('/welcome', { waitUntil: 'domcontentloaded' });
		await expect.poll(() => blockedFonts, { timeout: 10_000 }).toBeGreaterThan(0);
		await authAnswered;
		await painted();
		releaseFont();
		await page.evaluate(() => document.fonts.ready);
		await expect(page.getByTestId('wizard')).toBeVisible({ timeout: 10_000 });
		await page.waitForLoadState('networkidle');
		await painted();
		const shift = await cumulativeShift(page);
		expect(shift, lastShifts).toBeLessThan(0.001);
	} finally {
		releaseFont();
	}
});

for (const path of ['/login', '/setup']) {
	test(`a delayed auth check reserves the form without exposing its controls at ${path}`, async ({
		page,
		go,
		mock
	}) => {
		let finish!: (value: {
			logged_in: boolean;
			notice_required: boolean;
			setup_required: boolean;
		}) => void;
		const status = new Promise<{
			logged_in: boolean;
			notice_required: boolean;
			setup_required: boolean;
		}>((resolve) => {
			finish = resolve;
		});
		mock.on('getAuthStatus', () => status);
		await watchShift(page);
		await go(path);
		await expect(page.getByRole('status')).toContainText('Checking');
		await expect(page.locator('main [inert] form')).toHaveCount(1);
		await expect(page.locator('main input:not([hidden])').first()).toBeHidden();
		finish({ logged_in: false, notice_required: false, setup_required: path === '/setup' });
		await expect(page.locator('main input:not([hidden])').first()).toBeVisible();
		await expect(page.locator('main [inert]')).toHaveCount(0);
		await page.waitForLoadState('networkidle');
		expect(await cumulativeShift(page)).toBeLessThan(0.001);
	});
}

for (const width of [1280, 390, 320]) {
	test(`setup keeps its layout when the font arrives after the form at ${width}px`, async ({
		page,
		mock
	}) => {
		await page.setViewportSize({ width, height: 844 });
		mock.on('getAuthStatus', { logged_in: false, notice_required: false, setup_required: true });
		let releaseFont!: () => void;
		let blockedFonts = 0;
		const fontReady = new Promise<void>((resolve) => (releaseFont = resolve));
		await page.route('**/fonts/*.woff2', async (route) => {
			blockedFonts++;
			await fontReady;
			await route.continue();
		});
		await watchShift(page);
		const painted = () =>
			page.evaluate(
				() =>
					new Promise<void>((resolve) =>
						requestAnimationFrame(() => requestAnimationFrame(() => resolve()))
					)
			);
		try {
			// A font request intentionally remains pending; the load event cannot be our gate.
			await page.goto('/setup', { waitUntil: 'domcontentloaded' });
			await expect(page.locator('main input:not([hidden])').first()).toBeVisible({
				timeout: 10_000
			});
			await expect.poll(() => blockedFonts, { timeout: 10_000 }).toBeGreaterThan(0);
			await painted();
			releaseFont();
			await page.evaluate(() => document.fonts.ready);
			await painted();
			expect(await cumulativeShift(page)).toBeLessThan(0.001);
		} finally {
			releaseFont();
		}
	});
}

test.describe('another language', () => {
	test.use({ locale: 'zh-CN' });
	test('no English flash and no layout shift: the shell and the app agree', async ({
		page,
		go
	}) => {
		await watchShift(page);
		await liveEvents(page);
		await go('/search');
		await expect(page.locator('#boot')).toHaveCount(0);
		await expect(page.getByTestId('status-pill')).toHaveAttribute('data-state', 'crawling');
		expect(await cumulativeShift(page)).toBeLessThan(SHIFT_MARGIN);
	});
});

test.describe('keyboard focus survives the swaps', () => {
	test.use({ viewport: { width: 1366, height: 768 } });
	// Tab N times before the app loads, let it load, wait for the full bar: the same stop is focused.
	for (const [tabs, stop] of [
		[1, 'skip'],
		[2, 'brand'],
		[3, 'nav-search'],
		[5, 'nav-alerts']
	] as const) {
		test(`Tab x${tabs} before load keeps ${stop}`, async ({ page, mock }) => {
			mock.on('listSavedSearches', []);
			let release: () => void = () => {};
			const gate = new Promise<void>((resolve) => (release = resolve));
			await page.route('**/_app/immutable/**/*.js', async (route) => {
				await gate;
				await route.continue();
			});
			await page.goto('/alerts', { waitUntil: 'commit' });
			await expect(page.locator('#boot')).toBeAttached();
			for (let i = 0; i < tabs; i++) await page.keyboard.press('Tab');
			const focused = () =>
				stop === 'skip'
					? page.getByRole('link', { name: 'Skip to main content' })
					: page.locator(`header [data-testid="${stop}"]`);
			await expect(focused()).toBeFocused();
			release();
			await expect(page.locator('#boot')).toHaveCount(0);
			// The full bar replaces the static one a moment later; it must not take the focus with it.
			await expect(page.getByTestId('more-button')).toBeAttached();
			await expect(focused()).toBeFocused();
			// And Tab carries on from there.
			await page.keyboard.press('Tab');
			await expect(focused()).not.toBeFocused();
		});
	}
});

test('the fallback font is never smaller than Atkinson, so the font swap cannot become a later LCP', async ({
	page,
	go
}) => {
	await go('/search');
	await page.evaluate(() => document.fonts.load("16px 'Atkinson Hyperlegible Next'"));
	const worst = await page.evaluate(() => {
		const rect = (family: string, weight: number, px: number, text: string) => {
			const el = document.createElement('span');
			el.textContent = text;
			el.style.cssText = `position:absolute;white-space:nowrap;font:${weight} ${px}px ${family}`;
			document.body.append(el);
			const range = document.createRange();
			range.selectNodeContents(el);
			const box = range.getBoundingClientRect();
			el.remove();
			return box.width * box.height;
		};
		let min = Infinity;
		for (const [weight, px] of [
			[400, 14],
			[400, 16],
			[600, 14],
			[600, 24]
		] as const)
			for (const text of ['Search', 'Discover', 'Alerts', 'Insights', 'Settings']) {
				const ratio =
					rect("'Atkinson Fallback'", weight, px, text) /
					rect("'Atkinson Hyperlegible Next'", weight, px, text);
				min = Math.min(min, ratio);
			}
		return min;
	});
	// A smaller fallback paints a smaller heading first; the swap would then be a larger, later
	// LCP candidate (CI measured 2.67 s against a 1.5 s first paint).
	expect(worst).toBeGreaterThan(1);
});

test('the static links keep the density, so a click before the app loads does not lose it', async ({
	page
}) => {
	await blockApp(page);
	await page.goto('/search?density=compact');
	await expect(page.locator('#boot a[data-boot-nav]').first()).toHaveAttribute(
		'href',
		/\?density=compact$/
	);
	await expect(page.locator('#boot [data-boot-brand]')).toHaveAttribute(
		'href',
		'/search?density=compact'
	);
});

test('Ctrl/Cmd+K as the very first key is taken from the browser, not just replayed', async ({
	page,
	go
}) => {
	await go('/search');
	// The listener is Shell's: it exists once the app has mounted (and taken #boot away).
	await expect(page.locator('#boot')).toHaveCount(0);
	await page.evaluate(() => {
		(window as unknown as { __k: boolean[] }).__k = [];
		window.addEventListener('keydown', (e) => {
			if (e.key.toLowerCase() === 'k')
				(window as unknown as { __k: boolean[] }).__k.push(e.defaultPrevented);
		});
	});
	await page.keyboard.press('Control+k');
	expect(await page.evaluate(() => (window as unknown as { __k: boolean[] }).__k)).toEqual([true]);
	await expect(page.getByRole('dialog')).toBeVisible();
});

test.describe('the error screen when its chunk cannot load', () => {
	// A handler still awaiting route.fetch() when the test ends would throw ("Target page, context
	// or browser has been closed") and fail a test that already passed.
	test.afterEach(async ({ page }) => {
		await page.unrouteAll({ behavior: 'ignoreErrors' });
	});

	// The screen and its parts are the only shared chunks that carry these strings; the stub
	// (nodes/1) with its fallback is left alone.
	const abortErrorView = (page: Page) =>
		page.route('**/_app/immutable/chunks/*.js', async (route) => {
			const response = await route.fetch();
			const body = await response.text();
			if (/state-screen|empty_state_explore/.test(body)) return route.abort();
			return route.fulfill({ response, body });
		});

	test('a missing page still shows the heading and the way home', async ({ page, go }) => {
		await abortErrorView(page);
		await go('/nope-probe');
		await expect(page.getByTestId('state-screen')).toBeVisible();
		await expect(page.getByRole('heading', { name: 'Page not found' })).toBeVisible();
		await expect(page.getByRole('link', { name: 'Go to Search' })).toBeVisible();
	});
	test('a failed navigation shows the error, the code and both actions', async ({ page, go }) => {
		await go('/search');
		await interact(page); // the full bar loads on the first interaction
		await expect(page.getByTestId('more-button')).toBeAttached();
		await abortErrorView(page);
		// The destination's own chunk fails too, as it does when the server has gone.
		await page.route('**/_app/immutable/nodes/*.js', (route) => route.abort());
		await page.getByRole('link', { name: 'Discover' }).first().click();
		await expect(page.getByRole('heading', { name: 'Something went wrong' })).toBeVisible();
		await expect(page.getByText('Error 500')).toBeVisible();
		await expect(page.getByRole('link', { name: 'Go to Search' })).toBeVisible();
		await expect(page.getByRole('button', { name: 'Try again' })).toBeVisible();
	});
});

test.describe('a page opened while the server is gone', () => {
	test.afterEach(async ({ page }) => {
		await page.unrouteAll({ behavior: 'ignoreErrors' });
	});

	// Nothing answers: not the version file the probe asks for, and not the destination's own code, so the load fails
	// as it does when the server has gone. `up()` brings it back.
	async function serverGone(page: Page) {
		let alive = false;
		const cut = (route: Route) => (alive ? route.fallback() : route.abort('connectionrefused'));
		await page.route('**/_app/version.json', cut);
		await page.route('**/_app/immutable/nodes/*.js', cut);
		return {
			up: () => {
				alive = true;
			}
		};
	}

	test('says it could not reach Lodestar, then opens the same page by itself', async ({
		page,
		go,
		mock
	}) => {
		mock.on('listSavedSearches', []);
		await go('/search');
		await interact(page);
		await expect(page.getByTestId('more-button')).toBeAttached();
		const server = await serverGone(page);
		await page.getByRole('link', { name: 'Alerts' }).first().click();
		await expect(page.getByRole('heading', { name: 'Can’t reach Lodestar' })).toBeVisible({
			timeout: 15_000
		});
		await expect(page.getByText('Error 500')).toHaveCount(0);
		await expect(page.getByTestId('offline-status')).not.toBeEmpty();
		server.up();
		// The next probe finds it (1 s, then 2 s), with no click (one reload at the same URL).
		await expect(page.getByRole('heading', { name: 'Can’t reach Lodestar' })).toBeHidden({
			timeout: 15_000
		});
		await expect(page).toHaveURL(/\/alerts/);
		await expect(page.getByRole('heading', { level: 1, name: 'Alerts' })).toBeVisible({
			timeout: 15_000
		});
		await expect(page.getByRole('heading', { name: 'Something went wrong' })).toHaveCount(0);
	});

	test('Try again recovers the page before the next automatic retry would', async ({
		page,
		go,
		mock
	}) => {
		test.setTimeout(90_000);
		mock.on('listSavedSearches', []);
		await go('/search');
		await interact(page);
		await expect(page.getByTestId('more-button')).toBeAttached();
		const server = await serverGone(page);
		await page.getByRole('link', { name: 'Alerts' }).first().click();
		await expect(page.getByRole('heading', { name: 'Can’t reach Lodestar' })).toBeVisible({
			timeout: 15_000
		});
		// The retries back off (1, 2, 4, 8, 16 s). Once the next one is 16 s away, only the button
		// can bring the page back within the 10 s below.
		const status = page.getByTestId('offline-status');
		await expect(status).toHaveText('Trying again in 16 sec.', { timeout: 30_000 });
		server.up();
		await page.getByTestId('state-screen').getByRole('button', { name: 'Try again' }).click();
		await expect(page.getByRole('heading', { name: 'Can’t reach Lodestar' })).toBeHidden({
			timeout: 10_000
		});
		await expect(page).toHaveURL(/\/alerts/);
		await expect(page.getByRole('heading', { level: 1, name: 'Alerts' })).toBeVisible({
			timeout: 15_000
		});
	});
});

// The wizard's Network step (X-welcome-network-step): its buttons must stay where they were drawn
// whatever the check answers, so the answer (verdict, reason, address) takes no more or less room
// than the loading line did, and the help for an unreachable answer sits below the buttons.
const NET_BASE = {
	checked_at: 0,
	mapping: 'unavailable' as const,
	window_s: 600,
	window_started_at: 1,
	min_window_s: 60
};
const NET_ADDRESS = { ip: '203.0.113.9', port: 6881 };
const NET_NONE = { ip: null, port: null };
const NET_ANSWERS: Record<string, object> = {
	'reachable with an address': {
		...NET_BASE,
		external: NET_ADDRESS,
		inbound_queries: 40,
		measured_s: 120,
		reachable: true,
		reason: 'unsolicited_queries',
		unsolicited_queries: 30,
		unsolicited_sources: 9
	},
	'reachable without an address': {
		...NET_BASE,
		external: NET_NONE,
		inbound_queries: 40,
		measured_s: 120,
		reachable: true,
		reason: 'unsolicited_queries',
		unsolicited_queries: 30,
		unsolicited_sources: 9
	},
	'unreachable, nothing unsolicited': {
		...NET_BASE,
		external: NET_ADDRESS,
		inbound_queries: 3,
		measured_s: 300,
		reachable: false,
		reason: 'no_unsolicited_queries',
		unsolicited_queries: 0,
		unsolicited_sources: 0
	},
	'unreachable, few sources': {
		...NET_BASE,
		external: NET_ADDRESS,
		inbound_queries: 9,
		measured_s: 300,
		reachable: false,
		reason: 'few_unsolicited_sources',
		unsolicited_queries: 4,
		unsolicited_sources: 1
	},
	// The widest an IPv4 address and port can be: the address line must not wrap at 320 px.
	'reachable with the widest address': {
		...NET_BASE,
		external: { ip: '255.255.255.255', port: 65535 },
		inbound_queries: 40,
		measured_s: 120,
		reachable: true,
		reason: 'unsolicited_queries',
		unsolicited_queries: 30,
		unsolicited_sources: 9
	},
	bootstrapping: {
		...NET_BASE,
		external: NET_NONE,
		inbound_queries: null,
		measured_s: 0,
		reachable: null,
		reason: 'bootstrapping',
		unsolicited_queries: null,
		unsolicited_sources: null,
		window_started_at: null
	},
	measuring: {
		...NET_BASE,
		external: NET_ADDRESS,
		inbound_queries: 5,
		measured_s: 20,
		reachable: null,
		reason: 'measuring',
		unsolicited_queries: 1,
		unsolicited_sources: 1
	},
	'the crawler is off': {
		...NET_BASE,
		external: NET_NONE,
		inbound_queries: null,
		measured_s: 0,
		reachable: null,
		reason: 'dht_off',
		unsolicited_queries: null,
		unsolicited_sources: null,
		window_started_at: null
	}
};

test.describe('the Network step keeps its buttons still whatever the check answers', () => {
	const cases = [
		...Object.keys(NET_ANSWERS).flatMap((name) =>
			[390, 1280].map((width) => ({ name, width, lang: 'en' }))
		),
		{ name: 'measuring', width: 320, lang: 'en' },
		...['en', 'zh-CN'].flatMap((lang) =>
			[320, 360].map((width) => ({ name: 'reachable with the widest address', width, lang }))
		)
	];
	const words: Record<string, { go: string; loading: string }> = {
		en: { go: 'Continue', loading: 'Reading the network check…' },
		'zh-CN': { go: '继续', loading: '正在读取网络检查…' }
	};
	for (const { name, width, lang } of cases) {
		test.describe(lang, () => {
			test.use({ locale: lang });
			test(`${name} at ${width}px`, async ({ page, mock }) => {
				await page.setViewportSize({ width, height: 844 });
				mock.on('getAuthStatus', {
					logged_in: true,
					notice_required: false,
					setup_required: false
				});
				let release!: () => void;
				const gate = new Promise<void>((resolve) => (release = resolve));
				mock.on('getNetworkCheck', (async () => {
					await gate;
					return NET_ANSWERS[name];
				}) as never);
				await watchShift(page);
				const painted = () =>
					page.evaluate(
						() =>
							new Promise<void>((resolve) =>
								requestAnimationFrame(() => requestAnimationFrame(() => resolve()))
							)
					);
				const continueY = async () =>
					Math.round((await page.getByRole('button', { name: words[lang]!.go }).boundingBox())!.y);
				try {
					await page.goto('/welcome');
					await expect(page.getByTestId('wizard-net')).toBeVisible({ timeout: 10_000 });
					await expect(page.getByRole('button', { name: words[lang]!.go })).toBeVisible();
					await painted();
					const before = await continueY();
					const answered = page.waitForResponse((r) =>
						new URL(r.url()).pathname.endsWith('/network/check')
					);
					release();
					await answered;
					// The answer is on screen once the loading line has gone.
					await expect(page.getByTestId('wizard-net').getByText(words[lang]!.loading)).toHaveCount(
						0
					);
					await painted();
					expect(await continueY(), 'Continue moved when the answer arrived').toBe(before);
					const shift = await cumulativeShift(page);
					expect(shift, lastShifts).toBeLessThan(0.001);
				} finally {
					release();
				}
			});
		});
	}
});
