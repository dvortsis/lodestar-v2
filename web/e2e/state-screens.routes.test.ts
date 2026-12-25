// One screen for "this isn't here" and "can't reach Lodestar" (X-va-page-frame-a; VA-034, 096, 120).
import type { Page } from '@playwright/test';
import { crawlerFixture, overviewFixture } from '../src/lib/features/insights/overview/fixtures';
import {
	SettingsBackend,
	type MockLike
} from '../src/lib/features/settings/form/testing/e2e-backend';
import { crawlerEvent, engage, liveEvents } from './support/events-server';
import type { OpenApiMock } from './mock/openapi-mock';
import { HASH, detail, hit, mockTorrent } from './detail.fixtures';
import { expect as base, test } from './support/test';
import { enlargeText } from './support/text-size';

const expect = base.configure({ timeout: 10_000 });
const screenOf = (page: Page) => page.getByTestId('state-screen');

const MISSING: {
	name: string;
	path: string;
	title: string;
	back: string;
	to: RegExp;
	mock?: (mock: OpenApiMock) => void;
}[] = [
	{
		name: 'an unknown page',
		path: '/zzword',
		title: 'Page not found',
		back: 'Go to Search',
		to: /^\/search/
	},
	{
		name: 'a Help topic',
		path: '/help/zzword',
		title: 'Page not found',
		back: 'Go to Help',
		to: /^\/help$/
	},
	{
		name: 'an Insights stage',
		path: '/insights/zzword?range=30d&zz=1',
		title: 'Page not found',
		back: 'Go to Insights',
		to: /^\/insights\?range=30d$/
	},
	{
		name: 'a Settings screen',
		path: '/settings/zzword',
		title: 'Page not found',
		back: 'Go to Settings',
		to: /^\/settings$/
	},
	{
		name: 'an alert’s address',
		path: '/alerts/zzword',
		title: 'Page not found',
		back: 'Go to Alerts',
		to: /^\/alerts$/
	},
	{
		name: 'a torrent’s address',
		path: '/t/zzword',
		title: 'Page not found',
		back: 'Go to Search',
		to: /^\/search/
	},
	{
		name: 'a deleted alert',
		path: '/alerts/77',
		title: "This alert doesn't exist any more",
		back: 'Back to Alerts',
		to: /^\/alerts(\?|$)/,
		mock: (mock) => {
			mock.error('getSavedSearch', 404, 'saved_search_not_found');
			mock.error('listAlerts', 404, 'saved_search_not_found');
		}
	},
	{
		name: 'a torrent not in the index',
		path: `/t/${'c'.repeat(40)}`,
		title: "This torrent isn't in the index",
		back: 'Back to Search',
		to: /^\/search/,
		mock: (mock) => mock.error('getTorrent', 404, 'torrent_not_found')
	}
];

for (const width of [390, 1366])
	for (const m of MISSING)
		test(`${m.name} that isn’t there, ${width} px`, async ({ page, go, mock }) => {
			await page.setViewportSize({ width, height: 900 });
			m.mock?.(mock);
			await go(m.path);
			const main = page.getByRole('main');
			const heading = main.getByRole('heading', { level: 1 });
			await expect(heading).toHaveText(m.title);
			await expect(page).toHaveTitle(`${m.title} · Lodestar`);
			await expect(screenOf(page)).toHaveCount(1);
			// One step, back to where the reader was.
			const steps = screenOf(page).getByRole('link');
			await expect(steps).toHaveText([m.back]);
			await expect(steps).toHaveAttribute('href', m.to);
			// Nothing of the address, and nothing of the page that isn't there.
			await expect(main).not.toContainText('zzword');
			await expect(main).not.toContainText('c'.repeat(8));
			await expect(main.getByRole('button')).toHaveCount(0);
			await expect(main).not.toContainText('not available in this build');
			// Centred: as much room before the text as after the picture (or the text, on a phone).
			await expect(screenOf(page).locator('img')).toBeVisible();
			const [left, right] = await screenOf(page).evaluate((el) => {
				const boxes = [...el.querySelectorAll('h1, img, a, p')].map((e) => {
					const range = document.createRange();
					range.selectNodeContents(e);
					return (e.matches('h1, p') ? range : e).getBoundingClientRect();
				});
				return [
					Math.min(...boxes.map((b) => b.left)),
					innerWidth - Math.max(...boxes.map((b) => b.right))
				];
			});
			expect(Math.abs(left! - right!)).toBeLessThanOrEqual(2);
		});

/** The server goes: the live stream ends and nothing answers any more. */
async function serverGone(page: Page, events: { drop(): Promise<void> }) {
	await page.route('**/*', (route) => route.abort('connectionrefused'));
	await page.evaluate(() => {
		window.fetch = () => Promise.reject(new TypeError('Failed to fetch'));
	});
	await events.drop();
}
/** How far the title's text is from the middle of the window. */
const offCentre = (page: Page) =>
	screenOf(page).evaluate((el) => {
		const range = document.createRange();
		range.selectNodeContents(el.querySelector('h1')!);
		const box = range.getBoundingClientRect();
		return Math.abs(box.left - (document.documentElement.clientWidth - box.right));
	});
const lost = (page: Page) => page.getByTestId('reconnecting-banner');

for (const width of [390, 1366])
	test(`a page opened while the server is gone says so once, ${width} px`, async ({
		page,
		go,
		mock
	}) => {
		test.setTimeout(60_000);
		await page.setViewportSize({ width, height: 900 });
		mock.on('listSavedSearches', []);
		const events = await liveEvents(page, crawlerEvent());
		await go('/alerts');
		await engage(page);
		await expect(page.getByTestId('status-pill')).toHaveAttribute('data-state', 'crawling');
		await serverGone(page, events);
		// The page that's open stays, with the banner over it.
		await expect(lost(page)).toBeVisible();
		await expect(page.getByRole('heading', { level: 1, name: 'Alerts' })).toBeVisible();

		await page.evaluate(() => {
			const a = document.createElement('a');
			a.href = '/compare';
			document.querySelector('#main')!.append(a);
			a.click();
		});
		await expect(
			page.getByRole('heading', { level: 1, name: 'Can’t reach Lodestar' })
		).toBeVisible();
		await expect(page.getByTestId('offline-status')).toHaveText(/^Trying again in/);
		await expect(lost(page)).toBeHidden();
		// A screen reader finds the message once: the page's, and not the banner's.
		const heard = await page.getByRole('main').ariaSnapshot();
		expect(heard.match(/Can’t reach Lodestar/g)).toHaveLength(1);
		expect(heard).not.toContain('Lost contact');
		// And hears it: the page came without a navigation's title.
		await expect(page.getByRole('main').getByRole('alert')).toContainText('Can’t reach Lodestar');
		// No empty frame where the picture would be, and no room kept for it over the text.
		await expect(screenOf(page).locator('picture, img')).toHaveCount(0);
		const gap = await screenOf(page).evaluate(
			(el) => el.querySelector('h1')!.getBoundingClientRect().top - el.getBoundingClientRect().top
		);
		expect(gap).toBeLessThan(60);
		const [before, after] = await screenOf(page).evaluate((el) => {
			const range = document.createRange();
			range.selectNodeContents(el.querySelector('h1')!);
			const box = range.getBoundingClientRect();
			return [box.left, document.documentElement.clientWidth - box.right];
		});
		expect(Math.abs(before! - after!)).toBeLessThanOrEqual(2);

		// Back on a page that was open, the banner is what says it.
		await page.goBack();
		await expect(page.getByRole('heading', { level: 1, name: 'Alerts' })).toBeVisible();
		await expect(lost(page)).toBeVisible();
		const back = await page.getByRole('main').ariaSnapshot();
		expect(back.match(/Lost contact/g)).toHaveLength(1);
		expect(back).not.toContain('Can’t reach Lodestar');
	});

test('at 200% text a missing page stays inside a phone', async ({ page, go }) => {
	await page.setViewportSize({ width: 320, height: 800 });
	await go('/insights/zzword');
	await expect(screenOf(page)).toBeVisible();
	await enlargeText(page, 2);
	expect(
		await page.evaluate(() => document.documentElement.scrollWidth - innerWidth)
	).toBeLessThanOrEqual(0);
});

test('with illustrations off, the text of a missing page is in the middle', async ({
	page,
	go
}) => {
	await page.setViewportSize({ width: 1366, height: 800 });
	await page.addInitScript(() =>
		localStorage.setItem('lodestar.appearance', JSON.stringify({ illustrations: false }))
	);
	await go('/zzword');
	const heading = screenOf(page).getByRole('heading', { level: 1 });
	await expect(heading).toHaveText('Page not found');
	await expect
		.poll(() =>
			heading.evaluate((el) => {
				const range = document.createRange();
				range.selectNodeContents(el);
				const box = range.getBoundingClientRect();
				return Math.abs(box.left - (document.documentElement.clientWidth - box.right));
			})
		)
		.toBeLessThanOrEqual(2);
	await expect(screenOf(page).locator('img')).toHaveCount(0);
});

for (const path of ['/insights/zzword', '/settings/zzword', '/help/zzword', '/alerts/zzword'])
	test(`going to ${path} inside the app: the title and the focus follow`, async ({
		page,
		go,
		mock
	}) => {
		mock.on('listSavedSearches', []);
		await go('/alerts');
		await expect(page.getByRole('heading', { level: 1, name: 'Alerts' })).toBeVisible();
		await page.evaluate((to) => {
			const a = document.createElement('a');
			a.href = to;
			a.textContent = 'away';
			document.querySelector('#main')!.append(a);
			Object.assign(window, { same: true });
			a.focus();
		}, path);
		await page.keyboard.press('Enter');
		await expect(page.getByRole('heading', { level: 1, name: 'Page not found' })).toBeVisible();
		await expect(page).toHaveTitle('Page not found · Lodestar');
		expect(await page.evaluate(() => 'same' in window)).toBe(true);
		// Said by its title, and the next Tab is the way back.
		await expect(page.locator('#svelte-announcer')).toHaveText('Page not found · Lodestar');
		await expect(page.getByRole('main')).toBeFocused();
		await page.keyboard.press('Tab');
		await expect(screenOf(page).getByRole('link')).toBeFocused();
	});

for (const [name, odd] of [
	['very long', 'zzword'.repeat(300)],
	['with a bracket in its query', 'zzword?range=[30d]&q=[zzword]'],
	['with markup and a right-to-left mark', encodeURIComponent('\u202ezzword<img src=x>"&')]
] as const)
	for (const part of ['', '/constructor', '/insights', '/settings', '/help', '/alerts', '/t'])
		test(`an address ${name} isn’t shown, ${part || 'top level'}`, async ({ page }) => {
			await page.setViewportSize({ width: 320, height: 800 });
			// Not `go()`, which would encode the brackets.
			await page.goto(`${part}/${odd}`);
			await expect(screenOf(page)).toBeVisible();
			expect(await page.locator('body').innerText()).not.toMatch(/zzword|<img/);
			await expect(page).toHaveTitle('Page not found · Lodestar');
			await expect(screenOf(page).getByRole('link')).not.toHaveAttribute('href', /zzword/);
			expect(
				await page.evaluate(() => document.documentElement.scrollWidth - innerWidth)
			).toBeLessThanOrEqual(0);
		});

/** Goes there inside the app, as a link would. */
const visit = (page: Page, to: string) =>
	page.evaluate((href) => {
		const a = document.createElement('a');
		a.href = href;
		document.querySelector('#main')!.append(a);
		a.click();
	}, to);
const said = (page: Page) => page.locator('#svelte-announcer');

for (const m of MISSING.filter((m) => m.path !== '/zzword'))
	for (const how of ['the step back', 'Back'])
		test(`${m.name} that isn’t there leaves its title behind with ${how}`, async ({
			page,
			go,
			mock
		}) => {
			m.mock?.(mock);
			// Alerts and the pages a step back leads to.
			mock.on('listSavedSearches', []);
			mock.on('getInsightsOverview', overviewFixture());
			mock.on('getCrawler', crawlerFixture());
			if (m.path.startsWith('/settings'))
				new SettingsBackend({ sections: [] } as never, []).attach(mock as unknown as MockLike);
			await go('/alerts');
			await expect(page.getByRole('heading', { level: 1, name: 'Alerts' })).toBeVisible();
			await visit(page, m.path);
			await expect(screenOf(page)).toBeVisible();
			await expect(page).toHaveTitle(`${m.title} · Lodestar`);
			if (how === 'Back') await page.goBack();
			else await screenOf(page).getByRole('link').click();
			await expect(screenOf(page)).toHaveCount(0);
			await expect(page).not.toHaveTitle(`${m.title} · Lodestar`);
			await expect(page).toHaveTitle(/Lodestar$/);
			await expect(said(page)).toHaveText(/Lodestar$/);
		});

test('a torrent after one that isn’t there has its own title, and is read out by it', async ({
	page,
	go,
	mock
}) => {
	mockTorrent(mock, detail(), hit());
	mock.on('getTorrent', (request) => {
		const url = request.url();
		if (url.includes(HASH)) return { status: 200, body: detail() };
		return url.includes('c'.repeat(40))
			? { status: 404, body: { error: { code: 'torrent_not_found', message: 'x' } } }
			: { status: 500, body: { error: { code: 'internal', message: 'x' } } };
	});
	const missing = "This torrent isn't in the index · Lodestar";
	await go(`/t/${HASH}`);
	await expect(page).toHaveTitle('Show · Lodestar');
	await visit(page, `/t/${'c'.repeat(40)}`);
	await expect(page).toHaveTitle(missing);
	await page.goBack();
	await expect(page.getByTestId('detail-size')).toBeVisible();
	await expect(page).toHaveTitle('Show · Lodestar');
	await expect(said(page)).not.toHaveText(missing);
	// Nor does one that fails to load keep it.
	await page.goForward();
	await expect(page).toHaveTitle(missing);
	await visit(page, `/t/${'d'.repeat(40)}`);
	await expect(screenOf(page)).toHaveCount(0);
	await expect(page).toHaveTitle('Torrent · Lodestar');
	await expect(said(page)).not.toHaveText(missing);
});

test('a missing alert or torrent is said, as it comes after the navigation', async ({
	page,
	go,
	mock
}) => {
	for (const m of MISSING.filter((m) => m.mock)) {
		m.mock!(mock);
		await go(m.path);
		await expect(page.getByRole('main').getByRole('alert')).toContainText(m.title);
	}
});

/** Fails the chunks whose code has `text`, and says whether one was asked for. */
async function without(page: Page, text: RegExp) {
	const cut: string[] = [];
	await page.route('**/_app/immutable/chunks/*.js', async (route) => {
		const response = await route.fetch();
		const body = await response.text();
		if (!text.test(body)) return route.fulfill({ response, body });
		cut.push(route.request().url());
		return route.abort();
	});
	return cut;
}

test('a deleted alert says so and leads back, even if its screen can’t load', async ({
	page,
	go,
	mock
}) => {
	MISSING.find((m) => m.path === '/alerts/77')!.mock!(mock);
	const cut = await without(page, /state-screen/);
	await go('/alerts/77');
	await expect(
		page.getByRole('heading', { level: 1, name: "This alert doesn't exist any more" })
	).toBeVisible();
	expect(cut.length).toBeGreaterThan(0);
	await expect(
		page.getByRole('main').getByRole('link', { name: 'Back to Alerts' })
	).toHaveAttribute('href', /^\/alerts(\?|$)/);
});

test('without the part that draws the picture, the text is in the middle', async ({ page, go }) => {
	await page.setViewportSize({ width: 1366, height: 800 });
	const cut = await without(page, /data-scene/);
	await go('/zzword');
	await expect(screenOf(page).getByRole('heading', { level: 1 })).toHaveText('Page not found');
	await expect.poll(() => cut.length).toBeGreaterThan(0);
	await expect.poll(() => offCentre(page)).toBeLessThanOrEqual(2);
});

test('in a short, wide window, where there is no picture, the text is in the middle', async ({
	page,
	go
}) => {
	await page.setViewportSize({ width: 1366, height: 560 });
	await go('/zzword');
	await expect(screenOf(page).getByRole('heading', { level: 1 })).toHaveText('Page not found');
	await expect(screenOf(page).locator('img')).toBeHidden();
	expect(await offCentre(page)).toBeLessThanOrEqual(2);
});

test('with illustrations off, the text never moves', async ({ page, go }) => {
	await page.setViewportSize({ width: 1366, height: 800 });
	await page.addInitScript(() => {
		localStorage.setItem('lodestar.appearance', JSON.stringify({ illustrations: false }));
		const seen: number[] = [];
		Object.assign(window, { seen });
		const look = () => {
			const h1 = document.querySelector('[data-testid="state-screen"] h1');
			if (h1) seen.push(Math.round(h1.getBoundingClientRect().left));
			requestAnimationFrame(look);
		};
		requestAnimationFrame(look);
	});
	// The part that draws the picture comes late, if it's asked for: the text must not have waited for it.
	let release = () => {};
	const held = new Promise<void>((done) => (release = done));
	await page.route('**/_app/immutable/chunks/*.js', async (route) => {
		const response = await route.fetch();
		const body = await response.text();
		if (/data-scene/.test(body)) await held;
		await route.fulfill({ response, body });
	});
	await go('/zzword');
	const seen = () => page.evaluate(() => (window as unknown as { seen: number[] }).seen);
	await expect.poll(async () => (await seen()).length).toBeGreaterThan(5);
	release();
	const early = (await seen()).length;
	await expect.poll(async () => (await seen()).length).toBeGreaterThan(early + 30);
	expect(new Set(await seen()).size).toBe(1);
});

test('with the server gone, the plain stand-in isn’t shown before the screen', async ({
	page,
	go,
	mock
}) => {
	mock.on('listSavedSearches', []);
	const events = await liveEvents(page, crawlerEvent());
	await go('/alerts');
	await engage(page);
	await expect(page.getByTestId('status-pill')).toHaveAttribute('data-state', 'crawling');
	await page.evaluate(() => {
		const alerts: Element[] = [];
		Object.assign(window, { alerts });
		new MutationObserver((all) => {
			for (const { addedNodes } of all)
				for (const n of addedNodes)
					if (n instanceof Element)
						for (const a of [n, ...n.querySelectorAll('*')])
							if (a.matches('[role="alert"]')) alerts.push(a);
		}).observe(document.querySelector('#main')!, { childList: true, subtree: true });
	});
	await serverGone(page, events);
	await visit(page, '/compare');
	await expect(page.getByTestId('offline-status')).toHaveText(/^Trying again in/);
	expect(await page.evaluate(() => (window as unknown as { alerts: [] }).alerts.length)).toBe(1);
});

test('with a server that hangs, the page still says so, and only once', async ({
	page,
	go,
	mock
}) => {
	mock.on('listSavedSearches', []);
	await go('/alerts');
	await expect(page.getByRole('heading', { level: 1, name: 'Alerts' })).toBeVisible();
	// The screen's own part never answers; the rest is refused, so the page asked for can't load.
	let release = () => {};
	const held = new Promise<void>((done) => (release = done));
	let asked = '';
	await page.route('**/_app/version.json', (route) => route.abort('connectionrefused'));
	await page.route('**/_app/immutable/nodes/*.js', (route) => route.abort('connectionrefused'));
	await page.route('**/_app/immutable/chunks/*.js', async (route) => {
		const response = await route.fetch();
		const body = await response.text();
		if (!body.includes('reconnecting-banner')) return route.fulfill({ response, body });
		asked = route.request().url();
		await held;
		return route.fulfill({ response, body });
	});
	await visit(page, '/compare');
	const alert = page.getByRole('main').getByRole('alert');
	await expect(page.getByRole('heading', { level: 1, name: 'Can’t reach Lodestar' })).toBeVisible();
	await expect(page.getByTestId('offline-status')).toHaveText(/^Trying again in/);
	expect(asked).not.toBe('');
	// It comes after all: what has been said stays, and isn't said again.
	await alert.evaluate((el) => Object.assign(window, { first: el }));
	release();
	// The page's own import of that part has now settled, and what waited for it has run.
	await page.evaluate(async (url) => {
		await import(url);
		await new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));
	}, asked);
	expect(await alert.evaluate((el) => (window as unknown as { first: Element }).first === el)).toBe(
		true
	);
});

test('a page whose code fails says so in its title, and takes it along', async ({
	page,
	go,
	mock
}) => {
	mock.on('listSavedSearches', []);
	await go('/alerts');
	await expect(page.getByRole('heading', { level: 1, name: 'Alerts' })).toBeVisible();
	await page.route('**/_app/immutable/nodes/*.js', (route) => route.abort());
	await visit(page, '/compare');
	await expect(page.getByRole('heading', { level: 1, name: 'Something went wrong' })).toBeVisible();
	await expect(page).toHaveTitle('Something went wrong · Lodestar');
	// Read out as the navigation ended, before the server had answered: not the page before it.
	await expect(said(page)).toHaveText('Lodestar');
	await page.goBack();
	await expect(page.getByRole('heading', { level: 1, name: 'Alerts' })).toBeVisible();
	await expect(page).toHaveTitle('Alerts · Lodestar');
	await expect(said(page)).toHaveText('Alerts · Lodestar');
});

test('quick moves through a torrent’s page leave Alerts its own title', async ({
	page,
	go,
	mock
}) => {
	mock.on('listSavedSearches', []);
	mock.error('getTorrent', 404, 'torrent_not_found');
	await go('/alerts');
	await expect(page.getByRole('heading', { level: 1, name: 'Alerts' })).toBeVisible();
	for (let time = 0; time < 5; time++) {
		await visit(page, `/t/${'c'.repeat(40)}`);
		await page.waitForURL(/\/t\//);
		await page.evaluate(() => history.back());
		await page.waitForURL(/\/alerts/);
	}
	await expect(page.getByRole('heading', { level: 1, name: 'Alerts' })).toBeVisible();
	await expect(page).toHaveTitle('Alerts · Lodestar');
	await page.waitForLoadState('networkidle');
	expect(await page.title()).toBe('Alerts · Lodestar');
});
