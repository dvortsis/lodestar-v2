// Dialogs on a small window and in dark themes (visual audit VA-025, VA-030, VA-079, VA-091), on the
// test-only showcase (/dev/ui/overlays) and the command palette. Waits are conditions with a 10 s
// deadline; no fixed sleeps.
import type { Locator, Page } from '@playwright/test';
import { expectNoA11yViolations } from './a11y';
import { liveEvents, openPaletteWithKey } from './support/events-server';
import { applyTheme, expect as baseExpect, test } from './support/test';
import { enlargeRoot, enlargeText } from './support/text-size';

const expect = baseExpect.configure({ timeout: 10_000 });
const PATH = '/dev/ui/overlays';
const GUTTER = 16;

// An animation replaced or removed meanwhile rejects `finished`: it's over too.
const settled = (page: Page) =>
	page.evaluate(() =>
		Promise.all(document.getAnimations().map((a) => a.finished.catch(() => undefined)))
	);

/**
 * The scroller has moved from where it was at the top, and stands still for five frames. The browser
 * animates the End key's scroll, and drops a Home pressed before it's over.
 */
const stopped = (scroller: Locator) =>
	expect
		.poll(() =>
			scroller.evaluate(async (el) => {
				const at = el.scrollTop;
				for (let i = 0; i < 5; i++) {
					await new Promise(requestAnimationFrame);
					if (el.scrollTop !== at) return false;
				}
				return at > 0;
			})
		)
		.toBe(true);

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
	const ask = page.getByRole('button', { name: 'Ask a question' });
	await expect(ask).toBeVisible();
	// The sheet slides in: pressed on the button and let go beside it is no click on it.
	await settled(page);
	await ask.click();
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
				const text = document.createRange();
				text.selectNodeContents(el);
				const t = text.getBoundingClientRect();
				// Its label, on as many lines as it takes, keeps clear of its edges.
				const fits =
					el.scrollWidth <= el.clientWidth &&
					el.scrollHeight <= el.clientHeight &&
					Math.min(t.top - r.top, r.bottom - t.bottom) >= 4;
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

		for (const size of [1, 2])
			test(`every footer button is on screen, text at ${size * 100}%`, async ({ page, go }) => {
				await go(PATH);
				await enlargeText(page, size);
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

		test('a larger default font size keeps every footer button on screen', async ({ page, go }) => {
			await go(PATH);
			await enlargeRoot(page, 2);
			await expectInside(page, await openQuestion(page));
		});

		test('Tab goes through the footer in the order it shows', async ({ page, go }) => {
			await go(PATH);
			const dialog = await openQuestion(page);
			const cancel = dialog.getByRole('button', { name: 'Cancel' });
			// Where a button is in its footer, however far the dialog has scrolled.
			const place = (b: Locator) =>
				b.evaluate((el) => {
					const [r, of] = [el, el.closest('.ls-footer')!].map((e) => e.getBoundingClientRect());
					return { x: r!.x - of!.x, y: r!.y - of!.y };
				});
			await cancel.focus();
			let last = await place(cancel);
			for (const name of ['Until I turn them off', 'For 24 hours', 'For 1 hour']) {
				await page.keyboard.press('Tab');
				const button = dialog.getByRole('button', { name });
				await expect(button).toBeFocused();
				const at = await place(button);
				if (width < 480) expect(at.y).toBeGreaterThan(last.y);
				else expect(at.x).toBeGreaterThan(last.x);
				last = at;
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

test.describe('a stack of buttons in a short window', () => {
	test.use({ viewport: { width: 390, height: 300 } });

	test("the wheel reaches every button, and the text above isn't cut", async ({ page, go }) => {
		await go(PATH);
		await enlargeText(page, 2);
		const dialog = await openQuestion(page);
		// The text keeps its whole height: the dialog scrolls, not a sliver of text inside it.
		const text = dialog.locator('.ls-footer').locator('xpath=preceding-sibling::*[1]');
		expect(await text.evaluate((el) => el.scrollHeight - el.clientHeight)).toBeLessThanOrEqual(0);
		const box = (await dialog.boundingBox())!;
		await page.mouse.move(box.x + box.width / 2, box.y + 20);
		await dialog.evaluate((el) => (el.scrollTop = 0));
		await page.mouse.wheel(0, 5000);
		const last = dialog.getByRole('button', { name: 'For 1 hour' });
		await expect
			.poll(async () => {
				const b = (await last.boundingBox())!;
				return b.y + b.height <= box.y + box.height;
			})
			.toBe(true);
	});
});

/** Text longer than the window, and some that's only read out, at the end of the dialog's body. */
const lengthen = (dialog: Locator) =>
	dialog.locator('.ls-body').evaluate((el) => {
		for (let i = 0; i < 12; i++) {
			const p = document.createElement('p');
			p.textContent = 'What this changes, and what it leaves alone.';
			el.append(p);
		}
		const hidden = document.createElement('span');
		hidden.className = 'sr-only';
		hidden.textContent = 'Read out only';
		el.append(hidden);
	});

for (const [width, height, size] of [
	[390, 400, 2],
	[390, 844, 2],
	[1366, 400, 1]
] as const)
	test.describe(`more text than fits, ${width} x ${height}, text at ${size * 100}%`, () => {
		test.use({ viewport: { width, height } });

		for (const [name, open] of [
			['two buttons', openDialog],
			['four buttons', openQuestion]
		] as const)
			test(`${name}: no blank space under the footer, and the keyboard reaches it all`, async ({
				page,
				go
			}) => {
				await go(PATH);
				await enlargeText(page, size);
				const dialog = await open(page);
				await lengthen(dialog);
				const blank = await dialog.evaluate((el) => {
					el.scrollTop = el.scrollHeight;
					const end = el.querySelector('.ls-footer')!.getBoundingClientRect().bottom;
					const under = el.getBoundingClientRect().bottom - end;
					el.scrollTop = 0;
					return under;
				});
				expect(blank).toBeLessThanOrEqual(2); // the border

				const body = dialog.locator('.ls-body');
				await dialog.getByRole('button', { name: /^Close/ }).focus();
				const stacked = width < 480 && open === openQuestion;
				if (!stacked) {
					await page.keyboard.press('Tab');
					await expect(body).toBeFocused();
					const title = open === openDialog ? 'Remove torrent' : 'Keep these filters?';
					await expect(dialog.getByRole('group', { name: title, exact: true })).toBeFocused();
				}
				// Whichever part scrolls, from where focus is.
				const scroller = stacked ? dialog : body;
				const left = () =>
					scroller.evaluate((el) => el.scrollHeight - el.clientHeight - el.scrollTop);
				expect(await left()).toBeGreaterThan(0);
				await page.keyboard.press('End');
				await stopped(scroller);
				await expect.poll(left).toBeLessThanOrEqual(1);
				await page.keyboard.press('Home');
				await expect.poll(() => scroller.evaluate((el) => el.scrollTop)).toBe(0);
			});
	});

test('a dialog whose body scrolls still opens on its first control', async ({ page, go }) => {
	await page.setViewportSize({ width: 390, height: 220 });
	await go(PATH);
	const dialog = await openDialog(page);
	const body = dialog.locator('.ls-body');
	expect(await body.evaluate((el) => el.scrollHeight - el.clientHeight)).toBeGreaterThan(0);
	await expect(dialog.getByRole('button', { name: 'Close' })).toBeFocused();
	await page.keyboard.press('Tab');
	await expect(body).toBeFocused();
	await expectNoA11yViolations(page);
});

test("a body that fits isn't a Tab stop", async ({ page, go }) => {
	await go(PATH);
	const dialog = await openDialog(page);
	await dialog.getByRole('button', { name: 'Close' }).focus();
	await page.keyboard.press('Tab');
	await expect(dialog.getByRole('textbox')).toBeFocused();
	await expect(dialog.getByRole('group')).toHaveCount(0);
});

test.describe('hidden text in a footer', () => {
	test.use({ viewport: { width: 390, height: 800 } });

	test("isn't a third button", async ({ page, go }) => {
		await go(PATH);
		const dialog = await openDialog(page);
		const row = dialog.locator('.ls-footer');
		const height = (await row.boundingBox())!.height;
		await row.evaluate((el) => {
			const busy = document.createElement('span');
			busy.className = 'sr-only';
			busy.textContent = 'Working';
			el.append(busy);
		});
		expect((await row.boundingBox())!.height).toBe(height);
	});
});

for (const [width, height] of [
	[390, 800],
	[1366, 768]
] as const)
	test.describe(`a toast over a modal, ${width} x ${height}`, () => {
		test.use({ viewport: { width, height } });

		test("is above the backdrop, off the modal's buttons, and closes alone", async ({
			page,
			go
		}) => {
			await go(PATH);
			await page.getByRole('button', { name: 'Open sheet' }).click();
			const sheet = page.getByRole('dialog', { name: 'Filters' });
			const show = sheet.getByRole('button', { name: 'Show results' });
			await show.click();
			const toast = page.getByTestId('toast');
			await expect(toast).toHaveCount(1);
			await settled(page);
			/** Whether the element is what a click at its middle would reach. */
			const onTop = (l: Locator) =>
				l.evaluate((el) => {
					const r = el.getBoundingClientRect();
					const at = document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2);
					return el.contains(at);
				});
			expect(await onTop(show)).toBe(true);
			expect(await onTop(toast)).toBe(true);
			await toast.getByRole('button', { name: 'Dismiss' }).click();
			await expect(toast).toHaveCount(0);
			await expect(sheet).toBeVisible();

			await sheet.getByRole('button', { name: 'Ask a question' }).click();
			const question = page.getByRole('dialog', { name: 'Keep these filters?' });
			await question.getByRole('button', { name: 'Fail' }).click();
			await expect(toast).toHaveCount(1);
			await settled(page);
			for (const b of await question.locator('.ls-footer button').all())
				expect(await onTop(b)).toBe(true);
			await toast.getByRole('button', { name: 'Dismiss' }).click();
			await expect(toast).toHaveCount(0);
			await expect(question).toBeVisible();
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
