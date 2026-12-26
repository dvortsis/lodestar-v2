// Settings → About's first view (X-about-support): the version, the project's links and the support
// line, at each width, in both languages, light and dark, and with twice the text. Support is only a
// link: nothing is asked of Ko-fi, and a fork's build doesn't show it.
import {
	SettingsBackend,
	type MockLike
} from '../src/lib/features/settings/form/testing/e2e-backend';
import { expectNoA11yViolations } from './a11y';
import { index, system, updates, type System } from './support/about';
import { expect as baseExpect, test } from './support/test';
import { enlargeText } from './support/text-size';

const expect = baseExpect.configure({ timeout: 10_000 });
const OWN = 'https://github.com/dvortsis/lodestar-v2';
let current: System;

test.beforeEach(({ mock }) => {
	new SettingsBackend(index, []).attach(mock as unknown as MockLike);
	const on = mock.on.bind(mock) as (id: string, f: unknown) => unknown;
	// A nightly's version, the longest there is.
	current = system({
		repository: OWN,
		channel: 'nightly',
		version: '1.0.0-nightly.20261225.9'
	});
	on('getSystem', () => ({ status: 200, body: current }));
	on('getUpdates', () => ({ status: 200, body: updates() }));
});

const TEXT = {
	en: {
		links: 'Links',
		names: ['GitHub repository', 'Documentation', 'Release notes', 'Source code for this version'],
		problem: 'Report a problem',
		support: 'Support on Ko-fi'
	},
	zh: {
		links: '链接',
		names: ['GitHub 仓库', '文档', '发布说明', '此版本的源代码'],
		problem: '报告问题',
		support: '在 Ko-fi 上支持'
	}
} as const;

for (const lang of ['en', 'zh'] as const)
	for (const [width, height] of [
		[1440, 900],
		[390, 844],
		[320, 640]
	] as const)
		for (const mode of ['light', 'dark'] as const)
			test.describe(`About, ${width} px, ${lang}, ${mode}`, () => {
				const phone = width < 640;
				test.use({
					themeId: `riverstone-${mode}`,
					colorMode: mode,
					locale: lang === 'zh' ? 'zh-CN' : 'en-US',
					viewport: { width, height },
					hasTouch: phone
				});

				test('says what it is, which version and where the project lives', async ({ page, go }) => {
					const t = TEXT[lang];
					await go('/settings/about');
					const support = page.getByRole('link', { name: t.support });
					await expect(support).toBeVisible();
					const links = page.getByRole('list', { name: t.links });
					const targets = [
						...t.names.map((name) => links.getByRole('link', { name })),
						links.getByRole('button', { name: t.problem }),
						support
					];
					for (const el of targets) {
						await expect(el).toBeVisible();
						const box = (await el.boundingBox())!;
						if (phone) expect(box.height).toBeGreaterThanOrEqual(44);
						expect(box.x + box.width).toBeLessThanOrEqual(width);
						// All of it without scrolling, but on the smallest phones.
						if (width > 320) expect(box.y + box.height).toBeLessThanOrEqual(height);
					}
					const wider = () =>
						page.evaluate(() => document.documentElement.scrollWidth - innerWidth);
					expect(await wider()).toBeLessThanOrEqual(0);
					await expectNoA11yViolations(page);

					// Twice the text, with every part of the page open.
					await links.getByRole('button', { name: t.problem }).click();
					await expect(page.getByTestId('about-diagnostics')).toBeVisible();
					for (const part of ['legal', 'licences'])
						await page.locator(`section[aria-labelledby="about-${part}"] button`).click();
					await expect(page.getByTestId('about-notice-version')).toBeVisible();
					await expect(
						page.locator('section[aria-labelledby="about-licences"] li').nth(50)
					).toBeVisible();
					for (const part of await page.locator('details > summary').all()) await part.click();
					await expect(page.locator('details[open]')).toHaveCount(3);
					await enlargeText(page, 2);
					await expect(support).toBeVisible();
					expect(await wider()).toBeLessThanOrEqual(0);
				});
			});

test('Support opens Ko-fi in a new tab, and the page asks no other site for anything', async ({
	page,
	go,
	baseURL
}) => {
	const asked: string[] = [];
	page.on('request', (r) => {
		const url = new URL(r.url());
		if (/^(https?|wss?):$/.test(url.protocol) && url.host !== new URL(baseURL!).host)
			asked.push(r.url());
	});
	await go('/settings/about');
	const support = page.getByRole('link', { name: 'Support on Ko-fi (opens in a new tab)' });
	await expect(support).toHaveAttribute('href', 'https://ko-fi.com/dvortsis');
	await expect(support).toHaveAttribute('target', '_blank');
	await expect(support).toHaveAttribute('rel', 'noopener noreferrer');
	await expect(page.locator('iframe')).toHaveCount(0);
	await page.waitForLoadState('networkidle');
	// Also with every part of the page open.
	for (const name of ['Show diagnostics', 'Show the Legal Notice', 'Show open-source components'])
		await page.getByRole('button', { name }).click();
	await expect(page.getByRole('searchbox', { name: 'Search components' })).toBeVisible();
	await page.waitForLoadState('networkidle');
	expect(asked).toEqual([]);
});

test("a fork's build doesn't ask for support, and links to its own repository", async ({
	page,
	go
}) => {
	current = system({ repository: 'https://github.com/example/lodestar' });
	await go('/settings/about');
	await expect(page.getByRole('link', { name: 'GitHub repository' })).toHaveAttribute(
		'href',
		'https://github.com/example/lodestar'
	);
	await expect(page.locator('#about-support')).toHaveCount(0);
	await expect(page.locator('a[href*="ko-fi"]')).toHaveCount(0);
});

test('the file-system warning shows without opening anything', async ({ page, go }) => {
	const s = system();
	current = system({ data: { ...s.data, filesystem_warning: 'fuse' } as System['data'] });
	await go('/settings/about');
	await expect(page.getByRole('heading', { name: 'This installation' })).toBeVisible();
	await expect(page.locator('details[open]')).toHaveCount(0);
	await expect(page.getByText('fuse', { exact: true })).toBeVisible();
});

for (const [query, name, id] of [
	['version', 'Version', 'about-version'],
	['support', 'Support this project', 'about-support'],
	['donate', 'Support this project', 'about-support'],
	['ko-fi', 'Support this project', 'about-support'],
	// Inside the folded details.
	['data directory', 'This installation', 'about-install'],
	['store schema', 'Data formats', 'about-formats'],
	['commit', 'Build details', 'about-build']
] as const)
	test(`the settings search finds "${query}" on About`, async ({ page, go }) => {
		await go('/settings/general');
		await page.getByLabel('Find a setting').fill(query);
		await page.getByRole('option', { name }).filter({ hasText: 'About' }).first().click();
		await expect(page).toHaveURL(new RegExp(`/settings/about#${id}$`));
		await expect(page.locator(`#${id}`)).toBeInViewport();
		const fold = page.locator('details', { has: page.locator(`#${id}`) });
		if (await fold.count()) await expect(fold).toHaveAttribute('open', '');
	});

test('the folded parts stay as the reader left them, and open again for the same result', async ({
	page,
	go
}) => {
	await go('/settings/about');
	const part = (name: string) => page.locator('details', { hasText: name });
	const build = part('Build details');
	const install = part('This installation');
	const find = async () => {
		await page.getByLabel('Find a setting').fill('data directory');
		await page.getByRole('option', { name: 'This installation' }).first().click();
		await expect(install).toHaveAttribute('open', '');
		await expect(page.getByRole('heading', { name: 'This installation' })).toBeFocused();
	};
	const copy = async () => {
		// Pressing it changes the text beside it, which draws that part of the page again.
		await page.evaluate(() =>
			Object.defineProperty(navigator, 'clipboard', {
				configurable: true,
				value: { writeText: async () => {} }
			})
		);
		await page.getByRole('button', { name: 'Copy version info' }).click();
		await expect(page.getByText('Copied', { exact: false }).first()).toBeVisible();
	};
	await build.locator('summary').click();
	await find();
	await expect(build).toHaveAttribute('open', '');
	await install.locator('summary').click();
	await expect(install).not.toHaveAttribute('open');
	await copy();
	await expect(build).toHaveAttribute('open', '');
	await expect(install).not.toHaveAttribute('open');
	// The address is the same as the first time.
	await find();
});

test('a copy that fails opens the details to select', async ({ page, go }) => {
	await go('/settings/about');
	await page.evaluate(() => {
		Object.defineProperty(navigator, 'clipboard', { configurable: true, value: undefined });
		document.execCommand = () => false;
	});
	const build = page.locator('details', { hasText: 'Build details' });
	await expect(build).not.toHaveAttribute('open');
	await page.getByRole('button', { name: 'Copy version info' }).click();
	await expect(page.getByText(/^Couldn't copy automatically/)).toBeVisible();
	await expect(build).toHaveAttribute('open', '');
});
