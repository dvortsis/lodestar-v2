// Insights overview with no pointer: the bar, range arrows, Compare, a strip link, a table and a
// drill-through, all from the keyboard.
import { crawlerFixture, overviewFixture } from '../src/lib/features/insights/overview/fixtures';
import { expect, test } from './support/test';

test('keyboard-only: bar, range, compare, strip, table and drill-through', async ({
	page,
	mock,
	go,
	kbd
}) => {
	mock.on('getInsightsOverview', overviewFixture());
	mock.on('getCrawler', crawlerFixture());
	await go('/insights');
	await expect(page.getByTestId('insights-kpis')).toBeVisible();

	// Range: one tab stop on the checked radio; arrows move and select.
	await kbd.tabTo(page.getByRole('radio', { name: '7 d' }));
	await kbd.press('ArrowRight');
	await expect(page).toHaveURL(/range=30d/);
	await expect(page.getByRole('radio', { name: '30 d' })).toBeFocused();

	// Compare toggle.
	await kbd.tabTo(page.getByTestId('insights-compare'));
	await kbd.press('Space');
	await expect(page).toHaveURL(/compare=1/);

	// A strip link moves focus to its level's heading. The numbers are asked for again after each
	// change, and until they are in, there is no strip: Tab would run past its place.
	const strip = page.getByTestId('insights-stage-fetch');
	await expect(strip).toBeVisible();
	await kbd.tabTo(strip);
	await kbd.press('Enter');
	await expect(page.locator('#insights-funnel-heading')).toBeFocused();

	// View as table: the next stop after the heading. The level is a chunk of its own, so the heading
	// can have the focus before the panel is drawn, and Tab would go once round the page to reach it.
	const toggle = page.getByTestId('insights-funnel-panel-toggle');
	await expect(toggle).toBeVisible();
	expect(await kbd.tabTo(toggle)).toBe(1);
	await kbd.press('Enter');
	await expect(toggle).toHaveAttribute('aria-expanded', 'true');

	// A drill-through is a real link.
	const link = page.getByTestId('insights-funnel-stored').locator('a');
	await kbd.tabTo(link);
	await kbd.press('Enter');
	await expect(page).toHaveURL(/\/insights\/understand\?range=30d$/);
	expect(await kbd.pointerEvents()).toEqual([]);
});

test('keyboard-only: an arrow on intensity keeps focus in the group', async ({
	page,
	mock,
	go,
	kbd
}) => {
	mock.on('getInsightsOverview', overviewFixture());
	mock.on('getCrawler', crawlerFixture());
	mock.on('patchCrawler', crawlerFixture({ intensity: 'aggressive' }));
	await go('/insights');
	await expect(page.getByTestId('insights-kpis')).toBeVisible();
	await kbd.tabTo(page.getByRole('radio', { name: 'Balanced' }));
	mock.on('getCrawler', crawlerFixture({ intensity: 'aggressive' }));
	await kbd.press('ArrowRight');
	await expect.poll(() => mock.calls('patchCrawler').length).toBe(1);
	await expect.poll(() => mock.calls('getCrawler').length).toBeGreaterThan(1);
	await expect(page.getByRole('radio', { name: 'Aggressive' })).toBeFocused();
	await expect(page.getByRole('radio', { name: 'Aggressive' })).toBeChecked();
});
