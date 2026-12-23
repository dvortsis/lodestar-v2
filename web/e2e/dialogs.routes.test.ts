// Dialogs on a small window and in dark themes (visual audit VA-025, VA-030, VA-079, VA-091), on the
// test-only showcase (/dev/ui/overlays) and the command palette. Waits are conditions with a 10 s
// deadline; no fixed sleeps.
import type { Locator, Page } from '@playwright/test';
import { expectNoA11yViolations } from './a11y';
import { liveEvents, openPaletteWithKey } from './support/events-server';
import { applyTheme, expect as baseExpect, test } from './support/test';

const expect = baseExpect.configure({ timeout: 10_000 });
const PATH = '/dev/ui/overlays';
const GUTTER = 16;

const settled = (page: Page) =>
	page.evaluate(() => Promise.all(document.getAnimations().map((a) => a.finished)));

async function openDialog(page: Page): Promise<Locator> {
	await page.getByRole('button', { name: 'Open dialog' }).click();
	const dialog = page.getByRole('dialog', { name: 'Remove torrent' });
	await expect(dialog).toBeVisible();
	await settled(page);
	return dialog;
}
/** A question with four answers, opened over the sheet. */
async function openQuestion(page: Page): Promise<Locator> {
	await page.getByRole('button', { name: 'Open sheet' }).click();
	await page.getByRole('button', { name: 'Ask a question' }).click();
	const dialog = page.getByRole('dialog', { name: 'Keep these filters?' });
	await expect(dialog).toBeVisible();
	await settled(page);
	return dialog;
}

/** Each footer button's box, scrolled to first, with whether its label fits inside it. */
async function footer(dialog: Locator) {
	const buttons = dialog.locator('.ls-footer button');
	const out = [];
	for (const b of await buttons.all()) {
		await b.scrollIntoViewIfNeeded();
		out.push(
			await b.evaluate((el) => {
				const r = el.getBoundingClientRect();
				const fits = el.scrollWidth <= el.clientWidth && el.scrollHeight <= el.clientHeight;
				return { left: r.left, right: r.right, top: r.top, bottom: r.bottom, fits };
			})
		);
	}
	return out;
}
async function expectInside(page: Page, dialog: Locator) {
	const { width, height } = page.viewportSize()!;
	const box = (await dialog.boundingBox())!;
	expect(box.x).toBeGreaterThanOrEqual(GUTTER);
	expect(box.x + box.width).toBeLessThanOrEqual(width - GUTTER);
	for (const b of await footer(dialog)) {
		expect(b.left).toBeGreaterThanOrEqual(box.x);
		expect(b.right).toBeLessThanOrEqual(box.x + box.width);
		expect(b.top).toBeGreaterThanOrEqual(0);
		expect(b.bottom).toBeLessThanOrEqual(height);
		expect(b.fits).toBe(true);
	}
}
/** Real labels, the longest in each language (Settings → Logging, the purge dialogs). */
const LONG = {
	en: 'Delete 12,345 torrents found only by The Example Tracker',
	zh: '删除日志文件（12,345 个，1.25 GiB），并从示例跟踪器删除种子'
};

for (const [width, height] of [
	[320, 568],
	[390, 800],
	[390, 400], // the on-screen keyboard is open
	[1366, 768]
] as const)
	test.describe(`dialogs, ${width} x ${height}`, () => {
		test.use({ viewport: { width, height } });

		for (const size of ['100%', '200%'])
			test(`every footer button is on screen, text at ${size}`, async ({ page, go }) => {
				await go(PATH);
				await page.evaluate((s) => (document.documentElement.style.fontSize = s), size);
				const dialog = await openDialog(page);
				await expectInside(page, dialog);
				for (const label of Object.values(LONG)) {
					await dialog
						.locator('.ls-footer button')
						.last()
						.evaluate((el, text) => (el.textContent = text), label);
					await expectInside(page, dialog);
				}
				await page.keyboard.press('Escape');
				await expect(dialog).toHaveCount(0);
				await expectInside(page, await openQuestion(page));
			});

		test('Tab goes through the footer in the order it shows', async ({ page, go }) => {
			await go(PATH);
			const dialog = await openQuestion(page);
			const cancel = dialog.getByRole('button', { name: 'Cancel' });
			await cancel.focus();
			let last = (await cancel.boundingBox())!;
			for (const name of ['Until I turn them off', 'For 24 hours', 'For 1 hour']) {
				await page.keyboard.press('Tab');
				const button = dialog.getByRole('button', { name });
				await expect(button).toBeFocused();
				const box = (await button.boundingBox())!;
				if (width < 480) expect(box.y).toBeGreaterThan(last.y);
				else expect(box.x).toBeGreaterThan(last.x);
				last = box;
			}
		});

		test('the palette keeps its top edge while its list changes', async ({ page, go }) => {
			await liveEvents(page); // the shell's keys are ready once the status pill is live
			await go('/search');
			await expect(page.getByTestId('status-pill')).toHaveAttribute('data-state', 'crawling');
			await openPaletteWithKey(page, () => page.keyboard.press('Control+k'));
			const dialog = page.getByRole('dialog');
			const input = dialog.getByRole('combobox');
			await expect(input).toBeVisible();
			await settled(page);
			const top = (await dialog.boundingBox())!.y;
			expect(Math.abs(top - height * 0.15)).toBeLessThanOrEqual(1);
			const heights = new Set<number>();
			for (const [text, options] of [
				['', /./],
				['set', /set/i],
				['zzzz', null]
			] as const) {
				await input.fill(text);
				if (options) {
					await expect(dialog.getByRole('option').filter({ hasNotText: options })).toHaveCount(0);
					await expect(dialog.getByRole('option').first()).toBeVisible();
				} else await expect(dialog.getByRole('option')).toHaveCount(0);
				const box = (await dialog.boundingBox())!;
				expect(box.y).toBe(top);
				expect(box.y + box.height).toBeLessThanOrEqual(height);
				heights.add(box.height);
			}
			expect(heights.size).toBeGreaterThan(1); // the list did change the dialog's height
		});
	});

/** The mean brightness (0 to 255) of a clip of the page, as it's drawn. */
async function brightness(
	page: Page,
	clip: { x: number; y: number; width: number; height: number }
) {
	const png = (await page.screenshot({ clip })).toString('base64');
	return page.evaluate(async (data) => {
		const img = new Image();
		img.src = `data:image/png;base64,${data}`;
		await img.decode();
		const canvas = new OffscreenCanvas(img.width, img.height);
		const ctx = canvas.getContext('2d')!;
		ctx.drawImage(img, 0, 0);
		const px = ctx.getImageData(0, 0, img.width, img.height).data;
		let sum = 0;
		for (let i = 0; i < px.length; i += 4) sum += (px[i]! + px[i + 1]! + px[i + 2]!) / 3;
		return sum / (px.length / 4);
	}, png);
}

// Riverstone in both modes, and dark themes from the lightest to the blackest page colour.
for (const themeId of [
	'riverstone-light',
	'riverstone-dark',
	'nord-dark',
	'high-contrast-dark',
	'solarized-dark',
	'dracula-dark',
	'rosewood-dark'
])
	test(`a modal dims what's behind it, a second one too: ${themeId}`, async ({ page, go }) => {
		await applyTheme(page, themeId);
		await page.setViewportSize({ width: 390, height: 800 });
		await go(PATH);
		const corner = { x: 0, y: 0, width: 390, height: 60 };
		const before = await brightness(page, corner);
		await page.getByRole('button', { name: 'Open sheet' }).click();
		const sheet = page.getByRole('dialog', { name: 'Filters' });
		await expect(sheet).toBeVisible();
		await settled(page);
		const behind = await brightness(page, corner);
		expect(behind).toBeLessThan(before);
		// The sheet's own top left, which the question doesn't cover.
		const s = (await sheet.boundingBox())!;
		const strip = { x: s.x + 2, y: s.y + s.height - 14, width: 10, height: 10 };
		const lit = await brightness(page, strip);
		expect(lit).toBeGreaterThan(behind);
		await page.getByRole('button', { name: 'Ask a question' }).click();
		const question = page.getByRole('dialog', { name: 'Keep these filters?' });
		await expect(question).toBeVisible();
		await settled(page);
		const dimmed = await brightness(page, strip);
		expect(dimmed).toBeLessThan(lit);
		const q = (await question.boundingBox())!;
		const top = await brightness(page, { x: q.x + 20, y: q.y + 4, width: 60, height: 8 });
		expect(top).toBeGreaterThan(dimmed);
		await expectNoA11yViolations(page);
	});
