// Design review M8-DR-a, DR-a-01 and DR-a-03: the detail swarm table at 320 px and the log viewport
// on a phone (docs/review/v1/early/findings.md).
import { expectNoA11yViolations } from './a11y';
import { HASH, detail, mockTorrent } from './detail.fixtures';
import { liveLogs, logLine } from './logs.stream';
import type { Page } from '@playwright/test';
import type { OpenApiMock } from './mock/openapi-mock';
import { expect, test } from './support/test';

test('DR-a-01: the tracker table scroller takes keyboard focus at 320 px', async ({
	page,
	go,
	mock
}) => {
	await page.setViewportSize({ width: 320, height: 800 });
	mockTorrent(
		mock,
		detail({
			swarm_trackers: [
				{
					url: 'udp://tracker.alpha.invalid:6969/announce',
					at: 1_700_100_000,
					seeders: 80,
					leechers: 3,
					completed: 1200
				}
			]
		})
	);
	await go(`/t/${HASH}`);
	await expect(page.getByTestId('detail-swarm-tracker')).toBeVisible();
	await expectNoA11yViolations(page);
	// A keyboard reaches the region by name, and nothing needs a sideways scroll at this width.
	const region = page.getByRole('region', { name: /trackers/i });
	await region.focus();
	await expect(region).toBeFocused();
	expect(await region.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
});

async function mockLogs(page: Page, mock: OpenApiMock, count = 30) {
	await liveLogs(page);
	mock.on('getLogHistory', {
		lines: Array.from({ length: count }, (_, i) => logLine(count - i)),
		more: false,
		next_cursor: null,
		unreadable: 0
	});
	// What the review saw: the identifying-data banner and the debug-level notes both on.
	mock.on('getLogCatalog', {
		events: [{ component: 'dht', current: true, level: 'debug' }],
		kinds: [{ kind: 'hash', identifying: true, opt_in: false, until: -1 }],
		now: 1_700_000_000,
		outputs: [],
		presets: { verbosity: 'detailed', data: 'full' }
	} as never);
}

for (const width of [320, 390, 600]) {
	test(`DR-a-03: the log viewport is at least eight rows tall at ${width} px`, async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width, height: 800 });
		await mockLogs(page, mock);
		await go('/logs');
		await page.getByLabel('Minimum level').selectOption('debug');
		await expect(page.getByText('Turn off now').first()).toBeVisible();
		const list = page.getByRole('listbox');
		await expect(list).toBeVisible();
		const box = await list.boundingBox();
		expect(box!.height).toBeGreaterThanOrEqual(8 * 44);
		// The chips stay behind Filters, which a keyboard opens.
		const chip = page.getByRole('button', { name: 'dht', exact: true });
		await expect(chip).toBeHidden();
		const filters = page.getByRole('button', { name: 'Filters', exact: true });
		// Tab from the filter field reaches it, so the tab order is proven too.
		await page.getByLabel('Filter text').focus();
		await page.keyboard.press('Tab');
		await expect(filters).toBeFocused();
		await page.keyboard.press('Enter');
		await expect(filters).toHaveAttribute('aria-expanded', 'true');
		await expect(chip).toBeVisible();
		await chip.focus();
		await page.keyboard.press('Space');
		await expect(chip).toHaveAttribute('aria-pressed', 'true');
		await expect(page.getByRole('button', { name: 'Filters, 1 active' })).toBeVisible();
	});
}

// The list stays virtualised on a phone: with thousands of lines it scrolls inside its own box,
// renders a bounded number of rows and follows the newest line.
for (const width of [320, 390, 600]) {
	test(`DR-a-03: a long log scrolls inside a bounded list at ${width} px`, async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width, height: 800 });
		await mockLogs(page, mock, 2000);
		await go('/logs');
		const list = page.getByRole('listbox');
		await expect(list).toBeVisible();
		await expect
			.poll(() => list.evaluate((el) => el.scrollHeight > el.clientHeight), { timeout: 10_000 })
			.toBe(true);
		expect(await page.getByRole('option').count()).toBeLessThan(100);
		await expect
			.poll(() => list.evaluate((el) => el.scrollHeight - el.scrollTop - el.clientHeight < 8), {
				timeout: 10_000
			})
			.toBe(true);
	});
}

// From 640 px nothing changes: no Filters button, every control shown in its original order, and
// the page doesn't grow a scrollbar.
for (const [width, height] of [
	[640, 800],
	[1024, 768],
	[1366, 768]
]) {
	test(`DR-a-03: the log toolbar is unchanged at ${width} px`, async ({ page, go, mock }) => {
		await page.setViewportSize({ width, height });
		await mockLogs(page, mock);
		await go('/logs');
		await expect(page.getByRole('listbox')).toBeVisible();
		await expect(page.getByRole('button', { name: 'Filters', exact: true })).toBeHidden();
		await expect(page.getByRole('button', { name: 'dht', exact: true })).toBeVisible();
		const names = await page
			.getByRole('toolbar')
			.getByRole('button')
			.evaluateAll((els) => els.map((e) => (e.textContent ?? '').trim()).filter(Boolean));
		expect(names.filter((n) => n !== 'Filters')).toEqual([
			'Local time',
			'Wrap lines',
			'Pause',
			'Load earlier',
			'Copy visible',
			'Download visible'
		]);
		const overflow = await page.evaluate(
			() => document.documentElement.scrollHeight - window.innerHeight
		);
		expect(overflow).toBeLessThanOrEqual(0);
	});
}
