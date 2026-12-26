// Plan row 20: 200% zoom, text spacing (WCAG 1.4.12), forced colours, reduced motion and print, on the
// main screens at 1366 px. From the early part's check-zoom-and-text-spacing.mjs.
// PASS='zoom|print' picks passes.
import { launch, context, settle, wake, probe, shot, save, only, OUT } from './lib.mjs';
import { routes } from './routes.mjs';

const KEY = new Set(['search-q', 'search-browse', 'search-table', 'detail', 'compare', 'discover', 'alerts', 'insights', 'insights-fetch', 'settings', 'settings-crawler', 'settings-filters', 'settings-security', 'settings-sources', 'settings-logging', 'logs', 'help', 'login']);
const SPACING = '* { line-height: 1.5 !important; letter-spacing: 0.12em !important; word-spacing: 0.16em !important; } p { margin-bottom: 2em !important; }';
/** 200% zoom at 1366 px is a 683 px page at twice the density. */
const PASSES = {
	zoom: { ctx: { width: 683, height: 450, scale: 2 } },
	spacing: { ctx: { width: 1366 }, css: SPACING },
	forced: { ctx: { width: 1366, forcedColors: 'active' } },
	reduced: { ctx: { width: 1366, reducedMotion: 'reduce' } },
	print: { ctx: { width: 1366 }, print: true }
};
const pick = new RegExp(process.env.PASS ?? '.');

/** Controls whose own text doesn't fit them. */
const cutControls = () => {
	const out = [];
	for (const el of document.querySelectorAll('button, a.btn, [role=tab], label, th, .badge')) {
		const r = el.getBoundingClientRect();
		if (r.width >= 2 && (el.scrollWidth > el.clientWidth + 2 || el.scrollHeight > el.clientHeight + 4)) out.push(`${el.tagName.toLowerCase()} "${(el.textContent || '').trim().slice(0, 24)}"`);
	}
	return out.slice(0, 8);
};
/** Anything that still moves with reduced motion. */
const moving = () =>
	document
		.getAnimations()
		.filter((a) => a.playState === 'running' && (a.effect?.getComputedTiming().duration ?? 0) > 0)
		.map((a) => `${a.effect?.target?.tagName?.toLowerCase() ?? '?'} ${a.animationName ?? a.transitionProperty ?? 'script'}`)
		.slice(0, 8);

const browser = await launch();
const R = (await routes(browser)).filter(([name]) => KEY.has(name) && only.test(name));
const res = {};
for (const [pass, { ctx: opts, css, print }] of Object.entries(PASSES)) {
	if (!pick.test(pass)) continue;
	for (const mode of ['light', 'dark'])
		for (const [name, path, extra] of R) {
			const ctx = await context(browser, { ...opts, mode, signedIn: extra?.signedIn ?? true });
			const page = await ctx.newPage();
			await page.goto(path, { waitUntil: 'domcontentloaded' });
			await settle(page);
			await wake(page);
			const id = `access-${pass}-${name}-${mode}`;
			if (print) {
				await page.pdf({ path: `${OUT}/${id}.pdf`, format: 'A4', printBackground: false });
				await page.emulateMedia({ media: 'print' });
			}
			// The page's own policy stops a style tag, so the sheet is adopted by script.
			if (css)
				await page.evaluate((text) => {
					const sheet = new CSSStyleSheet();
					sheet.replaceSync(text);
					document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
				}, css);
			await settle(page);
			const p = await probe(page);
			res[id] = { hOverflow: p.hOverflow, poke: p.poke, clipped: p.clipped, cut: await page.evaluate(cutControls), moving: pass === 'reduced' ? await page.evaluate(moving) : undefined };
			await shot(page, id, false);
			console.log(id, JSON.stringify({ ...res[id], clipped: res[id].clipped.length, poke: res[id].poke.length }));
			await ctx.close();
		}
}
save('_access', res);
await browser.close();
