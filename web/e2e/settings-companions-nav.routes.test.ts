// DR-a-22 (§10.10.2: a screen that can't act isn't in the navigation) against the OpenAPI mock.
// While companions are off in this process (`503 companions_unavailable`), Companions is left out
// of the Settings navigation and Settings search (the command palette's Settings entries use the
// same index; find.test.ts), and its URL still opens the screen, which says why. While they're on,
// both offer it. Waits are conditions only. (Named `.routes.test.ts` so the `core` project picks it up.)
import type { Page } from '@playwright/test';
import { expectNoA11yViolations } from './a11y';
import type { OpenApiMock } from './mock/openapi-mock';
import { expect as baseExpect, test } from './support/test';
import {
	FIXTURE_INDEX,
	SettingsBackend,
	fixtureValues,
	type MockLike
} from '../src/lib/features/settings/form/testing/e2e-backend';

const expect = baseExpect.configure({ timeout: 10_000 });

const navigation = (page: Page) => page.getByRole('navigation', { name: 'Settings sections' });
const switchedOff = 'Companions are switched off in this copy of Lodestar.';
const off = (mock: OpenApiMock) =>
	mock.error('listCompanions', 503, 'companions_unavailable', "Companions aren't available.");

/** Types into Settings search and waits until it has answered (results, or none). */
async function find(page: Page, query: string) {
	const box = page.getByRole('searchbox');
	await box.click();
	await page.getByRole('combobox').fill(query);
	await expect(
		page
			.getByTestId('find-list')
			.or(page.getByText(`No setting matches “${query}”.`))
			.first()
	).toBeVisible();
}
const screenResult = (page: Page) =>
	page.getByTestId('find-option').filter({ hasText: 'Crawling › Companions' });

test.describe('Settings → Companions in the navigation (DR-a-22)', () => {
	test.use({ viewport: { width: 1440, height: 900 } });

	test.beforeEach(({ mock }) => {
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
		on('getNetworkCheck', () => ({ status: 200, body: { reachable: true } }));
	});

	test('while companions are off, the navigation and Settings search leave Companions out', async ({
		page,
		go,
		mock
	}) => {
		off(mock);
		await go('/settings');
		const nav = navigation(page);
		await expect(nav.getByRole('link', { name: 'Crawler' })).toBeVisible();
		// The navigation shows at once; Companions goes once the check answers.
		await expect(nav.getByRole('link', { name: 'Companions' })).toHaveCount(0);
		await expect(nav.getByRole('link', { name: 'Jobs' })).toBeVisible();
		await find(page, 'companions');
		await expect(screenResult(page)).toHaveCount(0);
		await expectNoA11yViolations(page);
	});

	test('while companions are off, a direct link still opens the screen and says why', async ({
		page,
		go,
		mock
	}) => {
		off(mock);
		await go('/settings/companions');
		await expect(page.getByRole('heading', { level: 1, name: 'Companions' })).toBeVisible();
		await expect(page.getByText(switchedOff)).toBeVisible();
		await expect(navigation(page).getByRole('link', { name: 'Crawler' })).toBeVisible();
		await expect(navigation(page).getByRole('link', { name: 'Companions' })).toHaveCount(0);
		await expectNoA11yViolations(page);
	});

	test('while companions are on, the navigation and Settings search offer it', async ({
		page,
		go,
		mock
	}) => {
		await go('/settings');
		const link = navigation(page).getByRole('link', { name: 'Companions' });
		await expect(link).toBeVisible();
		// Still there once the check has answered.
		await expect.poll(() => mock.calls('listCompanions').length).toBeGreaterThan(0);
		await find(page, 'companions');
		await expect(screenResult(page)).toHaveCount(1);
		await page.getByRole('combobox').fill('');
		await link.click();
		await expect(page).toHaveURL(/\/settings\/companions/);
		await expect(page.getByRole('heading', { level: 1, name: 'Companions' })).toBeVisible();
		await expect(page.getByText(switchedOff)).toHaveCount(0);
	});
});
