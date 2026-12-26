// The settled page a smoke or all-themes check scans and photographs: a still skeleton passes the
// snapshot's stability check (two identical captures, animations disabled), so the shot must
// wait for the page's content, not for its pixels to stop moving.
import type { Page } from '@playwright/test';
import type { RouteCase } from './routes';
import { expect } from './test';

/** Every loading placeholder on the page: a busy region or a skeleton. None is left once settled. */
const placeholders = (page: Page) => page.locator('[aria-busy="true"], [data-testid="skeleton"]');

/**
 * Waits for the route's heading, then its own `ready` condition, then for every loading
 * placeholder to go, each with a deadline of at least 10 s. Fails when the page is the screen that
 * says it isn't there or can't load: a check of an address that doesn't exist checks nothing.
 */
export async function settle(page: Page, route: Pick<RouteCase, 'heading' | 'ready'>) {
	if (route.heading)
		await expect(page.getByRole('heading', { name: route.heading })).toBeVisible({
			timeout: 10_000
		});
	await route.ready?.(page);
	await expect(placeholders(page)).toHaveCount(0, { timeout: 10_000 });
	// That screen loads late, so first wait until the page says anything at all: the app's page, not
	// the static one shown before it starts (src/app.html).
	await expect(page.locator('main:not(#boot-main)').first()).toContainText(/\S/, {
		timeout: 10_000
	});
	expect(
		await page.getByTestId('state-screen').count(),
		`${new URL(page.url()).pathname} is a page that isn’t there, or couldn’t load`
	).toBe(0);
}
