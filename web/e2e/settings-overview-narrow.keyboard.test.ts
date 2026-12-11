// Settings → Overview's order (X-overview-order-narrow, §10.10.2, UI review I12) against the
// OpenAPI mock, by keyboard alone, with axe. Below 1024 px `/settings` shows the search box, Needs
// attention and Start here, then the list of screens, then Changed from default; at 1024 px and up
// the list is the left pane, beside them. At each width the DOM order is the order on screen, and
// Tab goes through the parts in that order, so nothing is reordered by CSS alone (WCAG 1.3.2, 2.4.3).
import type { Page } from '@playwright/test';
import { expectNoA11yViolations } from './a11y';
import { expect as baseExpect, test } from './support/test';
import {
	FIXTURE_INDEX,
	SettingsBackend,
	fixtureValues,
	type MockLike
} from '../src/lib/features/settings/form/testing/e2e-backend';

const expect = baseExpect.configure({ timeout: 10_000 });

type Part = 'search' | 'attention' | 'start' | 'list' | 'changed';

/** The parts on screen: in DOM order, and with each one's box. */
function layout(page: Page) {
	return page.evaluate(() => {
		const shown = (el: Element | null) => (el && el.getClientRects().length > 0 ? el : null);
		const lists = [...document.querySelectorAll('nav[aria-label="Settings sections"]')];
		const found: [Part, Element | null][] = [
			['search', shown(document.querySelector('aside input[type="search"]'))],
			['attention', shown(document.getElementById('overview-attention'))],
			['start', shown(document.getElementById('overview-start'))],
			['list', lists.find((el) => shown(el)) ?? null],
			['changed', shown(document.getElementById('overview-changed'))]
		];
		const parts = found.filter((p): p is [Part, Element] => p[1] !== null);
		parts.sort(([, a], [, b]) =>
			a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING ? -1 : 1
		);
		return {
			lists: lists.filter((el) => shown(el)).length,
			dom: parts.map(([name]) => name),
			box: Object.fromEntries(
				parts.map(([name, el]) => {
					const r = el.getBoundingClientRect();
					return [name, { top: r.top, left: r.left, right: r.right }];
				})
			) as Record<Part, { top: number; left: number; right: number }>
		};
	});
}

/** Which part the focused element is in, or `other`. */
function focusedPart(page: Page) {
	return page.evaluate(() => {
		const el = document.activeElement;
		if (!el || el === document.body) return 'other';
		if (el.matches('input[type="search"]')) return 'search';
		if (el.closest('[data-testid="attention-list"]')) return 'attention';
		if (el.closest('[data-testid="start-list"]')) return 'start';
		if (el.closest('nav[aria-label="Settings sections"]')) return 'list';
		if (el.closest('section[aria-labelledby="overview-changed"]')) return 'changed';
		return 'other';
	});
}

/** Tabs from the search box to the end of Changed from default; the parts in the order reached. */
async function tabOrder(page: Page, kbd: { press: (key: string) => Promise<void> }) {
	await page.getByRole('searchbox').focus();
	const runs: string[] = ['search'];
	for (let i = 0; i < 150; i++) {
		await kbd.press('Tab');
		const part = await focusedPart(page);
		if (part === 'other' && runs.at(-1) === 'changed') break;
		if (part !== runs.at(-1)) runs.push(part);
	}
	return runs;
}

test.describe("keyboard: Settings → Overview's order", () => {
	test.beforeEach(async ({ mock }) => {
		new SettingsBackend(FIXTURE_INDEX, fixtureValues()).attach(mock as unknown as MockLike);
		const on = mock.on.bind(mock) as (id: string, f: unknown) => unknown;
		on('getSystem', () => ({
			status: 200,
			body: {
				address_change: null,
				data: { filesystem_warning: null },
				data_formats: { index: 'v3-t2', rebuild: null, store_schema: 12 },
				diagnostics: { changed: [], logging: null, recent_errors: 0 },
				restart_required: []
			}
		}));
		// One problem, so Needs attention has a link to tab to.
		on('getNetworkCheck', () => ({ status: 200, body: { reachable: false } }));
	});

	async function loaded(page: Page) {
		await expect(page.getByTestId('attention-list').getByRole('link')).toHaveCount(1);
		await expect(page.getByTestId('start-row').first()).toBeVisible();
		await expect(page.getByTestId('changed-row').first()).toBeVisible();
	}

	test('below 1024 px: search, Needs attention, Start here, the list, then Changed', async ({
		page,
		go,
		kbd
	}) => {
		await page.setViewportSize({ width: 390, height: 844 });
		await go('/settings');
		await loaded(page);
		const order = ['search', 'attention', 'start', 'list', 'changed'];
		const got = await layout(page);
		expect(got.lists, 'one list of screens on screen').toBe(1);
		expect(got.dom).toEqual(order);
		// One column: each part sits below the one before it.
		for (let i = 1; i < order.length; i++)
			expect(got.box[order[i] as Part].top).toBeGreaterThan(got.box[order[i - 1] as Part].top);
		expect(await tabOrder(page, kbd)).toEqual(order);
		expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(
			true
		);
		await expectNoA11yViolations(page);
		// The list still opens a screen, and Back returns to the Overview in the same order.
		await page
			.getByRole('navigation', { name: 'Settings sections' })
			.getByRole('link', { name: 'General', exact: true })
			.focus();
		await kbd.press('Enter');
		await expect(page.getByRole('heading', { level: 1, name: 'General' })).toBeVisible();
		await expect(page.getByRole('navigation', { name: 'Settings sections' })).toBeHidden();
		await page.getByRole('link', { name: 'Back to Settings' }).focus();
		await kbd.press('Enter');
		await loaded(page);
		expect((await layout(page)).dom).toEqual(order);
	});

	test('at 1024 px and up: the list is the left pane, read before the Overview', async ({
		page,
		go,
		kbd
	}) => {
		await page.setViewportSize({ width: 1366, height: 900 });
		await go('/settings');
		await loaded(page);
		const got = await layout(page);
		expect(got.lists, 'one list of screens on screen').toBe(1);
		expect(got.dom).toEqual(['search', 'list', 'attention', 'start', 'changed']);
		// Two panes: the search box and the list on the left, the Overview on the right.
		expect(got.box.list.right).toBeLessThanOrEqual(got.box.attention.left);
		expect(got.box.search.right).toBeLessThanOrEqual(got.box.attention.left);
		expect(await tabOrder(page, kbd)).toEqual(['search', 'list', 'attention', 'start', 'changed']);
		await expectNoA11yViolations(page);
	});
});
