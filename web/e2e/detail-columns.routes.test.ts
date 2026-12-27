// X-va-page-frame-b (VA-013, DR-a-14): the torrent page's two columns, its one label width, and
// what they do with long names, print and a zoomed window.
import type { Locator, Page } from '@playwright/test';
import { expectNoA11yViolations } from './a11y';
import { HASH, detail, group, hit, mockTorrent, siblings } from './detail.fixtures';
import { expect, test } from './support/test';
import { enlarge } from './support/text-size';

const LONG =
	'【高清剧集】星际探索之旅第一季全集中英双字幕收藏版.' +
	'Interstellar.Journey.'.repeat(12) +
	'x'.repeat(120);

const box = async (l: Locator) => {
	const b = await l.boundingBox();
	if (!b) throw new Error('not laid out');
	return b;
};
const summary = (page: Page) => page.locator('[data-section="summary"]');
const contents = (page: Page) => page.locator('[data-section="contents"]');
const ready = async (page: Page) => {
	await expect(page.getByTestId('detail-size')).toBeVisible();
	await expect(page.getByLabel('Filter files')).toBeVisible();
	await expect(page.getByTestId('detail-technical')).toBeVisible();
};
const noSideScroll = async (page: Page) =>
	expect(
		await page.evaluate(() => document.documentElement.scrollWidth - innerWidth)
	).toBeLessThanOrEqual(0);

for (const width of [1024, 1366, 1920]) {
	test(`the summary stands at the right at ${width} px, with one label width`, async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width, height: 900 });
		mockTorrent(mock, detail({ dht_peers: 90, dht_seeds: 40 }), hit());
		await go(`/t/${HASH}`);
		await ready(page);
		// Summary, Parsed, the DHT estimate and Technical details; two of them load as their own parts.
		await expect(page.locator('.ls-detail-facts')).toHaveCount(4);
		await page.getByTestId('detail-technical').locator('summary').click();
		const [side, main] = [await box(summary(page)), await box(contents(page))];
		expect(side.x).toBeGreaterThanOrEqual(main.x + main.width + 24);
		expect(Math.abs(side.y - main.y)).toBeLessThanOrEqual(1);
		// A file's size stays near its name.
		expect(main.width).toBeLessThanOrEqual(960);
		// The summary ends where the header's Help does.
		const help = await box(page.locator('header a[href$="/help/torrent"]').last());
		expect(Math.abs(help.x + help.width - (side.x + side.width))).toBeLessThanOrEqual(1);
		// Every list gives its labels the same room.
		const offsets = await page.locator('.ls-detail-facts').evaluateAll((lists) =>
			lists.map((l) => {
				const dd = l.querySelector('dd')!.getBoundingClientRect();
				return Math.round(dd.x - l.getBoundingClientRect().x);
			})
		);
		expect(new Set(offsets).size).toBe(1);
		await noSideScroll(page);
		await expectNoA11yViolations(page);
	});
}

test('the summary is read first, and Tab goes from the header into the contents, all in view', async ({
	page,
	go,
	mock
}) => {
	await page.setViewportSize({ width: 1366, height: 700 });
	mockTorrent(mock, detail(), hit());
	await go(`/t/${HASH}`);
	await ready(page);
	const order = await page
		.locator('.ls-detail [data-section]')
		.evaluateAll((all) => all.map((e) => e.getAttribute('data-section')));
	expect(order[0]).toBe('summary');
	await page.locator('header a[href$="/help/torrent"]').last().focus();
	await page.keyboard.press('Tab');
	await expect(page.getByLabel('Filter files')).toBeFocused();
	// From there to the page's end, whatever has the focus is on top where it stands.
	for (let i = 0; i < 12; i++) {
		const state = await page.evaluate(() => {
			const e = document.activeElement as HTMLElement;
			if (!e.closest('.ls-detail')) return 'left';
			const r = e.getBoundingClientRect();
			const at = document.elementFromPoint(r.x + r.width / 2, r.y + Math.min(r.height / 2, 20));
			return at && (e.contains(at) || at.contains(e))
				? 'seen'
				: `hidden: ${e.outerHTML.slice(0, 120)}`;
		});
		if (state === 'left') break;
		expect(state).toBe('seen');
		await page.keyboard.press('Tab');
	}
});

test('one column below 1024 px, zoomed to 200%, and in print', async ({ page, go, mock }) => {
	mockTorrent(mock, detail(), hit());
	// 683 px is a 1366 px window at 200%.
	await page.setViewportSize({ width: 683, height: 450 });
	await go(`/t/${HASH}`);
	await ready(page);
	const stacked = async () => {
		const [top, below] = [await box(summary(page)), await box(contents(page))];
		expect(top.x).toBe(below.x);
		expect(top.y + top.height).toBeLessThanOrEqual(below.y);
	};
	await stacked();
	await page.setViewportSize({ width: 1023, height: 900 });
	await stacked();
	await page.setViewportSize({ width: 1366, height: 900 });
	await expect.poll(async () => (await box(summary(page))).x).toBeGreaterThan(683);
	await page.emulateMedia({ media: 'print' });
	await stacked();
});

for (const width of [390, 1024, 1366]) {
	test(`long names and 50,000 files stay inside their column at ${width} px`, async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width, height: 900 });
		const files = Array.from({ length: 50_000 }, (_, i) => ({
			path: i < 50 ? `${LONG}/${i} ${LONG}.mkv` : `Show/${i}.mkv`,
			size: 1_000_000 + i,
			attrs: []
		}));
		mockTorrent(
			mock,
			detail({ name: LONG, file_list: files, file_list_total: files.length, files: files.length }),
			hit({ name: LONG, title: '星际探索之旅'.repeat(20), files: files.length })
		);
		mock.on('getTorrentSiblings', {
			...siblings(),
			same_file: group([hit({ hash: 'a'.repeat(40), name: LONG, title: LONG })])
		});
		await go(`/t/${HASH}`);
		await ready(page);
		const row = page.getByRole('treeitem').first();
		await expect(row).toBeVisible();
		await row.click();
		await expect(page.getByRole('treeitem').nth(1)).toBeVisible();
		await noSideScroll(page);
		// The section clips what runs over (content-visibility), so the page's width doesn't tell.
		const differs = page.getByTestId('detail-related-differs').first();
		await differs.scrollIntoViewIfNeeded();
		await expect(differs).toContainText('Interstellar');
		expect(await differs.evaluate((e) => e.scrollWidth - e.clientWidth)).toBeLessThanOrEqual(0);
		const column = await box(contents(page));
		const tree = await box(page.getByRole('tree'));
		expect(tree.x + tree.width).toBeLessThanOrEqual(column.x + column.width + 1);
	});
}

test('the drawer stays one column', async ({ page, go, mock }) => {
	await page.setViewportSize({ width: 1920, height: 900 });
	mockTorrent(mock, detail(), hit());
	await go('/dev/detail');
	await page.getByTestId('open-a').click();
	const drawer = page.getByTestId('drawer');
	await expect(drawer.getByTestId('detail-size')).toBeVisible();
	// The files and what the name says load as parts of their own: each is in before it's measured.
	await expect(drawer.locator('[data-section="parsed"] dl')).toBeVisible();
	await expect(drawer.getByLabel('Filter files')).toBeVisible();
	await expect(drawer.getByTestId('detail-file-tree').getByRole('checkbox').first()).toBeVisible();
	// Read together: the drawer slides in.
	const gap = await drawer.evaluate((d) => {
		const of = (name: string) =>
			d.querySelector(`[data-section="${name}"]`)!.getBoundingClientRect();
		return {
			x: of('contents').x - of('summary').x,
			y: of('contents').y - of('summary').bottom,
			next: of('parsed').y - of('contents').bottom
		};
	});
	expect(gap.x).toBe(0);
	expect(gap.y).toBeGreaterThanOrEqual(24);
	expect(Math.round(gap.next)).toBe(24);
	// The raw name starts clear of the buttons, and the checkbox is on its field's line.
	const at = await drawer.evaluate((d) => {
		const of = (s: string) => d.querySelector(s)!.getBoundingClientRect();
		const middle = (r: DOMRect) => r.y + r.height / 2;
		const row = of('[data-testid="detail-file-tree"] input[type="checkbox"]');
		return {
			name: of('[data-testid="detail-view"]').y - of('[data-testid="detail-actions"]').bottom,
			check: middle(row) - middle(of('[data-testid="detail-file-tree-filter"]'))
		};
	});
	expect(at.name).toBe(16);
	expect(Math.abs(at.check)).toBeLessThan(1);
});

test('with text at 200%, no label runs into its value at 320 px', async ({ page, go, mock }) => {
	await page.setViewportSize({ width: 320, height: 800 });
	await enlarge(page, 2);
	mockTorrent(mock, detail(), hit());
	await go(`/t/${HASH}`);
	await ready(page);
	const over = await summary(page).evaluate((s) =>
		[...s.querySelectorAll('dt')]
			.filter((dt) => dt.scrollWidth > dt.clientWidth)
			.map((dt) => dt.textContent)
	);
	expect(over).toEqual([]);
	await noSideScroll(page);
});
