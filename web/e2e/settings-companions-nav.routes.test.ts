// Companions in the Settings navigation (X-dra-companions-nav, DR-a-22, §10.10.2) against the
// OpenAPI mock: when `/system` says companions are off for this run (its Companions row `off` with
// no count), the navigation and Settings find leave the screen out, and a direct link to it still
// opens the screen's own explanation. Companions on with none installed keep the entry.
import { expectNoA11yViolations } from './a11y';
import { expect as baseExpect, test } from './support/test';
import {
	FIXTURE_INDEX,
	SettingsBackend,
	fixtureValues,
	type MockLike
} from '../src/lib/features/settings/form/testing/e2e-backend';
import type { OpenApiMock } from './mock/openapi-mock';

const expect = baseExpect.configure({ timeout: 10_000 });

type Json = Record<string, unknown>;

/** `GET /system` as the mock's documented example, with one Companions row. */
function systemWith(mock: OpenApiMock, count: number | null): Json {
	const example = mock.operations.find((o) => o.id === 'getSystem')?.example?.body as Json;
	const others = ((example.connections as Json[] | undefined) ?? []).filter(
		(c) => c.kind !== 'companions'
	);
	const companions = {
		count,
		kind: 'companions',
		last_checked_at: null,
		settings: 'companions',
		state: 'off'
	};
	return { ...example, connections: [...others, companions] };
}

function serve(mock: OpenApiMock, count: number | null) {
	new SettingsBackend(FIXTURE_INDEX, fixtureValues()).attach(mock as unknown as MockLike);
	const on = mock.on.bind(mock) as (id: string, f: unknown) => unknown;
	on('getSystem', () => ({ status: 200, body: systemWith(mock, count) }));
	on('getNetworkCheck', () => ({ status: 200, body: { reachable: true } }));
	on('listCompanions', () => ({
		status: 503,
		body: {
			error: {
				code: 'companions_unavailable',
				message: "Companions aren't available in this process."
			}
		}
	}));
}

test.describe('Settings: Companions while they are off for this run', () => {
	test.use({ viewport: { width: 1440, height: 900 } });

	test('the navigation leaves Companions out', async ({ mock, page, go }) => {
		serve(mock, null);
		await go('/settings/crawler');
		const nav = page.getByRole('navigation', { name: 'Settings sections' });
		await expect(nav.getByRole('link', { name: 'Crawler' })).toBeVisible();
		await expect(nav.getByRole('link', { name: 'Companions' })).toHaveCount(0);
		await expectNoA11yViolations(page);
	});

	test('Settings find doesn’t offer it', async ({ mock, page, go }) => {
		serve(mock, null);
		await go('/settings/crawler');
		const nav = page.getByRole('navigation', { name: 'Settings sections' });
		await expect(nav.getByRole('link', { name: 'Companions' })).toHaveCount(0);
		const box = page.getByLabel('Find a setting');
		await box.click();
		// The search loads on focus; type until its answer (results or none) is announced.
		await expect(async () => {
			await box.fill('');
			await box.fill('companions');
			await expect(
				page.getByTestId('find-list').or(page.getByText(/No setting matches/).last())
			).toBeVisible({ timeout: 1_000 });
		}).toPass({ timeout: 15_000 });
		await expect(page.getByRole('option').filter({ hasText: 'Crawling › Companions' })).toHaveCount(
			0
		);
	});

	test('a direct link opens the screen’s explanation, not a missing page', async ({
		mock,
		page,
		go
	}) => {
		serve(mock, null);
		await go('/settings/companions');
		await expect(
			page.getByText('Companions are switched off in this copy of Lodestar.')
		).toBeVisible();
		await expect(page.getByRole('heading', { level: 1, name: 'Companions' })).toBeVisible();
	});
});

test.describe('Settings: Companions on, none installed', () => {
	test.use({ viewport: { width: 1440, height: 900 } });

	test('the navigation keeps Companions', async ({ mock, page, go }) => {
		serve(mock, 0);
		await go('/settings/crawler');
		const nav = page.getByRole('navigation', { name: 'Settings sections' });
		await expect(nav.getByRole('link', { name: 'Crawler' })).toBeVisible();
		await expect(nav.getByRole('link', { name: 'Companions' })).toBeVisible();
	});
});
