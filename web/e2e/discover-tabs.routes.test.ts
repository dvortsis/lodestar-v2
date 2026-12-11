// X-dra-discover-tabs (DR-a-17): Discover's type tabs on a 320 px phone. The strip scrolls
// sideways, and its trailing fade says so in every browser and in a still capture, with no tab
// stuck under the fade at the scroll end and the current tab always in view. Against the mock.
import sharp from 'sharp';
import type { Locator, Page } from '@playwright/test';
import { expectNoA11yViolations } from './a11y';
import { expect as baseExpect, test } from './support/test';
import { hit, newest, response, showAdultSettings } from '../src/lib/features/discover/testing';

const expect = baseExpect.configure({ timeout: 10_000 });
test.use({ viewport: { width: 320, height: 800 }, hasTouch: true });

/** The fade's width: `--dsc-fade` in DiscoverPage.svelte, `--spacing` × 10 (2.5 rem). */
const FADE = 40;

type Box = { left: number; right: number };
const rectOf = (l: Locator): Promise<Box> =>
	l.evaluate((el) => {
		const r = el.getBoundingClientRect();
		return { left: r.left, right: r.right };
	});

async function open(page: Page, go: (path: string) => Promise<unknown>, path = '/discover') {
	await go(path);
	await expect(page.getByTestId('discover-newest-total')).toBeVisible();
	// Tab widths change when the web fonts swap in; measure after they have.
	await page.evaluate(() => document.fonts.ready.then(() => undefined));
	return page.getByRole('navigation', { name: 'Type' });
}

/** The strip as RGB pixels, captured the way a screenshot review captures it (animations frozen). */
async function pixels(strip: Locator) {
	const png = await strip.screenshot({ animations: 'disabled', caret: 'hide' });
	const { data, info } = await sharp(png).removeAlpha().raw().toBuffer({ resolveWithObject: true });
	const at = (x: number, y: number) => {
		const i = (y * info.width + x) * 3;
		return [data[i]!, data[i + 1]!, data[i + 2]!];
	};
	return { width: info.width, height: info.height, at };
}

test.beforeEach(({ mock }) => {
	mock.on('getSettings', showAdultSettings(false));
	mock.on('getDiscover', response({ newest: newest({ hits: [hit(1)], total: 1 }) }));
});

test.describe('Discover tabs at 320 px', () => {
	test('the strip shows that it scrolls, with a fade that needs no animation', async ({
		page,
		go
	}) => {
		const strip = await open(page, go);
		expect(await strip.evaluate((el) => el.scrollWidth > el.clientWidth)).toBe(true);
		// Nothing animates the fade, so a browser without scroll-driven animations shows it too.
		expect(await strip.evaluate((el) => el.getAnimations().length)).toBe(0);

		// Frozen like a review screenshot, the strip's trailing edge still differs from the same
		// strip with its mask removed. The fade is 40 px and the widest run with no label text in it
		// is 28 px (two tabs' padding and the gap), so some text is always under the fade.
		const faded = await pixels(strip);
		await page.addStyleTag({ content: '.dsc-tabs-box { mask-image: none !important; }' });
		const plain = await pixels(strip);
		expect(plain.width).toBe(faded.width);
		const diff = (x0: number, x1: number) => {
			let most = 0;
			for (let y = 0; y < faded.height - 1; y++)
				for (let x = x0; x < x1; x++) {
					const [a, b] = [faded.at(x, y), plain.at(x, y)];
					for (let c = 0; c < 3; c++) most = Math.max(most, Math.abs(a[c]! - b[c]!));
				}
			return most;
		};
		expect(diff(faded.width - FADE, faded.width)).toBeGreaterThan(16);
		// The strip's bottom rule is never faded: it runs the full width.
		const y = faded.height - 1;
		expect(faded.at(faded.width - 1, y)).toEqual(faded.at(0, y));

		// Every tab is in the accessibility tree, off-screen ones included.
		await expect(strip.getByRole('link')).toHaveCount(12);
		await expectNoA11yViolations(page);
	});

	test('at the scroll end the last tab clears the fade', async ({ page, go }) => {
		const strip = await open(page, go);
		await strip.evaluate((el) => el.scrollTo({ left: el.scrollWidth, behavior: 'instant' }));
		await expect
			.poll(() => strip.evaluate((el) => el.scrollLeft + el.clientWidth >= el.scrollWidth - 1))
			.toBe(true);
		const box = await rectOf(strip);
		const last = await rectOf(page.getByTestId('discover-tab-other'));
		expect(last.right).toBeLessThanOrEqual(box.right - FADE + 0.5);
		expect(last.left).toBeGreaterThanOrEqual(box.left - 0.5);
	});

	test('a link to a tab past the edge opens with that tab in view', async ({ page, go }) => {
		const strip = await open(page, go, '/discover?type=other');
		const current = page.getByTestId('discover-tab-other');
		await expect(current).toHaveAttribute('aria-current', 'page');
		const box = await rectOf(strip);
		await expect
			.poll(async () => (await rectOf(current)).right)
			.toBeLessThanOrEqual(box.right - FADE + 0.5);
		expect((await rectOf(current)).left).toBeGreaterThanOrEqual(box.left - 0.5);
		// Only the strip scrolled, not the page.
		expect(await page.evaluate(() => [window.scrollX, window.scrollY])).toEqual([0, 0]);
	});

	test('Tab reaches every tab and shows each whole', async ({ page, go }) => {
		const strip = await open(page, go);
		const box = await rectOf(strip);
		await page.getByTestId('discover-tab-all').focus();
		for (let i = 0; i < 11; i++) {
			await page.keyboard.press('Tab');
			const focused = page.locator('.dsc-tab:focus-visible');
			await expect(focused).toHaveCount(1);
			await expect
				.poll(async () => (await rectOf(focused)).right)
				.toBeLessThanOrEqual(box.right + 0.5);
			expect((await rectOf(focused)).left).toBeGreaterThanOrEqual(box.left - 0.5);
		}
		await expect(page.getByTestId('discover-tab-other')).toBeFocused();
		// While a tab has keyboard focus the strip isn't faded, so its label and ring keep contrast.
		expect(await strip.evaluate((el) => getComputedStyle(el).maskImage)).toBe('none');
	});
});

test.describe('Discover tabs where they fit', () => {
	test.use({ viewport: { width: 1920, height: 1080 }, hasTouch: false });

	test('nothing scrolls and no tab sits under the fade', async ({ page, go }) => {
		const strip = await open(page, go);
		expect(await strip.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
		const box = await rectOf(strip);
		const last = await rectOf(page.getByTestId('discover-tab-other'));
		expect(last.right).toBeLessThanOrEqual(box.right - FADE + 0.5);
	});
});
