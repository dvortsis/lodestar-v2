// Cards density (S-search-6; §10.4): the same hits and actions as cards, one to three columns by
// the list's width, opening one, and axe.
import { expectNoA11yViolations } from './a11y';
import { body, expect, hits, row, server } from './search-results.fixtures';
import { test } from './support/test';

for (const [width, cols] of [
	[390, 1],
	[760, 2],
	[1600, 3]
] as const) {
	test(`cards at ${width}px lay out in ${cols} column(s)`, async ({ page, mock }) => {
		await page.setViewportSize({ width, height: 900 });
		server(mock, () => body(hits(9)));
		await page.goto('/search?q=lantern&density=cards');
		await expect(row(page, 1)).toBeVisible();
		await expect(row(page, 1).getByTestId(`result-${'a'.repeat(39)}1-size`)).toBeVisible();
		// The raw name differs from the title here, so the tile shows it (as the List does), and the
		// extra line doesn't push the actions out of the tile's fixed height.
		await expect(row(page, 1).getByTestId(`result-${'a'.repeat(39)}1-raw`)).toHaveText(
			'Lantern.Keeper.1.1080p'
		);
		const acts = row(page, 1).locator('.cd-actions');
		await expect(acts.getByRole('button').first()).toBeVisible();
		const [a, r] = [await acts.boundingBox(), await row(page, 1).boundingBox()];
		expect(a!.y + a!.height).toBeLessThanOrEqual(r!.y + r!.height);
		// The title and raw name clip rather than push the actions out (overflow: hidden), so the
		// check that matters is that neither is clipped at this tile height.
		for (const sel of ['.cd-title', '.rr-raw']) {
			const clipped = await row(page, 1)
				.locator(sel)
				.first()
				.evaluate((el) => el.scrollHeight > el.clientHeight);
			expect(clipped, `${sel} is clipped`).toBe(false);
		}
		// Every tile fills its row, whatever it holds: 12 px between them both ways.
		const tiles = await page
			.locator('.cd-tile')
			.evaluateAll((all) => all.map((t) => t.getBoundingClientRect().toJSON() as DOMRect));
		expect(new Set(tiles.map((t) => Math.round(t.height))).size).toBe(1);
		if (cols > 1) expect(Math.round(tiles[1]!.x - tiles[0]!.right)).toBe(12);
		expect(Math.round(tiles[cols]!.y - tiles[0]!.bottom)).toBe(12);
		await expect
			.poll(() =>
				page
					.locator('.cd-row')
					.first()
					.evaluate((el) => getComputedStyle(el).gridTemplateColumns.split(' ').length)
			)
			.toBe(cols);
		await expectNoA11yViolations(page);
	});
}

test('a tile keeps the backfill mark and its words on one line', async ({ page, mock }) => {
	await page.setViewportSize({ width: 390, height: 900 });
	server(mock, () => body(hits(1).map((h) => ({ ...h, flags: ['backfill'] }))));
	await page.goto('/search?q=lantern&density=cards');
	const mark = row(page, 1).getByText('First seen during backfill');
	await expect(mark).toBeVisible();
	const [icon, whole] = [(await mark.locator('svg').boundingBox())!, (await mark.boundingBox())!];
	expect(Math.abs(icon.y + icon.height / 2 - (whole.y + whole.height / 2))).toBeLessThan(2);
	expect(whole.height).toBeLessThan(24);
});

test('a tile opens the drawer with Enter and the density control switches views', async ({
	page,
	mock
}) => {
	await page.setViewportSize({ width: 1600, height: 900 });
	server(mock, () => body(hits(4)));
	await page.goto('/search?q=lantern&density=cards');
	await row(page, 1).focus();
	await page.keyboard.press('Enter');
	await expect(page).toHaveURL(/\/t\//);
	await page.goto('/search?q=lantern&density=cards');
	await expect(row(page, 1)).toBeVisible();
	await page.getByTestId('view-select').selectOption('compact');
	await expect.poll(() => new URL(page.url()).searchParams.get('density')).toBe('compact');
	await expect(page.locator('.cd-row')).toHaveCount(0);
});

test('arrows and j/k move one tile at a time, and the drawer opens the focused tile', async ({
	page,
	mock
}) => {
	await page.setViewportSize({ width: 1600, height: 900 });
	server(mock, () => body(hits(7)));
	await page.goto('/search?q=lantern&density=cards');
	await expect(row(page, 1)).toBeVisible();
	await row(page, 1).focus();
	await page.keyboard.press('ArrowRight');
	await expect(row(page, 2)).toBeFocused();
	await page.keyboard.press('ArrowDown');
	await expect(row(page, 5)).toBeFocused();
	await page.keyboard.press('ArrowLeft');
	await expect(row(page, 4)).toBeFocused();
	await page.keyboard.press('Enter');
	await expect(page).toHaveURL(new RegExp(`/t/${'a'.repeat(39)}4`));
});
