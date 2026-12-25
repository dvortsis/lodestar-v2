// A press on a toast leaves what's open below it open (X-toast-over-dialog), on the test-only showcase
// (/dev/ui/overlays). A press is held for 80 ms, as a hand does: what closes on an outside press
// decides 10 ms in. Every other wait is a condition with a 10 s deadline.
import type { Locator, Page } from '@playwright/test';
import { expect as baseExpect, test } from './support/test';

const expect = baseExpect.configure({ timeout: 10_000 });
const HELD = { delay: 80 };

const settled = (page: Page) =>
	page.evaluate(() =>
		Promise.all(document.getAnimations().map((a) => a.finished.catch(() => undefined)))
	);

/** The page with an error toast, which stays until it's dismissed, and nothing open. */
async function withToast(page: Page, go: (path: string) => Promise<unknown>): Promise<Locator> {
	await go('/dev/ui/overlays');
	await page.getByRole('button', { name: 'Open sheet' }).click();
	await page.getByRole('button', { name: 'Show results' }).click();
	const toast = page.getByTestId('toast');
	await expect(toast).toHaveCount(1);
	await settled(page);
	await page.keyboard.press('Escape');
	await expect(page.getByRole('dialog')).toHaveCount(0);
	return toast;
}

interface Layer {
	/** What opens it, and what it is. */
	button: string;
	panel: (page: Page) => Locator;
	/** Something in it that holds focus. */
	field: (panel: Locator) => Locator;
}
const LAYERS: Record<string, Layer> = {
	dialog: {
		button: 'Open dialog',
		panel: (page) => page.getByRole('dialog', { name: 'Remove torrent' }),
		field: (panel) => panel.getByLabel('Reason')
	},
	sheet: {
		button: 'Open sheet',
		panel: (page) => page.getByRole('dialog', { name: 'Filters' }),
		field: (panel) => panel.getByRole('button', { name: 'Show results' })
	},
	popover: {
		button: 'Columns',
		panel: (page) => page.getByRole('dialog', { name: 'Columns' }),
		field: (panel) => panel.getByRole('checkbox')
	},
	menu: {
		button: 'Actions',
		panel: (page) => page.getByRole('menu', { name: 'Torrent actions' }),
		field: (panel) => panel
	}
};

async function open(page: Page, layer: Layer) {
	await page.getByRole('button', { name: layer.button }).click();
	const panel = layer.panel(page);
	await expect(panel).toBeVisible();
	await settled(page);
	await layer.field(panel).focus();
	return panel;
}

/** Open still, once a close that the press began would be over. */
async function expectOpen(page: Page, panel: Locator) {
	await page.evaluate(
		() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))
	);
	await settled(page);
	await expect(panel).toHaveCount(1);
	await expect(panel).toHaveAttribute('data-state', 'open');
}

/** A finger drawn over the page beside everything that's open. The browser makes no click of it. */
async function swipe(page: Page) {
	const cdp = await page.context().newCDPSession(page);
	const touch = (type: 'touchStart' | 'touchMove' | 'touchEnd', y?: number) =>
		cdp.send('Input.dispatchTouchEvent', {
			type,
			touchPoints: y === undefined ? [] : [{ x: 4, y }]
		});
	await touch('touchStart', 40);
	for (const y of [70, 100, 130]) await touch('touchMove', y);
	await touch('touchEnd');
	await cdp.detach();
}

for (const [name, layer] of Object.entries(LAYERS)) {
	test(`a toast over a ${name}: a held press on it leaves the ${name} open`, async ({
		page,
		go
	}) => {
		const toast = await withToast(page, go);
		const panel = await open(page, layer);
		await toast.getByText("Couldn't count the results.").click(HELD);
		await expectOpen(page, panel);
		await layer.field(panel).focus();
		await toast.getByRole('button', { name: 'Dismiss' }).click(HELD);
		await expect(toast).toHaveCount(0);
		await expectOpen(page, panel);
		await expect(layer.field(panel)).toBeFocused();
	});

	test(`a ${name} still closes on a press outside it and on Escape`, async ({ page, go }) => {
		const toast = await withToast(page, go);
		const panel = await open(page, layer);
		await toast.getByText("Couldn't count the results.").click(HELD);
		await page.mouse.click(2, 2, HELD);
		await expect(panel).toHaveCount(0);
		await open(page, layer);
		await page.keyboard.press('Escape');
		await expect(panel).toHaveCount(0);
		await expect(toast).toHaveCount(1);
	});
}

test.describe('by touch', () => {
	test.use({ hasTouch: true });

	for (const [name, layer] of Object.entries(LAYERS))
		test(`a toast over a ${name}: a tap on it leaves the ${name} open`, async ({ page, go }) => {
			const toast = await withToast(page, go);
			const panel = await open(page, layer);
			await toast.getByText("Couldn't count the results.").tap();
			await expectOpen(page, panel);
			await layer.field(panel).focus();
			await toast.getByRole('button', { name: 'Dismiss' }).tap();
			await expect(toast).toHaveCount(0);
			await expectOpen(page, panel);
			await expect(layer.field(panel)).toBeFocused();
			await page.touchscreen.tap(2, 2);
			await expect(panel).toHaveCount(0);
		});

	for (const [name, layer] of Object.entries(LAYERS))
		test(`a swipe outside a ${name}, then a tap on a toast, leaves the ${name} open`, async ({
			page,
			go
		}) => {
			const toast = await withToast(page, go);
			const panel = await open(page, layer);
			for (const on of [
				toast.getByText("Couldn't count the results."),
				toast.getByRole('button', { name: 'Dismiss' })
			]) {
				await swipe(page);
				await expectOpen(page, panel);
				await on.tap();
				await expectOpen(page, panel);
			}
			await expect(toast).toHaveCount(0);
			await page.touchscreen.tap(2, 2);
			await expect(panel).toHaveCount(0);
		});
});
