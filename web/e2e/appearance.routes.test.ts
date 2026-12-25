import type { Request } from '@playwright/test';
import { expect as baseExpect, test } from './support/test';
import { expectNoA11yViolations } from './a11y';

const expect = baseExpect.configure({ timeout: 10_000 });

const field = (value: unknown) => ({
	value,
	env: null,
	read_only: false,
	restart_required: false,
	source: 'default' as const
});
const sections = (show: boolean) => (request: Request) => {
	const content = request.url().includes('/settings/content');
	const fields: Record<string, ReturnType<typeof field>> = content
		? { show_adult: field(show) }
		: {
				theme: field('riverstone'),
				theme_dark: field(''),
				mode: field('light'),
				density: field('comfortable'),
				motion: field('system'),
				illustrations: field(true)
			};
	return {
		section: content ? 'content' : 'preferences',
		revision: content ? 2 : 4,
		restart_required: [],
		fields
	};
};

for (const width of [390, 1366]) {
	test(`Appearance picks a theme and applies it at once at ${width} px`, async ({
		page,
		go,
		mock
	}) => {
		mock.on('getSettings', sections(false));
		mock.on('patchSettings', {
			section: 'preferences',
			revision: 5,
			restart_required: [],
			fields: {}
		});
		await page.setViewportSize({ width, height: 900 });
		await go('/settings/appearance');
		await expect(page.getByRole('heading', { level: 1, name: 'Appearance' })).toBeVisible();
		await expect(page.getByRole('heading', { level: 1 })).toHaveCount(1);
		await page.getByRole('button', { name: 'Browse themes' }).click();
		const group = page.getByRole('radiogroup', { name: 'Theme' });
		await expect(group).toBeVisible();
		await group.getByRole('radio', { name: /Nord/ }).check();
		await expect(page.locator('html')).toHaveAttribute('data-theme', 'nord-light');
		await expect(page.getByRole('button', { name: 'Undo' })).toBeVisible();
		await page.getByRole('radio', { name: 'Compact' }).check();
		await expect(page.locator('html')).toHaveAttribute('data-density', 'compact');
		expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(
			true
		);
		await expectNoA11yViolations(page);
	});
}

test('Appearance asks for the 18+ confirmation before showing adult content', async ({
	page,
	go,
	mock
}) => {
	mock.on('getSettings', sections(false));
	mock.on('patchSettings', { section: 'content', revision: 3, restart_required: [], fields: {} });
	await go('/settings/appearance');
	await page.getByRole('switch', { name: 'Show adult content' }).check();
	const dialog = page.getByRole('dialog', { name: 'Show adult content?' });
	await expect(dialog.getByText(/18 or older/)).toBeVisible();
	expect(mock.calls('patchSettings')).toHaveLength(0);
	await dialog.getByRole('button', { name: 'Show adult content' }).click();
	await expect.poll(() => mock.calls('patchSettings').length).toBe(1);
	expect(await mock.calls('patchSettings')[0]!.postDataJSON()).toEqual({
		show_adult: true,
		confirm_adult: true
	});
});

test('Appearance saves a custom theme in this browser and applies it', async ({
	page,
	go,
	mock
}) => {
	mock.on('getSettings', sections(false));
	mock.on('patchSettings', {
		section: 'preferences',
		revision: 5,
		restart_required: [],
		fields: {}
	});
	await go('/settings/appearance');
	await page.getByRole('button', { name: 'Browse themes' }).click();
	await page.getByRole('button', { name: 'Create a custom theme' }).click();
	const editor = page.getByTestId('theme-editor');
	await expect(editor.getByRole('table')).toBeVisible();
	await editor.getByLabel('Theme name').fill('Harbour');
	await editor.getByRole('button', { name: 'Save theme' }).click();
	await expect(page.locator('html')).toHaveAttribute('data-theme', 'custom-harbour-light');
	const stored = await page.evaluate(() => localStorage.getItem('lodestar.customThemes'));
	expect(JSON.parse(stored!).map((t: { id: string }) => t.id)).toEqual([
		'custom-harbour-light',
		'custom-harbour-dark'
	]);
	await expect(page.getByRole('radio', { name: /Harbour/ })).toBeChecked();
	await expectNoA11yViolations(page);
});

test('The theme cards fit a long name, and larger text gets fewer columns', async ({
	page,
	go,
	mock
}) => {
	mock.on('getSettings', sections(false));
	mock.on('patchSettings', {
		section: 'preferences',
		revision: 5,
		restart_required: [],
		fields: {}
	});
	await page.setViewportSize({ width: 1366, height: 900 });
	await go('/settings/appearance');
	await page.getByRole('button', { name: 'Browse themes' }).click();
	await page.getByRole('button', { name: 'Create a custom theme' }).click();
	const editor = page.getByTestId('theme-editor');
	// The longest name the editor takes, with nowhere to break.
	const name = 'W'.repeat(40);
	await editor.getByLabel('Theme name').fill(name);
	await editor.getByRole('button', { name: 'Save theme' }).click();
	await expect(page.getByRole('radio', { name: new RegExp(name) })).toBeChecked();

	for (const [width, text, columns] of [
		[390, '100%', 1],
		[1024, '100%', 3],
		[1366, '100%', 3],
		[1366, '150%', 2]
	] as const) {
		const at = `at ${width} px, text ${text}`;
		await page.setViewportSize({ width, height: 900 });
		await page.evaluate((size) => (document.documentElement.style.fontSize = size), text);
		const seen = await page.getByRole('radiogroup', { name: 'Theme' }).evaluate((grid) => ({
			columns: getComputedStyle(grid).gridTemplateColumns.split(' ').length,
			pageFits: document.documentElement.scrollWidth <= innerWidth,
			// Cards whose name or badge leaves the card, or whose name runs into the badge.
			broken: [...grid.children].flatMap((card) => {
				const [pick, badge] = [...card.firstElementChild!.children];
				const range = document.createRange();
				range.selectNodeContents(pick!);
				const [c, n, b] = [card, range, badge!].map((e) => e.getBoundingClientRect());
				const inside = n!.right <= c!.right && b!.right <= c!.right;
				const apart = n!.right <= b!.left || n!.bottom <= b!.top;
				return inside && apart ? [] : [pick!.textContent!.trim()];
			})
		}));
		expect(seen, at).toEqual({ columns, pageFits: true, broken: [] });
	}
});
