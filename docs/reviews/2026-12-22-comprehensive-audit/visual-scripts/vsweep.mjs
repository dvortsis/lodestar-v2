// Every route x width x mode: full-page screenshot, probe, axe.
import { existsSync } from 'node:fs';
import { launch, context, watch, settle, wake, probe, axe, save, shot, OUT } from '../../../review/2026-11-13-ui-ux/scripts/lib.mjs';
import { routes } from './vroutes.mjs';
const only = process.env.ONLY ? new RegExp(process.env.ONLY) : null;
const CELLS = (process.env.CELLS ?? '1366:light,1366:dark,390:light,390:dark,768:light,320:light,1920:light').split(',').map((c) => c.split(':'));
const browser = await launch();
let ROUTES; const summary = [];
for (const [w, mode] of CELLS) {
	const width = +w;
	const ctx = await context(browser, { width, height: width < 700 ? 800 : 900, mode, coarse: width < 700, locale: process.env.LOCALE, theme: process.env.THEME ? JSON.parse(process.env.THEME) : undefined });
	const page = await ctx.newPage();
	const log = watch(page);
	ROUTES ??= await routes(page);
	for (const [name, path] of ROUTES) {
		if (only && !only.test(name)) continue;
		const cell = `${process.env.PREFIX ?? ''}${name}@${w}-${mode}`;
		if (existsSync(`${OUT}/${cell}.json`) && !process.env.FORCE) continue;
		log.console.length = log.pageErrors.length = log.failed.length = log.http.length = 0;
		try {
			await page.goto(path, { waitUntil: 'domcontentloaded' });
			await settle(page); await wake(page); await settle(page, 400);
			const p = await probe(page);
			let a = [];
			if (!process.env.NOAXE) { try { a = await axe(page); } catch (e) { a = [{ id: 'axe-failed', help: String(e).slice(0, 200), n: 0, targets: [] }]; } }
			await shot(page, cell);
			save(cell, { cell, path, probe: p, axe: a, log: JSON.parse(JSON.stringify(log)) });
			summary.push({ cell, hOverflow: p.hOverflow, poke: p.poke.length, small: p.smallCount, tiny: p.tiny.length, clipped: p.clippedCount, axe: a.map((v) => `${v.id}(${v.n})`).join(','), errs: log.console.length + log.pageErrors.length, http: log.http.join(' | ').slice(0, 200) });
			console.log(JSON.stringify(summary.at(-1)));
		} catch (e) { console.log(`FAIL ${cell}: ${String(e).slice(0, 300)}`); }
	}
	await ctx.close();
}
save(`_summary-${process.env.PREFIX ?? ''}${Date.now()}`, summary);
await browser.close();
