// X-va-large-text, the Settings points of the visual review: no item stays half under its group's
// heading in the list of screens, the event search has a label to see, and a locked field looks locked.
import type { Page } from '@playwright/test';
import { expectNoA11yViolations } from './a11y';
import { mockAllSettings } from './support/settings-screens';
import { expect as base, test } from './support/test';
import { enlargeText } from './support/text-size';

const expect = base.configure({ timeout: 10_000 });

/** The heading at the list's top, whether it has its line, and the items cut off by it. */
const top = (page: Page) =>
	page.locator('.settings-list').evaluate((list) => {
		const box = list.getBoundingClientRect();
		const head = [...list.querySelectorAll('h2')].findLast(
			(h) => h.getBoundingClientRect().top <= box.top + 1
		);
		const line = head?.getBoundingClientRect().bottom ?? box.top;
		return {
			line: !!head && getComputedStyle(head).boxShadow !== 'none',
			cut: [...list.querySelectorAll('a')]
				.filter((a) => {
					const r = a.getBoundingClientRect();
					return r.top < line - 1 && r.bottom > line + 1;
				})
				.map((a) => a.textContent!.trim()),
			atEnd: list.scrollTop + list.clientHeight >= list.scrollHeight - 1
		};
	});
const scrollList = (page: Page, y: number) =>
	page.locator('.settings-list').evaluate((e, y) => (e.scrollTop = y), y);

for (const text of [1, 2])
	for (const [id, height] of [
		['general', 640],
		['logging', 700],
		['about', 640],
		['jobs', 760]
	] as const)
		test(`the list of screens cuts no item at ${id}, ${height} px high, text ×${text}`, async ({
			page,
			go,
			mock
		}) => {
			await page.setViewportSize({ width: 1100, height });
			mockAllSettings(mock);
			await go(`/settings/${id}`);
			const current = page.locator('.settings-list [aria-current="page"]');
			await expect(current).toBeInViewport({ ratio: 1 });
			// The icons load with the code that places the list.
			await expect.poll(async () => (await top(page)).cut).toEqual([]);
			if (text > 1) await enlargeText(page, text);
			await expect
				.poll(async () => {
					await scrollList(page, 1e6);
					return top(page);
				})
				.toEqual({ line: true, cut: [], atEnd: true });
			await expect(page.locator('.settings-list a').last()).toBeInViewport({ ratio: 1 });
			// Nothing is beneath the first heading at the start.
			await scrollList(page, 0);
			await expect.poll(async () => (await top(page)).line).toBe(false);
		});

test('the event search says what it is', async ({ page, go, mock }) => {
	mockAllSettings(mock);
	await go('/settings/logging');
	const box = page.getByRole('searchbox', { name: 'Search events' });
	await expect(box).toBeVisible();
	const label = page.getByText('Search events', { exact: true });
	await expect(label).toBeVisible();
	await box.fill('stored'); // a placeholder would be gone now
	await expect(label).toBeVisible();
	await expectNoA11yViolations(page);
});

for (const mode of ['light', 'dark'] as const)
	test.describe(mode, () => {
		test.use({ themeId: `riverstone-${mode}`, colorMode: mode });
		test('a locked field looks locked, and its value can be read and copied', async ({
			page,
			go,
			mock
		}) => {
			mockAllSettings(mock);
			await go('/settings/general');
			const locked = page.getByRole('textbox', { name: 'Data directory' });
			await expect(locked).toHaveValue('/data');
			await expect(locked).toHaveAttribute('readonly', '');
			const look = await page.evaluate(() => {
				const of = (e: Element) => {
					const s = getComputedStyle(e);
					return [s.backgroundColor, s.borderTopColor, s.color];
				};
				return {
					locked: of(document.querySelector('.ls-field [readonly]')!),
					open: of(document.querySelector('.settings-navigation input')!)
				};
			});
			for (const i of [0, 1, 2]) expect(look.locked[i]).not.toBe(look.open[i]);
			await locked.focus();
			await page.keyboard.press('ControlOrMeta+A');
			expect(
				await locked.evaluate((e: HTMLInputElement) => e.selectionEnd! - e.selectionStart!)
			).toBe('/data'.length);
			await expectNoA11yViolations(page); // its contrast too
		});
	});

test('a key’s name keeps its words whole on a small phone', async ({ page, go, mock }) => {
	await page.setViewportSize({ width: 320, height: 900 });
	mockAllSettings(mock);
	await go('/settings/security');
	const key = page.getByTestId('security-key').first();
	await expect(key.getByRole('button').first()).toBeVisible();
	const broken = await key.evaluate((e) => {
		const cut: string[] = [];
		const walk = document.createTreeWalker(e.querySelector('p')!, NodeFilter.SHOW_TEXT);
		for (let n = walk.nextNode(); n; n = walk.nextNode())
			for (const { 0: word, index } of n.nodeValue!.matchAll(/\S+/g)) {
				const range = document.createRange();
				range.setStart(n, index);
				range.setEnd(n, index + word.length);
				if (range.getClientRects().length > 1) cut.push(word);
			}
		return cut;
	});
	expect(broken).toEqual([]);
});

test.describe('touch', () => {
	test.use({ hasTouch: true, isMobile: true });
	for (const id of ['about', 'companions', 'filters'])
		test(`every button of ${id} is at least 44 px high under a finger`, async ({
			page,
			go,
			mock
		}) => {
			await page.setViewportSize({ width: 390, height: 900 });
			mockAllSettings(mock);
			await go(`/settings/${id}`);
			const main = page.locator('main');
			await expect(main.locator('.btn').first()).toBeVisible();
			await expect(main.locator('[aria-busy="true"], [data-testid="skeleton"]')).toHaveCount(0);
			const low = () =>
				main
					.locator('.btn:visible')
					.evaluateAll((all) =>
						all
							.filter((b) => b.getBoundingClientRect().height < 44)
							.map((b) => `${b.textContent!.trim()} ${b.getBoundingClientRect().height}`)
					);
			await expect.poll(low).toEqual([]);
		});
});
