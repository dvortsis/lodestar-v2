// Every route in every cell: a full-page screenshot, the probe (overflow, clipped text, target
// sizes) and axe. From docs/review/v1/early/scripts/sweep.mjs; Workers is in, the routes and cells
// are shared (routes.mjs, lib.mjs), and a cell may name a language: `CELLS='390:light:zh'`.
//
// Cells: every width in Riverstone light and dark, then one `theme` cell per width in which each
// route gets the next of the 23 other families, alternating light and dark. THEME_OFFSET shifts the
// rotation. A cell already in OUT is skipped, so a stopped run goes on; FORCE=1 makes them again.
import { existsSync } from 'node:fs';
import { launch, context, watch, settle, wake, probe, axe, save, shot, box, cells, only, OUT, FAMILIES, WIDTHS } from './lib.mjs';
import { routes } from './routes.mjs';

const browser = await launch();
const ROUTES = await routes(browser);
const DEFAULT_CELLS = WIDTHS.flatMap((w) => [`${w}:light`, `${w}:dark`, `${w}:theme`]).join(',');
const CELLS = cells(DEFAULT_CELLS);
const OFFSET = +(process.env.THEME_OFFSET ?? 0);

const summary = [];
async function visit(ctx, cell, path) {
	const page = await ctx.newPage();
	const log = watch(page);
	try {
		await page.goto(path, { waitUntil: 'domcontentloaded' });
		const s1 = await settle(page);
		await wake(page);
		const s2 = await settle(page);
		const p = await probe(page);
		let a = [];
		try {
			a = await axe(page);
		} catch (e) {
			a = [{ id: 'axe-failed', help: String(e).slice(0, 200), n: 0, targets: [] }];
		}
		await shot(page, cell);
		const settled = s1.ok && s2.ok;
		save(cell, { cell, path, settled, probe: p, axe: a, log: JSON.parse(JSON.stringify(log)) });
		summary.push({ cell, theme: p.theme, settled, hOverflow: p.hOverflow, poke: p.poke.length, small: p.smallCount, tiny: p.tiny.length, clipped: p.clippedCount, axe: a.map((v) => `${v.id}:${v.impact}(${v.n})`).join(','), errs: log.console.length + log.pageErrors.length, http: log.http.join(' | ').slice(0, 200) });
		console.log(JSON.stringify(summary.at(-1)));
	} catch (e) {
		console.log(`FAIL ${cell}: ${String(e).slice(0, 300)}`);
	} finally {
		await page.close();
	}
}

for (const { width, mode: kind, locale } of CELLS) {
	const base = { ...box(width), locale: locale === 'zh' ? 'zh-CN' : undefined };
	const ctxs = {};
	const ctxFor = async (opts) => {
		const k = JSON.stringify(opts);
		return (ctxs[k] ??= await context(browser, { ...base, ...opts }));
	};
	for (const [i, [name, path, extra]] of ROUTES.entries()) {
		if (!only.test(name)) continue;
		let opts, tag;
		if (kind === 'theme') {
			const n = i + WIDTHS.indexOf(width) * 3 + OFFSET;
			const id = `${FAMILIES[n % FAMILIES.length]}-${n % 2 ? 'dark' : 'light'}`;
			opts = { theme: id, signedIn: extra?.signedIn ?? true };
			tag = id;
		} else {
			opts = { mode: kind, signedIn: extra?.signedIn ?? true };
			tag = kind;
		}
		const cell = `${name}@${width}-${tag}${locale ? `-${locale}` : ''}`;
		if (existsSync(`${OUT}/${cell}.json`) && !process.env.FORCE) continue;
		await visit(await ctxFor(opts), cell, path);
		// A theme's context is used once. Left open, they reach the server's limit of connections.
		if (kind === 'theme')
			for (const k of Object.keys(ctxs)) {
				await ctxs[k].close();
				delete ctxs[k];
		}
	}
	for (const c of Object.values(ctxs)) await c.close();
}
save(`_summary-${process.pid}`, summary);
await browser.close();
