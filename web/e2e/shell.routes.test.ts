// The app shell (architecture §10.3, §10.13, §10.19): navigation and its responsive collapse, the
// status pill, the command palette, the full-page states and the 401 hand-off. Keyboard-only flows
// are in shell.keyboard.test.ts. Name ends in `routes.test.ts` so the `core` project runs it.
import type { Route } from '@playwright/test';
import { expectNoA11yViolations } from './a11y';
import {
	crawlerEvent,
	engage,
	engageBare,
	liveEvents,
	networkQuiet,
	openPaletteWithKey
} from './support/events-server';
import { interact } from './support/interact';
import { expect, test } from './support/test';
import { crawlerFixture, overviewFixture } from '../src/lib/features/insights/overview/fixtures';

const nav = (page: import('@playwright/test').Page) =>
	page.getByRole('navigation', { name: 'Main' });

test.describe('navigation', () => {
	test('shows five destinations and marks the current one', async ({ page, go }) => {
		await go('/insights/harvest');
		const links = nav(page).getByRole('link');
		await expect(links).toHaveText(['Search', 'Discover', 'Alerts', 'Insights', 'Settings']);
		await expect(nav(page).getByRole('link', { name: 'Insights' })).toHaveAttribute(
			'aria-current',
			'page'
		);
		await expect(nav(page).getByRole('link', { name: 'Search' })).not.toHaveAttribute(
			'aria-current'
		);
	});

	test('has the landmarks and a heading in main', async ({ page, go, mock }) => {
		mock.on('listSavedSearches', []);
		await go('/alerts');
		await expect(page.getByRole('banner')).toBeVisible();
		await expect(page.getByRole('main')).toBeVisible();
		await expect(page.getByRole('main').getByRole('heading', { level: 1 })).toBeVisible();
	});

	test('keeps the density in the URL when moving between destinations', async ({ page, mock }) => {
		mock.on('listSavedSearches', []);
		await page.goto('/search?density=compact');
		await nav(page).getByRole('link', { name: 'Alerts' }).click();
		await expect(page).toHaveURL(/\/alerts\?density=compact$/);
	});

	test('the logo goes home', async ({ page, go, mock }) => {
		mock.on('listSavedSearches', []);
		await go('/alerts');
		await page.getByRole('link', { name: 'Lodestar, home' }).click();
		await expect(page).toHaveURL(/\/search/);
	});

	test('the overflow menu lists available routes and opens a destination', async ({
		page,
		go,
		mock
	}) => {
		// About (S-about) reads the update state; this test only needs it to answer.
		mock.on('getUpdates', {
			status: 503,
			body: { error: { code: 'unavailable', message: 'No update engine.' } }
		});
		await go('/search');
		await interact(page); // the full bar loads on the first interaction
		await page.getByTestId('more-button').click();
		const menu = page.getByRole('menu', { name: 'More' });
		await expect(menu.getByRole('menuitem')).toHaveText([
			'Import',
			'Logs',
			'Help',
			'About',
			'Sign out'
		]);
		await menu.getByRole('menuitem', { name: 'About' }).click();
		await expect(page).toHaveURL(/\/settings\/about/);
		await expect(page.getByRole('main').getByRole('heading', { level: 1 })).toBeVisible();
	});

	test('the overflow menu opens Logs on a real screen', async ({ page, go, mock }) => {
		mock.on('getLogStream', {
			status: 503,
			body: { error: { code: 'unavailable', message: 'No stream.' } }
		});
		mock.on('getLogHistory', { lines: [], more: false, next_cursor: null, unreadable: 0 });
		mock.on('getLogCatalog', {
			status: 403,
			body: { error: { code: 'forbidden', message: 'no' } }
		});
		await go('/search');
		await interact(page);
		await page.getByTestId('more-button').click();
		await page.getByRole('menu', { name: 'More' }).getByRole('menuitem', { name: 'Logs' }).click();
		await expect(page).toHaveURL(/\/logs/);
		await expect(
			page.getByRole('main').getByRole('heading', { level: 1, name: 'Live log' })
		).toBeVisible();
	});
});

test.describe('responsive navigation', () => {
	test('shows the links inline from 1024 px', async ({ page, go }) => {
		await page.setViewportSize({ width: 1024, height: 768 });
		await go('/search');
		await expect(nav(page).getByRole('link', { name: 'Alerts' })).toBeVisible();
		await expect(page.getByTestId('menu-button')).toBeHidden();
	});

	for (const width of [1023, 640, 390, 320]) {
		test(`collapses behind a menu button at ${width} px`, async ({ page, go, mock }) => {
			mock.on('getDiscover', {
				newest: {
					hits: [],
					limit: 50,
					next_cursor: null,
					notices: [],
					offset: 0,
					total: 0,
					total_approx: false,
					type: null
				},
				rising: {
					hits: [],
					reason: 'needs_swarm_history',
					status: 'unavailable',
					truncated: false
				},
				recently_resolved: {
					hits: [],
					reason: 'needs_resolution_history',
					status: 'unavailable',
					truncated: false
				}
			});
			mock.on('getSettings', { fields: {}, restart_required: [], revision: 1, section: 'content' });
			await page.setViewportSize({ width, height: 800 });
			await go('/search');
			await expect(nav(page)).toHaveCount(0);
			await interact(page, page.getByTestId('menu-button'));
			const button = page.getByTestId('menu-button');
			await expect(button).toHaveAttribute('aria-expanded', 'false');
			await button.click();
			await expect(button).toHaveAttribute('aria-expanded', 'true');
			await expect(nav(page).getByRole('link')).toHaveCount(5);
			await nav(page).getByRole('link', { name: 'Discover' }).click();
			await expect(page).toHaveURL(/\/discover/);
			await expect(nav(page)).toHaveCount(0); // closes after choosing
			// No horizontal scroll at any width.
			expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(
				width
			);
		});
	}

	test('a tap on the static menu button before the bar has loaded opens the menu', async ({
		page,
		go
	}) => {
		await page.setViewportSize({ width: 390, height: 800 });
		await go('/search');
		// The static bar from app.html is still in place: its menu button is inert markup.
		await expect(page.getByTestId('menu-button')).toHaveCount(0);
		// The app has started, so the shell sees the tap.
		await expect(page.locator('#boot')).toHaveCount(0);
		await page.locator('header .x-large\\:hidden').first().click();
		await expect(page.getByTestId('menu-button')).toHaveAttribute('aria-expanded', 'true');
		await expect(nav(page).getByRole('link')).toHaveCount(5);
	});

	test('the status pill keeps its words for assistive tech when only the icon shows', async ({
		page,
		go
	}) => {
		await liveEvents(page);
		await page.setViewportSize({ width: 390, height: 800 });
		await go('/search');
		const pill = page.getByRole('link', { name: /Working/ });
		await expect(pill).toBeVisible();
		await expect(pill).toContainText('Crawler status. Open Insights.');
		// Visually hidden: clipped to a pixel, still in the accessibility tree.
		const box = await pill.locator('span.sr-only').first().boundingBox();
		expect(box!.width).toBeLessThanOrEqual(1);
	});
});

test.describe('status pill', () => {
	test('shows the crawler state and the server count, and follows the stream', async ({
		page,
		go
	}) => {
		const events = await liveEvents(page);
		await go('/search');
		const pill = page.getByTestId('status-pill');
		await expect(pill).toHaveAttribute('data-state', 'crawling');
		await expect(page.getByTestId('status-pill-text')).toHaveText('Working');
		await expect(page.getByTestId('status-pill-count')).toHaveText('· 1.2M searchable');
		await expect(pill).toHaveAttribute('href', '/insights');

		await events.send(
			'crawler',
			crawlerEvent({ fetch_active: 0, fetch_pending: 0, searchable: 0 })
		);
		await expect(pill).toHaveAttribute('data-state', 'idle');
		await expect(page.getByTestId('status-pill-count')).toHaveText('· 0 searchable');

		await events.send('rebuild', {
			done: 1500,
			error: null,
			from: 'v3',
			phase: 'building',
			to: 'v4',
			total: 20000,
			unavailable: []
		});
		await expect(pill).toHaveAttribute('data-state', 'rebuilding');
		await expect(page.getByTestId('status-pill-count')).toHaveText('· 1,500 of 20,000');
	});

	test('says VPN down while the VPN guard holds the crawl, and Working again after', async ({
		page,
		go
	}) => {
		const events = await liveEvents(page);
		await go('/search');
		const pill = page.getByTestId('status-pill');
		await expect(pill).toHaveAttribute('data-state', 'crawling');
		await events.send('crawler', crawlerEvent({ paused: true, vpn_down: 'missing' }));
		await expect(pill).toHaveAttribute('data-state', 'vpn_down');
		await expect(page.getByTestId('status-pill-text')).toHaveText('VPN down');
		await expect(page.getByTestId('status-pill-announce')).toHaveText(
			'Crawling stopped to keep your traffic on the VPN. It resumes on its own when the VPN is back.'
		);
		await expectNoA11yViolations(page);
		await events.send('crawler', crawlerEvent());
		await expect(pill).toHaveAttribute('data-state', 'crawling');
	});

	test('asks the stream for the topics it shows', async ({ page, go }) => {
		const events = await liveEvents(page);
		await go('/search');
		await expect(page.getByTestId('status-pill')).toHaveAttribute('data-state', 'crawling');
		expect((await events.requests())[0]).toContain('topics=crawler%2Crebuild');
	});

	test('reads "Connecting" until the stream answers', async ({ page, go }) => {
		await page.route('**/api/v1/events*', () => new Promise(() => {}));
		await go('/search');
		await engage(page);
		await expect(page.getByTestId('status-pill')).toHaveAttribute('data-state', 'connecting');
		await expect(page.getByTestId('status-pill-text')).toHaveText('Connecting…');
	});

	test('the banner and the unreachable page need no lazy chunk, so they show when the server is gone', async ({
		page,
		go
	}) => {
		const events = await liveEvents(page);
		await go('/search');
		await expect(page.getByTestId('status-pill')).toHaveAttribute('data-state', 'crawling');
		await page.route('**/_app/immutable/**', (route) => route.abort('connectionrefused'));
		await events.drop();
		await expect(page.getByTestId('reconnecting-banner')).toContainText('Lost contact');
		await expect(page.getByRole('heading', { name: 'Search' })).toBeVisible();
	});

	test('a stream that ends keeps the page and shows a banner and "Reconnecting"', async ({
		page,
		go
	}) => {
		const events = await liveEvents(page);
		await go('/search');
		await expect(page.getByTestId('status-pill')).toHaveAttribute('data-state', 'crawling');
		await events.drop();
		await expect(page.getByTestId('reconnecting-banner')).toContainText('Lost contact');
		await expect(page.getByTestId('status-pill')).toHaveAttribute('data-state', 'reconnecting');
		await expect(page.getByRole('heading', { name: 'Search' })).toBeVisible();
		// ...and it recovers by itself.
		await expect(page.getByTestId('status-pill')).toHaveAttribute('data-state', 'crawling', {
			timeout: 15_000
		});
		await expect(page.getByTestId('reconnecting-banner')).toHaveCount(0);
	});
});

test.describe('the chrome loads on the first interaction', () => {
	test('a visitor who never interacts gets the full bar after 30 s', async ({ page, go, mock }) => {
		await page.clock.install();
		await go('/search');
		await expect(page.locator('#boot')).toHaveCount(0);
		await page.clock.runFor(29_000);
		await expect(page.getByTestId('palette-button')).toHaveCount(0);
		await page.clock.runFor(1_500);
		await expect(page.getByTestId('palette-button')).toBeAttached();
		await expect.poll(() => mock.calls('getEvents').length).toBe(1);
	});

	test('one key loads it and starts the stream: no second interaction needed', async ({
		page,
		go,
		mock
	}) => {
		await page.clock.install();
		await go('/search');
		await expect(page.locator('#boot')).toHaveCount(0); // the app has mounted
		await page.clock.runFor(5_000); // well past load, still short of the 30 s fallback
		// Nothing yet: the static bar stays and no stream is open (the bare page's budget, §10.1).
		await expect(page.getByTestId('palette-button')).toHaveCount(0);
		expect(mock.calls('getEvents')).toHaveLength(0);
		await page.keyboard.press('Escape');
		await expect(page.getByTestId('palette-button')).toBeAttached();
		await expect.poll(() => mock.calls('getEvents').length).toBe(1);
	});
});

test.describe('command palette', () => {
	test('opens from the button, filters, runs a command and closes', async ({ page, go, mock }) => {
		mock.on('getInsightsOverview', overviewFixture());
		mock.on('getCrawler', crawlerFixture());
		await go('/search');
		await interact(page, page.getByTestId('palette-button'));
		await page.getByTestId('palette-button').click();
		const dialog = page.getByRole('dialog', { name: 'Command palette' });
		const input = dialog.getByRole('combobox', { name: 'Type a command' });
		await expect(input).toBeFocused();
		await expect(dialog.getByRole('option', { name: /Go to Alerts/ })).toBeVisible();
		await input.fill('insi');
		await expect(dialog.getByRole('option')).toHaveCount(1);
		await input.press('Enter');
		await expect(page).toHaveURL(/\/insights/);
		await expect(dialog).toBeHidden();
	});

	test('opens with Ctrl+K even while typing in a field, and toggles closed', async ({
		page,
		go
	}) => {
		await liveEvents(page);
		await go('/search');
		await expect(page.getByTestId('status-pill')).toHaveAttribute('data-state', 'crawling'); // idle work done
		await page.evaluate(() => {
			const input = document.createElement('input');
			input.setAttribute('aria-label', 'scratch');
			document.getElementById('main')!.append(input);
			input.focus();
		});
		await openPaletteWithKey(page, () => page.keyboard.press('Control+k'));
		const dialog = page.getByRole('dialog', { name: 'Command palette' });
		await page.keyboard.press('Control+k');
		await expect(dialog).toBeHidden();
	});

	test('says so when nothing matches', async ({ page, go }) => {
		await go('/search');
		await interact(page, page.getByTestId('palette-button'));
		await page.getByTestId('palette-button').click();
		await page.getByRole('combobox', { name: 'Type a command' }).fill('zzzz');
		await expect(page.getByText('No command matches “zzzz”')).toBeVisible();
	});
});

test.describe('full-page states', () => {
	test('an unknown address shows the not-found state with the way out first', async ({
		page,
		go
	}) => {
		await go('/definitely-not-a-page');
		await expect(page.getByRole('heading', { level: 1, name: 'Page not found' })).toBeVisible();
		const link = page.getByRole('link', { name: 'Go to Search' });
		await expect(link).toBeVisible();
		// Copy and the next step come before the (decorative) illustration in reading order.
		const order = await page.evaluate(() => {
			const s = document.querySelector('[data-testid="state-screen"]')!;
			const h = s.querySelector('h1')!;
			const img = s.querySelector('img');
			return !img || !!(h.compareDocumentPosition(img) & Node.DOCUMENT_POSITION_FOLLOWING);
		});
		expect(order).toBe(true);
		await link.click();
		await expect(page).toHaveURL(/\/search/);
	});

	test('the illustration is decorative, lazy and sized', async ({ page, go }) => {
		await page.setViewportSize({ width: 1366, height: 800 });
		await go('/definitely-not-a-page');
		const img = page.locator('[data-testid="state-screen"] img');
		await expect(img).toHaveAttribute('alt', '');
		await expect(img).toHaveAttribute('loading', 'lazy');
		await expect(img).toHaveAttribute('width', /\d+/);
		await expect(img).toHaveAttribute('height', /\d+/);
	});

	test('the illustration is hidden when the viewport is shorter than 600 px', async ({
		page,
		go
	}) => {
		await page.setViewportSize({ width: 390, height: 560 });
		await go('/definitely-not-a-page');
		await expect(page.getByRole('heading', { name: 'Page not found' })).toBeVisible();
		await expect(page.locator('[data-testid="state-screen"] img')).toBeHidden();
	});

	test('a server that never answers shows the unreachable page, and Try again reloads', async ({
		page,
		go
	}) => {
		// Nothing answers: the stream, the probe, and the REST calls an engaged page makes (any REST
		// success proves the server is there, and the search results ask for /stats).
		// The server stays dead until Try again reloads the page: the reload's navigation request flips
		// `back`, so the page's own retries (probe, stream, REST) cannot recover first and remove the button.
		let back = false;
		const dead = (route: Route) => (back ? route.fallback() : route.abort('connectionrefused'));
		await page.route('**/api/v1/**', dead);
		await go('/search');
		page.on('request', (request) => {
			if (request.isNavigationRequest()) back = true;
		});
		await engage(page);
		await expect(
			page.getByRole('heading', { level: 1, name: 'Can’t reach Lodestar' })
		).toBeVisible();
		await expect(page.getByRole('heading', { name: 'Search' })).toHaveCount(0);
		// The top bar stays, so the person can still see where they are.
		await expect(page.getByRole('banner')).toBeVisible();
		await expect(page.getByRole('button', { name: 'Try again' })).toBeVisible();
		// The reloaded page gets the live stream (an init script runs in new documents only).
		await liveEvents(page);
		expect(back, 'no navigation before Try again').toBe(false);
		await page.getByRole('button', { name: 'Try again' }).click();
		// The answer must come from the reloaded document (only new documents get the init script).
		await expect
			.poll(() => page.evaluate(() => !!window.__sse).catch(() => false), {
				timeout: 15_000
			})
			.toBe(true);
		expect(back).toBe(true);
		await expect(page.getByRole('heading', { name: 'Search' })).toBeVisible();
	});

	test('a blocked event stream does not lock anyone out while the rest of the API answers', async ({
		page,
		go,
		mock
	}) => {
		mock.on('getAuthStatus', { logged_in: true, notice_required: false, setup_required: false });
		await page.route('**/api/v1/events*', (route) => route.abort('connectionrefused'));
		await go('/search');
		await engage(page);
		await expect(page.getByTestId('status-pill')).toHaveAttribute('data-state', 'reconnecting');
		await expect(page.getByRole('heading', { name: 'Search' })).toBeVisible();
		await expect(page.getByRole('heading', { name: 'Can’t reach Lodestar' })).toHaveCount(0);
	});
});

test.describe('401 hand-off', () => {
	// The layout's boot check (GET /auth on the first load) fails once, so the page loads and the
	// stream's 401 makes the hand-off, as when that check fails, times out or the session ends later.
	// The setup and sign-in screens' own GET /auth get the mock's answer.
	const bootCheckFails = (page: import('@playwright/test').Page) =>
		page.route('**/api/v1/auth', (route) => route.fulfill({ status: 503 }), { times: 1 });
	const unauthorized = (setup: boolean) => ({
		status: 401,
		contentType: 'application/json',
		body: JSON.stringify({
			error: { code: 'login_required', message: 'Sign in first.' },
			setup_required: setup
		})
	});

	test('a first run goes to /setup', async ({ page, mock }) => {
		// The setup screen checks GET /auth itself and goes back to /login if no setup is needed.
		mock.on('getAuthStatus', { logged_in: false, notice_required: false, setup_required: true });
		await page.route('**/api/v1/events*', (route) => route.fulfill(unauthorized(true)));
		await bootCheckFails(page);
		await page.goto('/search');
		await engage(page);
		await expect(page).toHaveURL(/\/setup$/);
	});

	test('a signed-out visit goes to /login and remembers where it was going', async ({
		page,
		mock
	}) => {
		// Signed out everywhere: with the mock's default ("signed in"), /login would send the page back
		// to `next`, the stream's 401 to /login again, and the URL would only pass this check mid-bounce.
		mock.on('getAuthStatus', { logged_in: false, notice_required: false, setup_required: false });
		mock.error('listSavedSearches', 401, 'login_required');
		await page.route('**/api/v1/events*', (route) => route.fulfill(unauthorized(false)));
		await bootCheckFails(page);
		await page.goto('/alerts?x=1');
		await engage(page);
		const signIn = /\/login\?next=%2Falerts%3Fx%3D1$/;
		await expect(page).toHaveURL(signIn);
		// And it stays: once /login has asked who is signed in and everything has settled, it is
		// still on /login, not bounced back to /alerts.
		const quiet = networkQuiet(page);
		await expect.poll(() => mock.calls('getAuthStatus').length).toBeGreaterThan(0);
		await quiet();
		expect(page.url()).toMatch(signIn);
	});

	test('the sign-in and setup screens have no chrome and open no stream', async ({
		page,
		go,
		mock
	}) => {
		// Signed out, so each screen stays where it is (signed in, /login would go on to /search).
		mock.on('getAuthStatus', { logged_in: false, notice_required: false, setup_required: false });
		const events = await liveEvents(page);
		for (const path of ['/login', '/setup', '/welcome']) {
			await go(path);
			await engageBare(page); // the stream starts on the first interaction: none must here
			await expect(page.getByRole('main')).toBeVisible();
			await expect(page.getByRole('banner')).toHaveCount(0);
			await expect(page.getByRole('navigation')).toHaveCount(0);
			// engageBare() waited for the chrome to take the interaction and for the network to settle: a
			// stream the shell was going to start on it would be in requests() by now. Its 30 s idle
			// fallback is out of reach of any wait.
			expect(await events.requests()).toHaveLength(0);
		}
		expect(mock.calls('getEvents')).toHaveLength(0);
	});
});

test.describe('skip link', () => {
	test('is the first stop, hidden until focused, and moves focus to main', async ({
		page,
		go,
		mock
	}) => {
		mock.on('listSavedSearches', []);
		await go('/alerts');
		const skip = page.getByRole('link', { name: 'Skip to main content' });
		// It is in the first paint, before the chrome (top bar) has loaded.
		await expect(skip).toBeAttached();
		// Let the page's own request settle first: its content arriving between Tab and Enter
		// (the Alerts page calls the API on load) made the focus on main flaky.
		await expect(page.getByRole('heading', { name: 'No alerts yet' })).toBeVisible();
		await page.keyboard.press('Tab');
		await expect(skip).toBeFocused();
		await expect(skip).toBeInViewport();
		await page.keyboard.press('Enter');
		await expect(page.locator('main')).toBeFocused();
		await expect(page).toHaveURL(/\/alerts(\?|$)/);
	});
});

for (const [name, themeId, colorMode] of [
	['Riverstone light', 'riverstone-light', 'light'],
	['Riverstone dark', 'riverstone-dark', 'dark']
] as const) {
	test.describe(`axe, ${name}`, () => {
		test.use({ themeId, colorMode });

		for (const width of [1366, 390]) {
			test(`the shell at ${width} px`, async ({ page, go }) => {
				await liveEvents(page);
				await page.setViewportSize({ width, height: 800 });
				await go('/search');
				await expect(page.getByTestId('status-pill')).toHaveAttribute('data-state', 'crawling');
				await expectNoA11yViolations(page);
			});
		}

		test('the open mobile menu', async ({ page, go }) => {
			await page.setViewportSize({ width: 390, height: 800 });
			await go('/search');
			await interact(page, page.getByTestId('menu-button'));
			await page.getByTestId('menu-button').click();
			await expect(nav(page)).toBeVisible();
			await expectNoA11yViolations(page);
		});

		test('the open palette', async ({ page, go }) => {
			await go('/search');
			await interact(page, page.getByTestId('palette-button'));
			await page.getByTestId('palette-button').click();
			await expect(page.getByRole('option', { name: /Go to Alerts/ })).toBeVisible();
			await expectNoA11yViolations(page);
		});

		test('the open overflow menu', async ({ page, go }) => {
			await go('/search');
			await interact(page);
			await page.getByTestId('more-button').click();
			await expect(page.getByRole('menuitem', { name: 'About' })).toBeVisible();
			await expectNoA11yViolations(page);
		});

		test('the not-found page', async ({ page, go }) => {
			await go('/definitely-not-a-page');
			await expect(page.getByRole('heading', { name: 'Page not found' })).toBeVisible();
			await expectNoA11yViolations(page);
		});

		test('the unreachable page', async ({ page, go }) => {
			// Nothing answers (see "a server that never answers" above).
			await page.route('**/api/v1/**', (route) => route.abort('connectionrefused'));
			await go('/search');
			await engage(page);
			await expect(page.getByRole('heading', { name: 'Can’t reach Lodestar' })).toBeVisible();
			await expectNoA11yViolations(page);
		});

		test('the reconnecting banner', async ({ page, go }) => {
			const events = await liveEvents(page);
			await go('/search');
			await expect(page.getByTestId('status-pill')).toHaveAttribute('data-state', 'crawling');
			await events.drop();
			await expect(page.getByTestId('reconnecting-banner')).toBeVisible();
			await expectNoA11yViolations(page);
		});
	});
}

test.describe('sign out', () => {
	for (const width of [1366, 390]) {
		test(`the overflow menu signs out to sign-in at ${width} px, and a reload stays out`, async ({
			page,
			go,
			mock
		}) => {
			let signedIn = true;
			let logouts = 0;
			mock.on('getAuthStatus', (() => ({
				status: 200,
				body: { logged_in: signedIn, notice_required: false, setup_required: false }
			})) as never);
			mock.on('logout', (() => {
				logouts++;
				signedIn = false;
				return { status: 200, body: { ok: true } };
			}) as never);
			await page.setViewportSize({ width, height: 800 });
			await go('/search');
			await interact(page);
			await page.getByTestId('more-button').click();
			await page
				.getByRole('menu', { name: 'More' })
				.getByRole('menuitem', { name: 'Sign out' })
				.click();
			await expect(page).toHaveURL(/\/login/, { timeout: 10_000 });
			await expect(page.getByRole('heading', { name: 'Sign in' })).toBeVisible({
				timeout: 10_000
			});
			expect(logouts).toBe(1);
			await page.reload();
			await expect(page.getByRole('heading', { name: 'Sign in' })).toBeVisible({
				timeout: 10_000
			});
			await expect(page).toHaveURL(/\/login/);
		});
	}

	test('a sign-out the server could not save lands on sign-in, which says so', async ({
		page,
		go,
		mock
	}) => {
		let signedIn = true;
		mock.on('getAuthStatus', (() => ({
			status: 200,
			body: { logged_in: signedIn, notice_required: false, setup_required: false }
		})) as never);
		mock.on('logout', (() => {
			signedIn = false;
			return { status: 500, body: { error: { code: 'sign_out_not_saved', message: 'x' } } };
		}) as never);
		await go('/search');
		await interact(page);
		await page.getByTestId('more-button').click();
		await page
			.getByRole('menu', { name: 'More' })
			.getByRole('menuitem', { name: 'Sign out' })
			.click();
		await expect(page).toHaveURL(/\/login/, { timeout: 10_000 });
		await expect(page.getByText(/Lodestar couldn't save that, so free up disk space/)).toBeVisible({
			timeout: 10_000
		});
		await expect(page.getByLabel('Password')).toBeVisible();
		await expectNoA11yViolations(page);
	});
});
