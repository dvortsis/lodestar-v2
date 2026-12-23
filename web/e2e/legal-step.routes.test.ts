// The Legal Notice step (owner §2.126, visual audit VA-037), in setup and when it's asked again at
// sign-in, with the real notice and summary: the box and Continue are always in view, the summary
// first, the full text one click away. Waits are conditions with a 10 s deadline.
import { readFileSync } from 'node:fs';
import type { Page } from '@playwright/test';
import { NOTICE_VERSION } from './support/notice';
import { expect as baseExpect, test } from './support/test';
import { enlargeRoot, enlargeText } from './support/text-size';

const expect = baseExpect.configure({ timeout: 10_000 });
const legal = (file: string) =>
	readFileSync(new URL(`../../crates/api/src/legal/${file}`, import.meta.url), 'utf8');
const NOTICE = { version: NOTICE_VERSION, summary: legal('summary.md'), text: legal('notice.md') };

const PAGES = {
	'/setup': { logged_in: false, notice_required: false, setup_required: true },
	'/login': { logged_in: true, notice_required: true, setup_required: false }
};

/** Whether the box and Continue are drawn, whole, inside the window with nothing over them. */
const inView = (page: Page) =>
	page.evaluate(() =>
		['input[name="notice"]', 'button[type="submit"]'].every((s) => {
			const el = document.querySelector(s)!;
			const r = el.getBoundingClientRect();
			const at = document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2);
			const bar = el.closest('[data-testid="legal-bar"]');
			return r.top >= 0 && r.bottom <= innerHeight && !!at && !!bar?.contains(at);
		})
	);

/**
 * Where the first point starts above the bar when the step opens. Left out: a window at 400% zoom,
 * and twice the text where the page's own headings and the sentence before the points fill the room.
 */
const startsInView = (path: string, width: number, height: number, size: number) =>
	height !== 256 &&
	(size === 1 || height === 1100 || (path === '/login' && width >= 390 && height >= 768));

for (const [path, status] of Object.entries(PAGES))
	for (const [width, height] of [
		[320, 568],
		[390, 800],
		[844, 390],
		[320, 256], // WCAG reflow: 1280 x 1024 at 400%
		[1366, 768],
		[1366, 1100]
	] as const)
		// 400% zoom is enough by itself: with twice the text too, the bar scrolls.
		for (const size of height === 256 ? [1] : [1, 2])
			test(`${path} at ${width} x ${height}, text at ${size * 100}%: the box and Continue stay in view`, async ({
				page,
				go,
				mock
			}) => {
				await page.setViewportSize({ width, height });
				mock.on('getAuthStatus', status);
				mock.on('getLegalNotice', NOTICE);
				await go(path);
				await enlargeText(page, size);
				const summary = page.getByRole('region', { name: 'Summary of the Legal Notice' });
				await expect(summary).toBeVisible();
				await expect(summary.getByRole('listitem')).toHaveCount(6);
				await expect.poll(() => inView(page)).toBe(true);
				const bar = page.getByTestId('legal-bar');
				// The box isn't all there is to see: the first point has started above the bar.
				if (startsInView(path, width, height, size)) {
					const y = await summary
						.getByRole('listitem')
						.first()
						.evaluate((li) => {
							const range = document.createRange();
							range.selectNodeContents(li);
							return range.getClientRects()[0]!.bottom;
						});
					expect(y).toBeLessThanOrEqual((await bar.boundingBox())!.y);
				}
				// What takes focus, and the end of the page, are never behind the bar.
				const above = async (y: number) =>
					expect(y).toBeLessThanOrEqual((await bar.boundingBox())!.y);
				await expect
					.poll(async () => {
						const pad = await page.evaluate(() =>
							parseFloat(document.documentElement.style.scrollPaddingBottom)
						);
						return Math.abs(pad - (await bar.boundingBox())!.height);
					})
					.toBeLessThanOrEqual(1);
				expect((await bar.boundingBox())!.height).toBeLessThanOrEqual(height / 2 + 1);
				const open = page.getByRole('button', { name: 'Read the full Legal Notice' });
				await open.focus();
				const at = (await open.boundingBox())!;
				await above(at.y + at.height);
				// Its words fit inside it, on as many lines as they take.
				const words = (await open.locator('span').boundingBox())!;
				expect(words.y).toBeGreaterThanOrEqual(at.y);
				expect(words.y + words.height).toBeLessThanOrEqual(at.y + at.height);
				const heading = page.getByRole('heading', { level: 1 });
				const top = () => heading.evaluate((h) => h.getBoundingClientRect().top + scrollY);
				const before = await top();
				await page.keyboard.press('Enter');
				const full = page.getByRole('region', { name: 'Legal Notice', exact: true });
				await expect(full).toBeInViewport();
				expect(await top()).toBe(before);
				// It's brought in: whole above the bar, or from its top when there's no room for that.
				await expect
					.poll(async () => {
						const [text, edge] = [(await full.boundingBox())!, (await bar.boundingBox())!.y];
						const whole = text.y >= -1 && text.y + text.height <= edge + 1;
						return whole || (text.height > edge && Math.abs(text.y) <= 1);
					})
					.toBe(true);
				await expect.poll(() => inView(page)).toBe(true);
				await page.evaluate(() => scrollTo(0, document.documentElement.scrollHeight));
				await expect.poll(() => inView(page)).toBe(true);
				const end = (await full.boundingBox())!;
				await above(Math.floor(end.y + end.height));
				expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(
					width
				);
			});

for (const [path, status] of Object.entries(PAGES))
	test(`${path} with a larger default font size: the box and Continue stay in view`, async ({
		page,
		go,
		mock
	}) => {
		await page.setViewportSize({ width: 320, height: 568 });
		mock.on('getAuthStatus', status);
		mock.on('getLegalNotice', NOTICE);
		await go(path);
		await enlargeRoot(page, 2);
		await expect(page.getByRole('region', { name: 'Summary of the Legal Notice' })).toBeVisible();
		await expect.poll(() => inView(page)).toBe(true);
		const bar = (await page.getByTestId('legal-bar').boundingBox())!;
		expect(bar.height).toBeLessThanOrEqual(568 / 2 + 1);
	});

for (const [path, status] of Object.entries(PAGES))
	test(`${path}: a late notice moves nothing above it`, async ({ page, go, mock }) => {
		mock.on('getAuthStatus', status);
		let release!: () => void;
		const held = new Promise<void>((r) => (release = r));
		await page.route('**/api/v1/legal/notice', async (route) => {
			await held;
			await route.fulfill({ json: NOTICE });
		});
		await go(path);
		await expect(page.getByText('Loading the Legal Notice')).toBeVisible();
		await page.evaluate(() => document.fonts.ready);
		const heading = page.getByRole('heading', { level: 1 });
		const before = await heading.boundingBox();
		release();
		await expect(page.getByRole('region', { name: 'Summary of the Legal Notice' })).toBeVisible();
		expect(await heading.boundingBox()).toEqual(before);
	});

test('confirming without opening the full text sends the notice version', async ({
	page,
	go,
	mock
}) => {
	mock.on('getAuthStatus', PAGES['/login']);
	mock.on('getLegalNotice', NOTICE);
	mock.on('acceptLegalNotice', () => {
		mock.on('getAuthStatus', { logged_in: true, notice_required: false, setup_required: false });
		return { status: 200, body: { ok: true } };
	});
	await go('/login?next=/search');
	const box = page.getByLabel('I have read the Legal Notice');
	await expect(box).toBeEnabled();
	await expect(box).not.toBeChecked();
	await page.getByRole('button', { name: 'Continue' }).click();
	await expect(page.getByText(/Confirm that you have read the Legal Notice/)).toBeVisible();
	expect(mock.calls('acceptLegalNotice')).toHaveLength(0);
	await expect.poll(() => inView(page)).toBe(true);
	await box.check();
	await page.getByRole('button', { name: 'Continue' }).click();
	await expect(page).toHaveURL(/\/search/);
	expect(mock.calls('acceptLegalNotice')[0]!.postDataJSON()).toEqual({ version: NOTICE_VERSION });
});

test('a failed request in a very short window leaves room to read, and the box in reach', async ({
	page,
	go,
	mock
}) => {
	await page.setViewportSize({ width: 320, height: 256 });
	mock.on('getAuthStatus', PAGES['/login']);
	mock.on('getLegalNotice', NOTICE);
	mock.on('acceptLegalNotice', {
		status: 500,
		body: { error: { code: 'internal', message: 'down' } }
	});
	await go('/login?next=/search');
	const box = page.getByLabel('I have read the Legal Notice');
	await box.check();
	const next = page.getByRole('button', { name: 'Continue' });
	await next.click();
	const bar = page.getByTestId('legal-bar');
	const alert = bar.getByRole('alert');
	await expect(alert).toBeVisible();
	// Above the box and Continue, which share a row.
	const [a, b, c] = await Promise.all([alert, box, next].map((l) => l.boundingBox()));
	expect(a!.y + a!.height).toBeLessThanOrEqual(Math.min(b!.y, c!.y));
	expect((await bar.boundingBox())!.height).toBeLessThanOrEqual(129);
	for (const control of [box, next]) {
		await control.focus();
		await expect(control).toBeInViewport({ ratio: 1 });
	}
});
