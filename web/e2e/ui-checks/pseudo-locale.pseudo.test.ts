// UI check (review 02 §3c): every route, built from the pseudo-locale catalogue (messages ~35 %
// longer, accented, wrapped in ⟦ ⟧; scripts/pseudo-locale.mjs), at a phone and a desktop width.
// It fails on:
//   - a page wider than its viewport (horizontal overflow);
//   - text clipped without an ellipsis (the ⟧ end mark shows where text is cut);
//   - hard-coded English: a visible text, label, title, placeholder or alt that holds a run of
//     plain Latin letters. Every letter of every catalogue message is accented, so a plain run did
//     not come from the catalogue.
// Runs only in the `pseudo` project, against its own build: on pull requests, nightly and on manual dispatch.
// The page is read once settled (support/settle.ts: no busy region or skeleton left), so a level
// that loads late, such as Insights' Segments, is checked on every run, not only when it happens to
// arrive first. It's read at rest, too: a row that slides into place sticks out of its panel
// meanwhile. Waits are conditions with a 10 s deadline; no fixed sleeps.
import type { Page } from '@playwright/test';
import { plainEnglish } from '../../scripts/pseudo-locale.mjs';
import { overviewFixture } from '../../src/lib/features/insights/overview/fixtures';
import { freezeClock } from '../snapshot';
import { ROUTES, type RouteCase } from '../support/routes';
import { settle } from '../support/settle';
import { expect as baseExpect, test } from '../support/test';

const expect = baseExpect.configure({ timeout: 10_000 });

// Insights' other stage pages share a component with the one in ROUTES, but not their numbers, notes
// and tables. Only here: in ROUTES they would add to every project. Their data is the mock's default
// (support/test.ts).
const STAGES: RouteCase[] = ['fetch', 'understand', 'index', 'serve'].map((stage) => ({
	name: `insights-stage-${stage}`,
	path: `/insights/${stage}`
}));

const WIDTHS = [
	{ name: 'phone', width: 390, height: 800 },
	{ name: 'desktop', width: 1366, height: 900 }
];

/**
 * Names the server sends, which the page shows as they are: data, like a torrent's name, not
 * catalogue messages. Insights' by-source panel names each source by the name its plugin reports
 * (`sourceLabel`; the route's mock is `overviewFixture`), except the DHT, which the app names "DHT"
 * itself (by key, or by the name "Mainline DHT"), so those are left out here as they are there.
 * Keyed by the panel's test id: only a text node inside that panel that is exactly one of these
 * names is let through, never an attribute and never the same word elsewhere on the page.
 */
const SERVER_NAMES: Record<string, ReadonlySet<string>> = {
	'insights-by-source-panel': new Set(
		overviewFixture()
			.segments.by_source.filter(
				(s) => s.key !== 'dht' && s.name && s.name !== s.key && s.name !== 'Mainline DHT'
			)
			.map((s) => s.name!)
	)
};
const serverName = (t: Text) =>
	!t.attr && !!t.panel && (SERVER_NAMES[t.panel]?.has(t.text) ?? false);

/** Whether every animation that ends has ended (one that repeats for ever is left out). */
const atRest = (page: Page) =>
	page.evaluate(() =>
		document
			.getAnimations()
			.every((a) => a.playState !== 'running' || a.effect?.getComputedTiming().endTime === Infinity)
	);

interface Finding {
	kind: 'english' | 'clipped' | 'overflow';
	where: string;
	text: string;
}

interface Text {
	where: string;
	text: string;
	tag: string;
	testid: string | null;
	time: boolean;
	/** The attribute the text came from, or null for a text node. */
	attr: string | null;
	/** The test id of the nearest panel (`[data-testid$="-panel"]`) around it, if any. */
	panel: string | null;
}

/**
 * What a person or a screen reader gets from the page: every visible text and label, with the
 * element it is on (judged for hard-coded English in Node, where `plainEnglish` and its allowances
 * live and are unit-tested), and the clipped text and overflow found in the page itself.
 */
async function collect(page: Page): Promise<{ texts: Text[]; found: Finding[] }> {
	return page.evaluate(() => {
		const texts: Text[] = [];
		const found: Finding[] = [];
		const where = (el: Element) =>
			el.tagName.toLowerCase() +
			(el.getAttribute('data-testid') ? `[data-testid=${el.getAttribute('data-testid')}]` : '') +
			(el.getAttribute('role') ? `[role=${el.getAttribute('role')}]` : '');
		const add = (el: Element, value: string, attr: string | null = null) =>
			texts.push({
				where: where(el) + (attr ? `@${attr}` : ''),
				text: value,
				tag: el.tagName.toLowerCase(),
				testid: el.getAttribute('data-testid'),
				time: !!el.closest('time'),
				attr,
				panel: el.closest('[data-testid$="-panel"]')?.getAttribute('data-testid') ?? null
			});
		// The boot shell (src/app.html) is static English by design: it paints before the app loads and
		// the app drops it for any other locale. Its copy is checked by boot-shell.routes.test.ts.
		const inBoot = (el: Element) => !!el.closest('#boot, #boot-header');
		// The legal notice's body and its summary are the server's English, shown as they are. Only the text
		// is skipped: the section's own label comes from the catalogue and is checked.
		const inLegal = (el: Element) =>
			!!el.closest('[data-testid="legal-notice"], [data-testid="legal-summary"]');
		const visible = (el: Element) => {
			if (inBoot(el)) return false;
			for (let e: Element | null = el; e; e = e.parentElement) {
				const cs = getComputedStyle(e);
				if (cs.display === 'none' || cs.visibility === 'hidden') return false;
			}
			return true;
		};

		// Text nodes (screen-reader-only text counts: a person with a screen reader hears it).
		const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
		for (let n = walker.nextNode(); n; n = walker.nextNode()) {
			const parent = n.parentElement;
			const value = (n.textContent ?? '').trim();
			if (!parent || !value || /^(SCRIPT|STYLE|NOSCRIPT|TEMPLATE)$/.test(parent.tagName)) continue;
			if (!visible(parent) || inLegal(parent)) continue;
			add(parent, value);
		}
		// Attributes that are read or shown.
		for (const el of document.body.querySelectorAll('[aria-label],[title],[placeholder],[alt]')) {
			if (!visible(el)) continue;
			for (const attr of ['aria-label', 'title', 'placeholder', 'alt']) {
				const value = el.getAttribute(attr)?.trim();
				if (value) add(el, value, attr);
			}
		}
		// Clipped text: cut off at its own edge with no ellipsis or line clamp to say so, sideways or
		// down. Screen-reader-only boxes (1 px, clipped on purpose) are not clipped text.
		for (const el of document.body.querySelectorAll('*')) {
			const cs = getComputedStyle(el);
			if (cs.display === 'none') continue;
			if (cs.width === '1px' || cs.height === '1px' || cs.clipPath === 'inset(50%)') continue;
			if (!(el.textContent ?? '').includes('⟦')) continue;
			const clip = /^(hidden|clip)$/;
			const sideways =
				clip.test(cs.overflowX) &&
				cs.textOverflow !== 'ellipsis' &&
				el.scrollWidth > el.clientWidth + 1;
			const down =
				clip.test(cs.overflowY) &&
				!/^[1-9]/.test(cs.getPropertyValue('-webkit-line-clamp')) &&
				el.scrollHeight > el.clientHeight + 1;
			if (sideways || down)
				found.push({
					kind: 'clipped',
					where: `${where(el)}${down && !sideways ? ' (down)' : ''}`,
					text: (el.textContent ?? '').trim().slice(0, 80)
				});
		}
		if (document.documentElement.scrollWidth > window.innerWidth)
			found.push({
				kind: 'overflow',
				where: 'html',
				text: `${document.documentElement.scrollWidth} px wide in ${window.innerWidth} px`
			});
		return { texts, found };
	});
}

for (const size of WIDTHS) {
	test.describe(`pseudo-locale, ${size.name}`, () => {
		test.use({ viewport: { width: size.width, height: size.height } });

		for (const route of [...ROUTES, ...STAGES]) {
			test(`${route.name}: fits, is not clipped, has no hard-coded English`, async ({
				page,
				go,
				mock
			}) => {
				await freezeClock(page);
				route.mock?.(mock);
				await go(route.path);
				// The page shows pseudo text: proves this is the pseudo build, and the page has rendered.
				await expect(page.locator('main').first()).toContainText('⟦');
				// Then settled: the route's own ready condition and no loading placeholder left. Not its
				// heading, which this build writes in pseudo text.
				await settle(page, { ready: route.ready });
				await expect.poll(() => atRest(page)).toBe(true);
				const { texts, found } = await collect(page);
				const english: Finding[] = texts
					.filter((t) => !serverName(t))
					.filter((t) =>
						plainEnglish(t.text, { route: route.name, tag: t.tag, testid: t.testid, time: t.time })
					)
					.map((t) => ({ kind: 'english', where: t.where, text: t.text }));
				const findings = [...english, ...found];
				expect(findings.map((f) => `${f.kind} ${f.where}: ${f.text}`)).toEqual([]);
			});
		}
	});
}
