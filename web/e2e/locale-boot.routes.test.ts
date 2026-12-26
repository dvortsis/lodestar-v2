// A saved language and time zone apply on a fresh load, with no visit to Language & region.
import type { Page } from '@playwright/test';
import { body, hashOf, hits, server } from './search-results.fixtures';
import { liveEvents } from './support/events-server';
import { expect as baseExpect, test } from './support/test';

const expect = baseExpect.configure({ timeout: 10_000 });

/** Presses a key until `ready` holds: the first press can land before the app's listeners exist. */
async function nudge(page: Page, ready: () => Promise<boolean>) {
	await expect(async () => {
		await page.keyboard.press('Shift');
		expect(await ready()).toBe(true);
	}).toPass({ timeout: 15_000 });
}
const field = (value: unknown) => ({
	value,
	env: null,
	read_only: false,
	restart_required: false,
	source: 'db' as const
});

test('a saved zh language shows zh after a reload', async ({ page, go, mock }) => {
	await liveEvents(page);
	mock.on('getSettings', {
		section: 'preferences',
		revision: 1,
		restart_required: [],
		fields: {
			language: field('zh'),
			time_zone: field('Asia/Tokyo'),
			first_day_of_week: field('sunday')
		}
	});
	await go('/search');
	// The saved values are fetched on the first interaction.
	await nudge(page, () =>
		page
			.locator('html')
			.getAttribute('lang')
			.then((l) => l === 'zh')
	);
	await expect
		.poll(() => page.evaluate(() => JSON.parse(localStorage.getItem('lodestar.region') ?? '{}')))
		.toMatchObject({ language: 'zh', timeZone: 'Asia/Tokyo', firstDay: 'sunday' });
	// The server never answers on the reload, so only the cached hint can show zh (before any fetch).
	await page.route('**/api/v1/settings/preferences', () => new Promise<void>(() => {}));
	await page.reload();
	await expect(page.locator('html')).toHaveAttribute('lang', 'zh');
});

// The first visit follows the browser; a saved language beats it, both ways.
for (const [browser, saved, lang, title] of [
	['zh-CN', null, 'zh', '搜索'],
	['en-US', null, 'en', 'Search'],
	['fr-FR', null, 'en', 'Search'],
	['zh-CN', 'en', 'en', 'Search'],
	['en-US', 'zh', 'zh', '搜索']
] as const)
	test.describe(`a ${browser} browser, saved language: ${saved ?? 'none'}`, () => {
		test.use({ locale: browser });
		test(`shows ${lang}`, async ({ page, go }) => {
			await liveEvents(page);
			if (saved)
				await page.addInitScript((language) => {
					localStorage.setItem('lodestar.region', JSON.stringify({ language }));
				}, saved);
			await go('/search');
			await expect(page.locator('html')).toHaveAttribute('lang', lang);
			await expect(page.locator('h1')).toHaveText(title);
			await expect(page).toHaveTitle(`${title} · Lodestar`);
		});
	});

// 2026-10-22 23:30 UTC is already the 23rd in Tokyo and still the 22nd in Los Angeles.
const AT = Date.UTC(2026, 9, 22, 23, 30) / 1000;
for (const [zone, day] of [
	['Asia/Tokyo', 'Oct 23, 2026, 08:30'],
	['America/Los_Angeles', 'Oct 22, 2026, 16:30']
] as const) {
	test(`a saved time zone (${zone}) sets a visible timestamp`, async ({ page, go, mock }) => {
		await liveEvents(page);
		mock.on('getSettings', {
			section: 'preferences',
			revision: 1,
			restart_required: [],
			fields: { language: field(''), time_zone: field(zone), first_day_of_week: field('auto') }
		});
		server(mock, () =>
			body(
				hits(1).map((h) => ({ ...h, discovered_at: AT })),
				{ total: 1 }
			)
		);
		await go('/search?q=lantern');
		// The saved values are fetched on the first interaction and cached; the next load shows them.
		await nudge(page, () =>
			page.evaluate((z) => localStorage.getItem('lodestar.region')?.includes(z) ?? false, zone)
		);
		await page.reload();
		const when = page.getByTestId(`result-${hashOf(1)}-discovered`).locator('time');
		await expect(when).toHaveAttribute('title', day);
	});
}
