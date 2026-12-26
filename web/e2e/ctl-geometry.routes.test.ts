// X-ctl-geometry (architecture §10.2, design-tokens.md §6, §8 and §9; UI review I19, I21, I22,
// I23, I24, P8): two control heights, type-scale text at weight 500 on buttons, form-control transitions
// on the hover token (so they stop under reduced motion), a 16 px icon minimum, the prose measure,
// and 44 px row actions on touch. Name ends in `routes.test.ts` so the `core` project runs it.
import type { Locator, Page } from '@playwright/test';
import { crawlerFixture, overviewFixture } from '../src/lib/features/insights/overview/fixtures';
import { body, hits, row, server } from './search-results.fixtures';
import { expect, test } from './support/test';

const box = async (l: Locator) => {
	const b = await l.boundingBox();
	expect(b).not.toBeNull();
	return b!;
};

/** A token's value in px, read from the root (`--control-height` → 40). */
const tokenPx = (page: Page, name: string) =>
	page.evaluate((n) => {
		const probe = document.createElement('div');
		probe.style.height = `var(${n})`;
		document.body.append(probe);
		const px = probe.getBoundingClientRect().height;
		probe.remove();
		return px;
	}, name);

/** The daisyUI form controls each showcase page holds. */
const CONTROLS = [
	{ path: '/dev/ui/fields', selectors: ['.checkbox', '.toggle', '.select', '.input'] },
	{ path: '/dev/ui/controls', selectors: ['.btn'] }
];

/** A computed duration in milliseconds (the minifier may print 0ms as 0s). */
const ms = (value: string) => {
	const m = /^([\d.]+)(ms|s)$/.exec(value.split(',')[0]!.trim());
	if (!m) throw new Error(`not a duration: "${value}"`);
	return Number(m[1]) * (m[2] === 's' ? 1000 : 1);
};

test.describe('controls on a fine pointer', () => {
	// daisyUI's own rules sit in a layer below ours: only the computed style shows which one wins.
	test('disabled controls are at 60%, over daisyUI', async ({ page, go }) => {
		await go('/dev/ui/controls');
		const label = page.getByTestId('buttons-default').getByRole('button', { name: 'Disabled' });
		await expect(label).toBeDisabled({ timeout: 10_000 });
		await expect(label).toHaveCSS('color', /\/ 0\.6\)$/, { timeout: 10_000 });
		await go('/dev/ui/fields');
		const toggle = page.getByRole('switch', { name: 'Disabled toggle' });
		await expect(toggle).toHaveCSS('opacity', '0.6', { timeout: 10_000 });
	});

	test('every button is one of the two control heights', async ({ page, go }) => {
		await go('/dev/ui/controls');
		expect(await page.evaluate(() => matchMedia('(pointer: coarse)').matches)).toBe(false);
		const heights = [
			await tokenPx(page, '--control-height'),
			await tokenPx(page, '--control-height-dense')
		];
		expect(heights).toEqual([40, 32]);
		await expect(page.getByTestId('buttons-dense')).toBeVisible({ timeout: 10_000 });
		const buttons = await page.getByRole('button').all();
		expect(buttons.length).toBeGreaterThan(8);
		for (const b of buttons) {
			const name = await b.textContent();
			expect(heights, `button "${name?.trim()}"`).toContain((await box(b)).height);
		}
		for (const b of await page.getByTestId('buttons-default').getByRole('button').all())
			expect((await box(b)).height).toBe(40);
		for (const b of await page.getByTestId('buttons-dense').getByRole('button').all())
			expect((await box(b)).height).toBe(32);
	});

	test('a switch that is on has a filled track, and a solid knob in forced colours', async ({
		page,
		go
	}) => {
		await go('/dev/ui/fields');
		/** The track's fill and the knob's border, with the colours they should have. */
		const drawn = (name: string) =>
			page.getByRole('switch', { name }).evaluate((el) => {
				const probe = document.createElement('i');
				document.body.append(probe);
				const colour = (value: string) => {
					probe.style.color = value;
					return getComputedStyle(probe).color;
				};
				const [track, knob] = [getComputedStyle(el), getComputedStyle(el, '::before')];
				const seen = {
					filled: track.backgroundColor === colour('var(--color-base-content)'),
					knob: [knob.borderTopWidth, knob.borderTopColor === colour('var(--color-base-100)')],
					// Nothing inside the border: a gap would show as a dot in the knob.
					solid: parseFloat(knob.width) === 2 * parseFloat(knob.borderTopWidth)
				};
				probe.remove();
				return seen;
			});
		const on = { filled: true, knob: ['8px', true], solid: true };
		const toggle = page.getByRole('switch', { name: 'Pause crawler' });
		await toggle.uncheck();
		await expect
			.poll(() => drawn('Pause crawler'), { timeout: 10_000 })
			.toMatchObject({ filled: false });
		await toggle.check();
		await expect.poll(() => drawn('Pause crawler'), { timeout: 10_000 }).toEqual(on);
		const locked = page.getByRole('switch', { name: 'Disabled toggle' });
		await locked.evaluate((el: HTMLInputElement) => (el.checked = true));
		await expect.poll(() => drawn('Disabled toggle'), { timeout: 10_000 }).toEqual(on);

		await page.evaluate(() => (document.documentElement.style.fontSize = '200%'));
		await expect
			.poll(() => drawn('Pause crawler'), { timeout: 10_000 })
			.toEqual({ ...on, knob: ['16px', true] });
		await page.evaluate(() => (document.documentElement.style.fontSize = ''));

		// Forced colours take the fill: the knob's border is what is left to tell on from off.
		await page.emulateMedia({ forcedColors: 'active' });
		const knob = (name: string) =>
			page.getByRole('switch', { name }).evaluate((el) => {
				const s = getComputedStyle(el, '::before');
				const text = getComputedStyle(document.body).color;
				return [s.borderTopWidth, s.borderTopColor === text];
			});
		for (const name of ['Pause crawler', 'Disabled toggle'])
			await expect.poll(() => knob(name), { timeout: 10_000 }).toEqual(['8px', true]);
		await toggle.uncheck();
		await expect
			.poll(async () => (await knob('Pause crawler'))[0], { timeout: 10_000 })
			.not.toBe('8px');
	});

	test('a segmented control is 40 or 32 px and its options are 32 px', async ({ page, go }) => {
		await go('/dev/ui/controls');
		const groups = [
			{ name: 'Density', height: 40 },
			{ name: 'View', height: 32 }
		];
		for (const { name, height } of groups) {
			const group = page.getByRole('radiogroup', { name });
			const g = await box(group);
			expect(g.height, name).toBe(height);
			for (const option of await group.getByRole('radio').all()) {
				const o = await box(option);
				expect(o.height, `${name} option`).toBe(32);
				// Inside the group: the default one's inset, or the dense one's own edges.
				expect(o.y).toBeGreaterThanOrEqual(g.y);
				expect(o.y + o.height).toBeLessThanOrEqual(g.y + g.height);
			}
		}
	});

	test('button text is on the type scale at weight 500: body, or caption dense (I19)', async ({
		page,
		go
	}) => {
		await go('/dev/ui/controls');
		for (const [id, size, line] of [
			['buttons-default', '14px', '20px'],
			['buttons-dense', '12px', '16px']
		] as const) {
			const button = page.getByTestId(id).getByRole('button', { name: 'primary' });
			await expect(button).toHaveCSS('font-size', size);
			await expect(button).toHaveCSS('line-height', line);
			await expect(button).toHaveCSS('font-weight', '500');
		}
		const option = page.getByRole('radio', { name: 'Compact' });
		await expect(option).toHaveCSS('font-size', '14px');
		await expect(option).toHaveCSS('line-height', '20px');
	});

	test('an icon with no size of its own is 16 px in caption text (I21)', async ({ page, go }) => {
		await go('/dev/ui/controls');
		const caption = page.getByTestId('caption-icon');
		await expect(caption).toHaveCSS('font-size', '12px');
		const icon = await box(caption.locator('svg'));
		expect(icon.width).toBeGreaterThanOrEqual(16);
		expect(icon.height).toBeGreaterThanOrEqual(16);
	});

	test('a paragraph stops at the prose measure (I24)', async ({ page, go }) => {
		await go('/dev/ui/controls');
		const prose = page.getByTestId('long-prose');
		const { width, column, measure } = await prose.evaluate((p) => {
			// 70ch in this paragraph's own font, measured with a probe of the same style.
			const probe = document.createElement('span');
			probe.style.cssText = 'display:inline-block;width:70ch';
			p.append(probe);
			const measure = probe.getBoundingClientRect().width;
			probe.remove();
			// A column twice the measure (the showcase's own is narrower than 70ch).
			p.parentElement!.style.width = `${measure * 2}px`;
			return {
				width: p.getBoundingClientRect().width,
				column: p.parentElement!.getBoundingClientRect().width,
				measure
			};
		});
		// The column is wider than the measure, so the cap is what stops the line.
		expect(column).toBeGreaterThan(measure);
		expect(width).toBeLessThanOrEqual(measure + 0.5);
	});

	test('form controls transition on the hover token (I22)', async ({ page, go }) => {
		for (const { path, selectors } of CONTROLS) {
			await go(path);
			const fast = await page.evaluate(() =>
				getComputedStyle(document.documentElement).getPropertyValue('--duration-fast')
			);
			expect(ms(fast)).toBe(150);
			for (const selector of selectors) {
				const control = page.locator(selector).first();
				await expect(control, selector).toBeAttached();
				const duration = await control.evaluate((el) => getComputedStyle(el).transitionDuration);
				expect(ms(duration), selector).toBe(150);
			}
		}
		// Tailwind's own transition utilities take the token too (`--default-transition-duration`).
		const bare = page.getByTestId('bare-transition');
		await go('/dev/ui/controls');
		expect(ms(await bare.evaluate((el) => getComputedStyle(el).transitionDuration))).toBe(150);
	});

	test('cohort dates use tabular figures, so stacked rows line up (I24)', async ({
		page,
		mock,
		go
	}) => {
		mock.on('getInsightsOverview', overviewFixture());
		mock.on('getCrawler', crawlerFixture());
		await go('/insights');
		const date = page
			.getByTestId('insights-cohorts-scroller')
			.locator('.ins-item-row > :first-child')
			.first();
		await expect(date).toBeVisible({ timeout: 10_000 });
		await expect(date).toHaveCSS('font-variant-numeric', 'tabular-nums');
	});
});

test.describe('under reduced motion', () => {
	test.use({ motion: 'reduce', contextOptions: { reducedMotion: 'reduce' } });

	test('form controls and transition utilities stop (I22)', async ({ page, go }) => {
		for (const { path, selectors } of CONTROLS) {
			await go(path);
			expect(
				await page.evaluate(() => matchMedia('(prefers-reduced-motion: reduce)').matches)
			).toBe(true);
			for (const selector of selectors) {
				const control = page.locator(selector).first();
				await expect(control, selector).toBeAttached();
				const timing = await control.evaluate((el) => {
					const s = getComputedStyle(el);
					const before = getComputedStyle(el, '::before');
					return [s.transitionDuration, s.transitionDelay, before.transitionDuration];
				});
				for (const value of timing) expect(ms(value), `${selector} ${timing}`).toBe(0);
			}
		}
		// A segmented option uses Tailwind's transition utility with the hover token.
		const option = page.getByRole('radio', { name: 'Compact' });
		expect(ms(await option.evaluate((el) => getComputedStyle(el).transitionDuration))).toBe(0);
		// A bare `transition-colors` has no duration of its own: Tailwind's default is 150 ms unless
		// `--default-transition-duration` is the token, which is 0 here.
		const bare = page.getByTestId('bare-transition');
		expect(ms(await bare.evaluate((el) => getComputedStyle(el).transitionDuration))).toBe(0);
	});
});

test.describe('on touch', () => {
	test.use({ hasTouch: true, isMobile: true });

	test('controls grow to 44 px, the dense segmented control included (P8)', async ({
		page,
		go
	}) => {
		await go('/dev/ui/controls');
		expect(await page.evaluate(() => matchMedia('(pointer: coarse)').matches)).toBe(true);
		await expect(page.getByTestId('buttons-dense')).toBeVisible({ timeout: 10_000 });
		const targets = [
			...(await page.getByRole('button').all()),
			...(await page.getByRole('radio').all())
		];
		for (const el of targets) {
			const b = await box(el);
			expect(b.height, (await el.textContent())?.trim()).toBeGreaterThanOrEqual(44);
			expect(b.width).toBeGreaterThanOrEqual(44);
		}
	});

	test('result row actions are 44 px tall at 390 px (P8)', async ({ page, go, mock }) => {
		await page.setViewportSize({ width: 390, height: 844 });
		server(mock, () => body(hits(3)));
		await go('/search?q=lantern');
		// The actions are a chunk of their own, which loads after the first results.
		const actions = row(page, 1).locator('.rr-action');
		await expect(actions.first()).toBeVisible({ timeout: 10_000 });
		for (const a of await actions.all()) {
			await expect(a).toBeVisible();
			const b = await box(a);
			expect(b.height).toBeGreaterThanOrEqual(44);
			expect(b.width).toBeGreaterThanOrEqual(44);
		}
	});

	test('a short text link starts where the text beside it does', async ({ page, go, mock }) => {
		await page.setViewportSize({ width: 390, height: 844 });
		mock.on('listSavedSearches', []);
		await go('/alerts');
		const help = page.getByRole('link', { name: 'Help', exact: true });
		await expect(help).toBeVisible({ timeout: 10_000 });
		const [target, text] = await help.evaluate((el) => {
			const range = document.createRange();
			range.selectNodeContents(el);
			return [el.getBoundingClientRect(), range.getBoundingClientRect()].map((r) => ({
				left: r.left,
				width: r.width
			}));
		});
		expect(target!.width).toBeGreaterThanOrEqual(44);
		expect(text!.width).toBeLessThan(40);
		expect(Math.abs(text!.left - target!.left)).toBeLessThan(1);
	});
});

test('selected text has the theme’s own pair of colours', async ({ page, go }) => {
	await go('/dev/ui/controls');
	const [selected, button] = await page.evaluate(() => {
		const root = getComputedStyle(document.documentElement);
		const probe = document.body.appendChild(document.createElement('span'));
		const resolved = (color: string) => {
			probe.style.color = color;
			return getComputedStyle(probe).color;
		};
		const s = getComputedStyle(document.body, '::selection');
		return [
			[s.color, s.backgroundColor],
			['--color-primary-content', '--color-primary'].map((t) => resolved(root.getPropertyValue(t)))
		];
	});
	expect(selected).toEqual(button);
});
