// No row's content is cut (VA-002, VA-003): every badge, grouped rows and long names, in List and
// Compact, with a mouse and by touch. A fact that doesn't fit drops whole; none shows a sliver.
import type { Page } from '@playwright/test';
import { group, hit, siblings } from './detail.fixtures';
import { body, expect, hashOf, server, type Hit } from './search-results.fixtures';
import { expectNoA11yViolations } from './a11y';
import { test } from './support/test';
import { enlarge } from './support/text-size';

const LONG = 'The Remarkable Voyages of the Lantern Keeper and Her Extraordinary Crew';
const SHAPES: Partial<Hit>[] = [
	{},
	{ others: 5 },
	{ others: 1 },
	{ others: 1240, title: LONG },
	{ swarm_suspect: true },
	{ swarm_suspect: true, others: 5 },
	{ swarm_suspect: true, title: LONG, size: 1_099_511_627_776_000 },
	{ verified: false },
	{ verified: false, others: 3, swarm_suspect: true },
	{ imported: true, verified: false },
	{ imported: true, verified: false, others: 12 },
	{ content_type: 'adult', adult_kind: 'video' },
	{ content_type: 'adult', adult_kind: 'video', swarm_suspect: true, others: 2 },
	{ seeders: null, others: 4 },
	{ seeders: 1_234_567, seeders_approx: true, others: 4 },
	{ title: null, name: LONG.replaceAll(' ', '.') },
	{ title: null, others: 7, swarm_suspect: true },
	{ composition: [], others: 2 },
	{ flags: ['private', 'v2', 'ambiguous'], others: 2 }
];
const rows = (matched: boolean): Hit[] =>
	SHAPES.map((over, i) =>
		hit({
			id: i + 1,
			hash: hashOf(i + 1),
			title: `Lantern Keeper ${i + 1}`,
			name: `Lantern.Keeper.${i + 1}.1080p`,
			...(matched ? { matched_files: [0], matched_file_count: 1 } : {}),
			...over
		})
	);

/** What is cut in the rows on the page: a line taller than its row, or a fact partly shown. */
const cut = (page: Page, large = false) =>
	page.locator('.rr-row').evaluateAll(
		(els, large) =>
			els.flatMap((row) => {
				const id = row.querySelector('.rr-title')!.textContent;
				const out: string[] = [];
				const main = row.querySelector('.rr-main')!;
				if (main.scrollHeight > main.clientHeight)
					out.push(`${id}: ${main.scrollHeight} px of content in ${main.clientHeight}`);
				const box = main.getBoundingClientRect();
				const facts = row.querySelector('.rr-facts')!.getBoundingClientRect();
				const inside = (el: Element, by: DOMRect, what: string) => {
					const r = el.getBoundingClientRect();
					if (r.width < 2 || r.height < 2 || r.top >= by.bottom - 0.5) return; // unseen, or dropped whole
					if (r.top < by.top - 0.5 || r.bottom > by.bottom + 0.5 || r.right > by.right + 0.5)
						out.push(`${id}: ${what} "${el.textContent!.trim()}" is cut`);
				};
				for (const f of row.querySelectorAll('.rr-facts > *, .rr-badges > *'))
					inside(f, facts, 'fact');
				// Words cut by a badge's edge end in an ellipsis, never mid-letter.
				for (const badge of row.querySelectorAll('.rr-badges > *')) {
					const b = badge.getBoundingClientRect();
					const icon = badge.querySelector('svg')?.getBoundingClientRect();
					if (icon && (icon.width < 12 || Math.abs(icon.width - icon.height) > 0.5))
						out.push(`${id}: a badge's icon is ${icon.width} × ${icon.height} px`);
					const walk = document.createTreeWalker(badge, NodeFilter.SHOW_TEXT);
					for (let t = walk.nextNode(); t; t = walk.nextNode()) {
						const box = t.parentElement!;
						if (!t.textContent!.trim() || box.closest('.sr-only')) continue;
						const range = document.createRange();
						range.selectNodeContents(t);
						if (range.getBoundingClientRect().right <= b.right + 0.5) continue;
						const css = getComputedStyle(box);
						if (css.textOverflow !== 'ellipsis' || css.display.includes('flex'))
							out.push(`${id}: "${t.textContent!.trim()}" is cut mid-letter`);
					}
				}
				const versions = row.querySelector('.cl-others');
				if (versions) {
					const r = versions.getBoundingClientRect();
					if (r.top < box.top - 0.5 || r.bottom > box.bottom + 0.5 || r.right > box.right + 0.5)
						out.push(`${id}: the versions control is cut`);
				}
				// The size always shows, but for very large text, where it may drop whole too.
				const size = row.querySelector('.rr-size')!.getBoundingClientRect();
				if (
					!large &&
					!versions &&
					size.top >= facts.bottom &&
					!row.querySelector('[data-testid$="-suspect"]')
				)
					out.push(`${id}: no size`);
				return out;
			}),
		large
	);

for (const width of [320, 390, 1366]) {
	for (const touch of [false, true]) {
		for (const colorMode of ['light', 'dark'] as const) {
			test.describe(`${width} px, ${touch ? 'touch' : 'mouse'}, ${colorMode}`, () => {
				test.use({
					viewport: { width, height: 1400 },
					hasTouch: touch,
					isMobile: touch,
					themeId: `riverstone-${colorMode}`,
					colorMode
				});
				for (const [name, query, matched] of [
					['List', '', false],
					['List with matched files', '', true],
					['Compact', '&density=compact', false]
				] as const) {
					test(`${name}: nothing is cut`, async ({ page, mock }) => {
						server(mock, () => body(rows(matched), { collapsed: true, groups: SHAPES.length }));
						await page.goto(`/search?q=lantern${query || '&density=comfortable'}`);
						await expect(page.locator('.rr-row')).toHaveCount(SHAPES.length);
						await page.evaluate(() => document.fonts.ready.then(() => undefined));
						expect(await cut(page)).toEqual([]);
						// The title keeps the line's width, Compact on a phone included (VA-016).
						const title = (await page.locator('.rr-title').nth(1).boundingBox())!;
						const main = (await page.locator('.rr-main').nth(1).boundingBox())!;
						if (width < 400) expect(title.width).toBeCloseTo(main.width, 0);
						// Every kind of badge is on the page, so none is left unchecked.
						for (const badge of ['unverified-badge', 'imported-badge'])
							await expect(page.getByTestId(badge).first()).toBeAttached();
						// The warning is one line, words and icon.
						const suspect = page.getByTestId(`result-${hashOf(5)}-suspect-badge`);
						expect((await suspect.boundingBox())!.height).toBeLessThanOrEqual(20);
						const versions = page.getByTestId(`result-${hashOf(2)}-others`);
						await expect(versions).toHaveAccessibleName(/5 other versions/);
						// Only as wide as its words: the rest of the line is the row's.
						const words = await versions.evaluate((el) => {
							const r = document.createRange();
							r.selectNodeContents(el);
							return el.getBoundingClientRect().width - r.getBoundingClientRect().width;
						});
						expect(words).toBeLessThan(8);
						if (!touch) return;
						// A badge is too small to touch: a tap on one is the row's.
						const badge = page.getByTestId(`result-${hashOf(12)}-badge-type`);
						expect(
							await badge.evaluate((el) => {
								const r = el.getBoundingClientRect();
								const top = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
								return !!top && !el.contains(top) && !!top.closest('.rr-row');
							})
						).toBe(true);
						// 44 px to touch, all of it the control's.
						const at = (await versions.boundingBox())!;
						const hits = await versions.evaluate((el, x) => {
							const row = el.closest('.rr-row')!.getBoundingClientRect();
							let n = 0;
							for (let y = row.top; y < row.bottom; y++)
								if (el.contains(document.elementFromPoint(x, y + 0.5))) n++;
							return n;
						}, at.x + 22);
						// Rows can start between two pixels, so the count by pixel may miss one.
						expect(hits).toBeGreaterThanOrEqual(43);
						expect(
							await versions.evaluate((el) => parseFloat(getComputedStyle(el, '::after').height))
						).toBeGreaterThanOrEqual(44);
						expect(
							await versions.evaluate((el) => parseFloat(getComputedStyle(el, '::after').width))
						).toBeGreaterThanOrEqual(44);
					});
				}
				for (const [name, query] of [
					['List', '&density=comfortable'],
					['Compact', '&density=compact']
				] as const) {
					if (colorMode === 'dark') continue; // the same geometry
					test(`${name} at 200% text: the rows grow, and nothing is cut`, async ({
						page,
						mock
					}) => {
						await enlarge(page, 2);
						server(mock, () => body(rows(false), { collapsed: true, groups: SHAPES.length }));
						await page.goto(`/search?q=lantern${query}`);
						await expect(page.locator('.rr-row').first()).toBeVisible();
						const facts = await page.locator('.rr-facts').first().boundingBox();
						expect(facts!.height).toBe(36);
						expect(await cut(page, true)).toEqual([]);
						// Cut or not to the eye, a badge's whole text is there to be read out.
						await expect(page.getByTestId(`result-${hashOf(13)}-suspect`)).toHaveText(
							'Suspect seeders'
						);
					});
				}
			});
		}
	}
}

const NAMES = [
	'2160p.WEB-DL.DDP5.1.HEVC-GRP',
	'1080p.BluRay.x264-OTHER',
	'720p.HDTV.x264-SMALL'
].map((end) => `The.Lantern.Keeper.2021.${end}`);
/** One group of four versions, then plain rows. */
const versions = (over: Partial<Hit> = {}) => [
	hit({ id: 1, hash: hashOf(1), title: 'The Lantern Keeper', others: 3, ...over }),
	...Array.from({ length: 6 }, (_, i) =>
		hit({ id: i + 2, hash: hashOf(i + 2), title: `Lantern Keeper ${i + 2}`, ...over })
	)
];
const others = {
	...siblings(hashOf(1)),
	other_versions: group(
		NAMES.map((name, i) =>
			hit({ id: 50 + i, hash: hashOf(50 + i), title: 'The Lantern Keeper', name })
		)
	)
};
/** The facts a row shows, in the order they stand on its line. */
const factsOf = (page: Page, index: number) =>
	page.locator(`main [data-index="${index}"] .rr-facts`).evaluate((line) => {
		const box = line.getBoundingClientRect();
		return [...line.children]
			.map((el) => ({ el, r: el.getBoundingClientRect() }))
			.filter(({ r }) => r.width > 1 && r.height > 1 && r.top < box.bottom - 0.5)
			.sort((a, b) => a.r.left - b.r.left)
			.map(({ el }) => [...el.classList].find((c) => c.startsWith('rr-') && c !== 'rr-fact'));
	});

for (const width of [320, 390, 1366]) {
	for (const density of ['comfortable', 'compact']) {
		test(`other versions are told apart by name, with the parent's facts, ${width} px, ${density}`, async ({
			page,
			mock
		}) => {
			await page.setViewportSize({ width, height: 900 });
			server(mock, () => body(versions(), { collapsed: true, groups: 7 }));
			mock.on('getTorrentSiblings', others);
			await page.goto(`/search?q=lantern&density=${density}`);
			await expect(page.locator('[data-keys-ready]')).toBeVisible();
			await page.locator('main [data-index="0"]').focus();
			await page.keyboard.press('ArrowRight');
			const rows = page.locator('main [data-row="version"]');
			await expect(rows).toHaveCount(3);
			// In Compact a name is drawn in two parts, and is there whole to be read out.
			await expect(
				rows.locator(density === 'compact' ? '.rr-title .cl-whole' : '.rr-title')
			).toHaveText(NAMES);
			await page.evaluate(() => document.fonts.ready.then(() => undefined));
			// A comfortable row has the room to show the whole name, however narrow.
			if (density === 'comfortable')
				for (const title of await rows.locator('.rr-title').all())
					expect(await title.evaluate((t) => t.scrollHeight - t.clientHeight)).toBeLessThanOrEqual(
						0
					);
			// The parent's, in the parent's order. In Compact at 320 px the parent also keeps room for its
			// actions, which a version doesn't have, so it can show one fact fewer.
			const parent = await factsOf(page, 0);
			expect(parent.length).toBeGreaterThanOrEqual(2);
			if (width === 320 && density === 'compact')
				await expect
					.poll(async () => (await factsOf(page, 1)).slice(0, parent.length))
					.toEqual(parent);
			else await expect.poll(() => factsOf(page, 1)).toEqual(parent);
			expect(await cut(page)).toEqual([]);
		});
	}
}

// Real release names are long, and alike up to their end.
const ALIKE = 'The.Lantern.Keeper.Of.The.Northern.Lighthouse.And.The.Last.Winter.2021';
const RESOLUTIONS = ['2160p', '1080p', '720p'] as const;
for (const [width, density, drawer] of [
	[320, 'compact', false],
	[390, 'compact', false],
	[768, 'compact', false],
	[1366, 'compact', true],
	[320, 'comfortable', false],
	[390, 'comfortable', false],
	[768, 'comfortable', false],
	[1440, 'comfortable', true]
] as const) {
	test(`long names that differ only at their end are told apart, ${width} px, ${density}${drawer ? ', drawer' : ''}`, async ({
		page,
		mock
	}) => {
		await page.setViewportSize({ width, height: 900 });
		server(mock, () => body(versions(), { collapsed: true, groups: 7 }));
		mock.on('getTorrentSiblings', {
			...siblings(hashOf(1)),
			other_versions: group(
				RESOLUTIONS.map((resolution, i) =>
					hit({
						id: 50 + i,
						hash: hashOf(50 + i),
						title: 'The Lantern Keeper',
						name: `${ALIKE}.${resolution}.BluRay.x264-GRP`,
						resolution
					})
				)
			)
		});
		await page.goto(`/search?q=lantern&density=${density}`);
		await expect(page.locator('[data-keys-ready]')).toBeVisible();
		await page.locator('main [data-index="0"]').focus();
		await page.keyboard.press('ArrowRight');
		const rows = page.locator('main [data-row="version"]');
		await expect(rows).toHaveCount(3);
		if (drawer) {
			await page.locator('main [data-index="0"]').focus();
			await page.keyboard.press('Enter');
			await expect(page.getByTestId('drawer')).toBeVisible();
		}
		await page.evaluate(() => document.fonts.ready.then(() => undefined));
		// What the eye gets: the name whole, or the resolution beside it, once.
		await expect
			.poll(() =>
				rows.evaluateAll((els) =>
					els.map((row) => {
						const title = row.querySelector('.rr-title')!;
						const whole =
							title.scrollWidth <= title.clientWidth && title.scrollHeight <= title.clientHeight;
						const line = row.querySelector('.rr-facts')!.getBoundingClientRect();
						const said = [...row.querySelectorAll('.rr-extra, [data-testid$="-badge-res"]')]
							.filter((el) => {
								const r = el.getBoundingClientRect();
								return r.width > 2 && r.bottom <= line.bottom + 1 && r.right <= line.right + 1;
							})
							.map((el) => el.textContent!.trim());
						return said.length === 1 ? said[0] : `whole ${whole}, said ${said.join()}`;
					})
				)
			)
			.toEqual([...RESOLUTIONS]);
		// From 768 px the List has the room for the whole name too.
		if (density === 'comfortable' && width >= 768)
			for (const title of await rows.locator('.rr-title').all())
				expect(await title.evaluate((t) => t.scrollHeight - t.clientHeight)).toBeLessThanOrEqual(0);
		expect(await cut(page)).toEqual([]);
	});
}

for (const width of [320, 390, 768]) {
	test(`in Compact, long names of one resolution show their ends, ${width} px`, async ({
		page,
		mock
	}) => {
		await page.setViewportSize({ width, height: 900 });
		server(mock, () => body(versions(), { collapsed: true, groups: 7 }));
		const long = `${ALIKE}.Directors.Cut.Remastered.1080p.BluRay.DTS-HD.MA.5.1`;
		const names = [`${long}.x264-ONE`, `${long}.x265-TWO`, `${long} x265 - SIXX`];
		// Not split: a right-to-left name, cut in two, could read in another order.
		const rtl = `${ALIKE}.${'\u05d0'.repeat(20)}`;
		mock.on('getTorrentSiblings', {
			...siblings(hashOf(1)),
			other_versions: group(
				[...names, rtl].map((name, i) =>
					hit({ id: 50 + i, hash: hashOf(50 + i), name, resolution: '1080p' })
				)
			)
		});
		await page.goto('/search?q=lantern&density=compact');
		await expect(page.locator('[data-keys-ready]')).toBeVisible();
		await page.locator('main [data-index="0"]').focus();
		await page.keyboard.press('ArrowRight');
		const titles = page.locator('main [data-row="version"] .rr-title');
		await expect(titles).toHaveCount(4);
		// Read out and copied, each name is one run of text.
		for (const [i, name] of [...names, rtl].entries()) {
			await expect(titles.nth(i)).toMatchAriaSnapshot(`- text: ${JSON.stringify(name)}`);
			const copied = await titles.nth(i).evaluate((el) => {
				getSelection()!.selectAllChildren(el);
				return getSelection()!.toString();
			});
			expect(copied).toBe(name);
		}
		await page.evaluate(() => getSelection()!.removeAllRanges());
		await page.evaluate(() => document.fonts.ready.then(() => undefined));
		// The end is whole inside the title, after a start that gives way.
		for (let i = 0; i < 3; i++) {
			const seen = await titles.nth(i).evaluate((t) => {
				const [, start, end] = [...t.children] as HTMLElement[];
				const box = t.getBoundingClientRect();
				const at = end!.getBoundingClientRect();
				return {
					cut: start!.scrollWidth > start!.clientWidth,
					end: end!.textContent,
					// Not half a pixel over: the title's own ellipsis would take the end's place.
					whole: at.right <= box.right + 0.01 && at.left >= start!.getBoundingClientRect().right - 1
				};
			});
			expect(seen).toEqual({ cut: true, end: names[i]!.slice(-12), whole: true });
		}
		await expect(titles.nth(3).locator('*')).toHaveCount(0);
		expect(await cut(page)).toEqual([]);
	});
}

for (const [width, scale] of [
	[600, 2],
	[1024, 1]
] as const) {
	test(`in Compact, an end wider than its title is cut with an ellipsis, ${width} px, ${scale * 100}% text`, async ({
		page,
		mock
	}) => {
		if (scale > 1) await enlarge(page, scale);
		await page.setViewportSize({ width, height: 900 });
		server(mock, () => body(versions(), { collapsed: true, groups: 7 }));
		mock.on('getTorrentSiblings', {
			...siblings(hashOf(1)),
			other_versions: group([
				hit({ id: 50, hash: hashOf(50), name: `${ALIKE}.WWMMWWMMWWMM`, resolution: '1080p' })
			])
		});
		await page.goto('/search?q=lantern&density=compact');
		await expect(page.locator('[data-keys-ready]')).toBeVisible();
		await page.locator('main [data-index="0"]').focus();
		await page.keyboard.press('ArrowRight');
		const title = page.locator('main [data-row="version"] .rr-title');
		await expect(title).toBeVisible();
		if (scale === 1) {
			await page.keyboard.press('Enter');
			await expect(page.getByTestId('drawer')).toBeVisible();
		}
		await page.evaluate(() => document.fonts.ready.then(() => undefined));
		const end = await title.evaluate((t) => {
			const el = t.lastElementChild as HTMLElement;
			return {
				cut: el.scrollWidth > el.clientWidth,
				past: el.getBoundingClientRect().right - t.getBoundingClientRect().right,
				dots: getComputedStyle(el).textOverflow
			};
		});
		expect(end.cut).toBe(true);
		expect(end.past).toBeLessThanOrEqual(1);
		expect(end.dots).toBe('ellipsis');
	});
}

for (const density of ['comfortable', 'compact'] as const)
	for (const [width, scale] of [
		[320, 1],
		[390, 1],
		[600, 1],
		[760, 1],
		[1366, 1],
		[390, 2],
		[700, 2]
	] as const) {
		test(`hovering a ${density} row covers no text and moves none, ${width} px at ${scale * 100}% text`, async ({
			page,
			mock
		}) => {
			if (scale > 1) await enlarge(page, scale);
			await page.setViewportSize({ width, height: 900 });
			const name = `${ALIKE}.1080p.BluRay.x264-GRP`;
			server(mock, () =>
				body(
					[
						hit({ id: 1, hash: hashOf(1), title: null, name }),
						hit({ id: 2, hash: hashOf(2), title: ALIKE, name }),
						hit({ id: 3, hash: hashOf(3), title: ALIKE, name, others: 3 })
					],
					{ collapsed: true, groups: 3 }
				)
			);
			await page.goto(`/search?q=lantern&density=${density}`);
			await expect(page.locator('[data-keys-ready]')).toBeVisible();
			await page.evaluate(() => document.fonts.ready.then(() => undefined));
			for (const i of [0, 1, 2]) {
				const row = page.locator(`main [data-index="${i}"]`);
				// Every text line's box, as far as its own line shows it.
				const lines = () =>
					row.evaluate((el) =>
						[...el.querySelectorAll('.rr-title, .rr-raw, .rr-facts > *, .cl-others')]
							.map((e) => {
								const r = e.getBoundingClientRect();
								const line = e.parentElement!.getBoundingClientRect();
								const shown = r.width > 1 && r.height > 1 && r.top < line.bottom - 1;
								return shown ? [r.left, r.top, r.right, r.bottom].map(Math.round) : null;
							})
							.filter((r) => r !== null)
					);
				await page.mouse.move(0, 0);
				const before = await lines();
				expect(before.length).toBeGreaterThan(2);
				await row.hover({ position: { x: 20, y: 20 } });
				await expect(row.locator('.rr-actions')).toHaveCSS('opacity', '1');
				expect(await lines(), `row ${i} moves nothing`).toEqual(before);
				const a = (await row.locator('.rr-actions').boundingBox())!;
				// 3 px: the last of a line is the space under its letters.
				const covered = before.filter(
					([l, t, r, b]) =>
						l! < a.x + a.width - 1 && r! > a.x + 1 && t! < a.y + a.height - 3 && b! > a.y + 3
				);
				expect(covered, `row ${i} covers nothing`).toEqual([]);
			}
		});
	}

test('forced colours keep a rule between rows, and cut nothing for it', async ({ page, mock }) => {
	await page.emulateMedia({ forcedColors: 'active' });
	for (const density of ['comfortable', 'compact']) {
		server(mock, () => body(versions(), { collapsed: true, groups: 7 }));
		await page.goto(`/search?q=lantern&density=${density}`);
		const row = page.locator('main [data-index="2"]');
		await expect(row).toBeVisible();
		await expect(row).toHaveCSS('border-top-style', 'solid');
		await expect(row).toHaveCSS('border-top-width', '1px');
		expect(await cut(page)).toEqual([]);
	}
});

test('a group line that opens nothing has no pointer and no tint', async ({ page, mock }) => {
	await page.setViewportSize({ width: 1366, height: 900 });
	server(mock, () => body(versions(), { collapsed: true, groups: 7 }));
	let answer = () => {};
	const held = new Promise<void>((done) => (answer = done));
	mock.on('getTorrentSiblings', async () => {
		await held;
		return { ...siblings(hashOf(1)), other_versions: group([]) };
	});
	await page.goto('/search?q=lantern&density=comfortable');
	await expect(page.locator('[data-keys-ready]')).toBeVisible();
	await page.locator('main [data-index="0"]').focus();
	await page.keyboard.press('ArrowRight');
	for (const state of ['loading', 'none']) {
		const line = page.locator(`main [data-index]:has([data-row="${state}"])`);
		await expect(line).toBeVisible();
		await line.hover();
		await expect(line).toHaveCSS('cursor', 'auto');
		await expect(line).toHaveCSS('background-color', 'rgba(0, 0, 0, 0)');
		answer();
	}
});

for (const colorMode of ['light', 'dark'] as const) {
	test.describe(`a row is one thing to open, ${colorMode}`, () => {
		test.use({ themeId: `riverstone-${colorMode}`, colorMode });
		test('a rule between rows, the hover tint, the pointer', async ({ page, mock }) => {
			await page.setViewportSize({ width: 1366, height: 900 });
			server(mock, () => body(versions()));
			await page.goto('/search?q=lantern&density=comfortable');
			const row = page.locator('main [data-index="2"]');
			await expect(row).toBeVisible();
			const look = () =>
				row.evaluate((el) => {
					const css = getComputedStyle(el);
					const probe = document.createElement('i');
					probe.style.background = 'var(--color-hover)';
					document.body.append(probe);
					const hover = getComputedStyle(probe).backgroundColor;
					probe.remove();
					return {
						cursor: css.cursor,
						rule: css.boxShadow.includes('inset'),
						tint: css.backgroundColor === hover,
						underline: getComputedStyle(el.querySelector('.rr-title')!).textDecorationLine
					};
				});
			await page.mouse.move(0, 0);
			await expect
				.poll(look)
				.toEqual({ cursor: 'pointer', rule: true, tint: false, underline: 'none' });
			await row.hover();
			await expect
				.poll(look)
				.toEqual({ cursor: 'pointer', rule: true, tint: true, underline: 'underline' });
			await expectNoA11yViolations(page);
		});
	});
}

for (const width of [1366, 1440, 1600])
	test(`beside the drawer at ${width} px, every grouped row without a warning keeps its size, seeders and age (VA-108)`, async ({
		page,
		mock
	}) => {
		await page.setViewportSize({ width, height: 900 });
		const flags = ['private', 'v2', 'ambiguous'];
		server(mock, () => body(versions({ others: 3, flags }), { collapsed: true, groups: 7 }));
		await page.goto('/search?q=lantern&density=comfortable');
		await expect(page.locator('[data-keys-ready]')).toBeVisible();
		await page.locator('main [data-index="0"]').focus();
		await page.keyboard.press('Enter');
		await expect(page.getByTestId('drawer')).toBeVisible();
		for (let i = 0; i < 7; i++)
			await expect
				.poll(() => factsOf(page, i))
				.toEqual(expect.arrayContaining(['rr-size', 'rr-swarm', 'rr-discovered']));
		// Hovering brings the actions, clear of the facts.
		const row = page.locator('main [data-index="2"]');
		await row.hover();
		await expect(row.locator('.rr-actions')).toHaveCSS('opacity', '1');
		const tint = await row.evaluate((el) => getComputedStyle(el).backgroundColor);
		await expect(row.locator('.rr-actions')).toHaveCSS('background-color', tint);
		const facts = (await row.locator('.rr-facts').boundingBox())!;
		const actions = (await row.locator('.rr-actions').boundingBox())!;
		const apart = actions.y + actions.height <= facts.y || actions.x >= facts.x + facts.width;
		expect(apart, JSON.stringify({ facts, actions })).toBe(true);
	});

for (const [width, scale] of [
	[320, 1],
	[320, 2],
	[390, 2],
	[1366, 2]
] as const) {
	test(`Cards at ${scale * 100}% text, ${width} px: no card is cut or lies over the next`, async ({
		page,
		mock
	}) => {
		await page.setViewportSize({ width, height: 1400 });
		await enlarge(page, scale);
		server(mock, () => body(rows(false), { collapsed: true, groups: SHAPES.length }));
		await page.goto('/search?q=lantern&density=cards');
		await expect(page.locator('.cd-tile').first()).toBeVisible();
		await page.evaluate(() => document.fonts.ready.then(() => undefined));
		expect(
			await page.locator('.cd-tile').evaluateAll((tiles) =>
				tiles.flatMap((t) => {
					const name = t.querySelector('.cd-title')!.textContent;
					const row = t.closest('[data-index]')!.getBoundingClientRect();
					const out: string[] = [];
					if (t.scrollHeight > t.clientHeight + 1)
						out.push(`${name}: ${t.scrollHeight} px in ${t.clientHeight}`);
					if (t.getBoundingClientRect().bottom > row.bottom + 0.5)
						out.push(`${name}: past its row`);
					return out;
				})
			)
		).toEqual([]);
	});
}
