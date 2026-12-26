// Opens every menu, drop-down, disclosure, popover and dialog opener on every route, one at a time,
// and screenshots the viewport with the layer open. Never clicks inside a layer.
// Copy of docs/reviews/2026-12-22-comprehensive-audit/visual-scripts/vpopups.mjs for M8-DR. Changes:
// the shared library, routes and cells; a theme id as the cell's mode (`CELL='1366:nord-dark'`).
import { launch, context, watch, settle, wake, save, only, OUT } from './lib.mjs';
import { routes } from './routes.mjs';
const [w, mode] = (process.env.CELL ?? '1366:light').split(':');
const width = +w, coarse = width < 700;
const browser = await launch();
const ctx = await context(browser, { width, height: coarse ? 800 : 900, ...(/^(light|dark)$/.test(mode) ? { mode } : { theme: mode }), coarse });
const page = await ctx.newPage(); const log = watch(page);
const ROUTES = (await routes(browser)).filter(([, , extra]) => extra?.signedIn !== false);
// Buttons whose click acts at once on the server or ends the session: never clicked.
const NEVER = /sign out|log out|restart|shut ?down|stop the server|install update|update now|roll ?back/i;
const SEL = '[aria-haspopup],[aria-expanded],summary,select,[role=combobox],button[popovertarget],[data-menu-trigger]';
const LAYER = '[role=menu],[role=listbox],[role=dialog],[role=alertdialog],[role=tooltip],dialog[open],[popover]';
const list = (deep) => page.evaluate(({ SEL, deep }) => {
	const vis = (el) => { const r = el.getBoundingClientRect(); const cs = getComputedStyle(el); return r.width > 1 && r.height > 1 && cs.visibility !== 'hidden' && cs.display !== 'none'; };
	const label = (el) => (el.getAttribute('aria-label') || el.textContent || el.getAttribute('title') || el.getAttribute('name') || el.id || el.tagName).trim().replace(/\s+/g, ' ').slice(0, 60);
	const els = [...document.querySelectorAll(deep ? 'button:not([disabled]),[role=button]' : SEL)].filter(vis).filter((el) => !el.closest('[role=dialog],[role=menu],[role=listbox],dialog[open]'));
	const known = deep ? new Set(document.querySelectorAll(SEL)) : new Set();
	document.querySelectorAll('[data-va]').forEach((e) => e.removeAttribute('data-va'));
	els.forEach((el, i) => el.setAttribute('data-va', String(i)));
	return els.map((el, i) => ({ i, skip: known.has(el) || el.getAttribute('type') === 'submit', tag: el.tagName.toLowerCase(), label: label(el), pop: el.getAttribute('aria-haspopup'), exp: el.getAttribute('aria-expanded'), testid: el.getAttribute('data-testid'), opts: el.tagName === 'SELECT' ? [...el.options].map((o) => o.textContent.trim()).slice(0, 40) : undefined }));
}, { SEL, deep });
const layers = () => page.evaluate((LAYER) => [...document.querySelectorAll(LAYER)].filter((el) => { const r = el.getBoundingClientRect(); const cs = getComputedStyle(el); return r.width > 1 && r.height > 1 && cs.visibility !== 'hidden' && cs.display !== 'none' && +cs.opacity > 0.05; }).map((el) => { const r = el.getBoundingClientRect(); return { role: el.getAttribute('role') || el.tagName.toLowerCase(), label: (el.getAttribute('aria-label') || el.querySelector('h1,h2,h3')?.textContent || '').trim().slice(0, 60), box: [Math.round(r.left), Math.round(r.top), Math.round(r.right), Math.round(r.bottom)], offscreen: r.left < -1 || r.top < -1 || r.right > innerWidth + 1 || r.bottom > innerHeight + 1, items: [...el.querySelectorAll('[role=menuitem],[role=option],[role=menuitemradio],[role=menuitemcheckbox]')].map((i) => i.textContent.trim().replace(/\s+/g, ' ').slice(0, 50)).slice(0, 40), text: el.innerText.trim().replace(/\s+/g, ' ').slice(0, 300) }; }), LAYER);
const slug = (s) => s.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '').slice(0, 36) || 'x';
const deep = !!process.env.DEEP;
const index = [];
for (const [name, path] of ROUTES) {
	if (!only.test(name)) continue;
	const load = async (tag = true) => { await page.goto(path, { waitUntil: 'domcontentloaded' }); await settle(page); await wake(page); await settle(page, 300); if (tag) await list(deep); };
	try { await load(false); } catch (e) { console.log('FAIL load', name); continue; }
	const base = await layers();
	const cands = await list(deep);
	console.log(name, 'candidates', cands.length);
	let n = 0;
	for (const c of cands) {
		if (c.skip || NEVER.test(c.label)) continue;
		if (++n > (deep ? 60 : 45)) break;
		const rec = { route: name, path, cell: `${w}-${mode}`, deep, ...c };
		try {
			if (page.url().replace(/^https?:\/\/[^/]+/, '') !== path) await load();
			let el = page.locator(`[data-va="${c.i}"]`);
			if (!(await el.count())) { await list(deep); el = page.locator(`[data-va="${c.i}"]`); }
			await el.scrollIntoViewIfNeeded({ timeout: 2000 }).catch(() => {});
			if (c.tag === 'select') { await el.focus(); rec.kind = 'native-select'; }
			else {
				const press = () => (coarse ? el.tap({ timeout: 2500 }) : el.click({ timeout: 2500 }));
				// An earlier click may have closed the group this one is in: once more on a fresh page.
				await press().catch(async () => { await load(); await press(); });
			}
			await settle(page, 350);
			const now = await layers();
			const opened = now.filter((l) => !base.some((b) => b.role === l.role && b.label === l.label && b.box.join() === l.box.join()));
			rec.navigated = page.url().replace(/^https?:\/\/[^/]+/, '') !== path ? page.url().replace(/^https?:\/\/[^/]+/, '') : undefined;
			rec.opened = opened;
			rec.expAfter = await el.getAttribute('aria-expanded', { timeout: 500 }).catch(() => null);
			const changed = opened.length || rec.kind || (c.exp !== null && rec.expAfter !== c.exp);
			if (changed && !rec.navigated) {
				rec.shot = `pop-${deep ? 'deep-' : ''}${name}@${w}-${mode}--${String(n).padStart(2, '0')}-${slug(c.label)}.png`;
				await page.screenshot({ path: `${OUT}/${rec.shot}`, fullPage: false, animations: 'disabled' });
			}
			if (deep && !changed) rec.noLayer = true;
			// close
			await page.keyboard.press('Escape'); await settle(page, 150);
			if ((await layers()).length > base.length || deep) await load();
			else if (c.tag === 'summary' || (c.exp !== null && rec.expAfter === 'true' && !opened.length)) { await el.click({ timeout: 1500 }).catch(() => {}); await settle(page, 150); }
		} catch (e) { rec.error = String(e).slice(0, 160); await load().catch(() => {}); }
		index.push(rec);
	}
}
save(`_popups-${deep ? 'deep-' : ''}${w}-${mode}${process.env.ONLY ? '-' + slug(process.env.ONLY) : ''}`, index);
console.log('done', index.length, 'shots', index.filter((r) => r.shot).length, 'errors', index.filter((r) => r.error).length);
console.log(JSON.stringify(log).slice(0, 600));
await browser.close();
