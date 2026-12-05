// Copy of docs/review/2026-11-13-ui-ux/scripts/sweep.mjs for M8-DR-a (docs/review/v1/early).
// Changes: the eight widths of M8-DR, Riverstone light and dark plus a rotating theme sample, the
// M8-DR-a route list (no Workers; settings sections and help pages read from the app itself), the
// signed-out routes, and condition waits (lib.mjs settle) instead of fixed sleeps.
//
// Cells: every width in Riverstone light and dark, then one `theme` cell per width in which each
// route gets the next of the 23 other families, alternating light and dark, so a full run shows
// every family on several screens. THEME_OFFSET shifts the rotation for a second run.
if (!process.env.FIXDIR) throw new Error('set FIXDIR to the fixture folder (see the README)');
import { readFileSync, existsSync } from 'node:fs';
import { launch, context, watch, settle, wake, probe, axe, save, shot, OUT, FAMILIES } from './lib.mjs';

const FIX = process.env.FIXDIR;
const man = JSON.parse(readFileSync(`${FIX}/fixture.json`, 'utf8'));
const lantern = man.torrents.filter((t) => t.name.includes('Lantern')).slice(0, 4);
const pack = man.torrents.find((t) => t.name.startsWith('Field Recordings Archive'));
if (lantern.length < 3 || !pack) throw new Error('fixture.json lacks the Lantern or Field Recordings torrents');

// Out of scope for M8-DR-a (runner brief): the Workers screen and fleet states (WK-16 via WK-G).
const EXCLUDE_SECTIONS = new Set(['workers']);

const browser = await launch();

// Discover the settings sections and help pages from the app, so the list follows main.
async function discover() {
	const ctx = await context(browser, { width: 1366 });
	const page = await ctx.newPage();
	await page.goto('/settings');
	await settle(page);
	const sections = await page.$$eval('a[href^="/settings/"]', (as) => [...new Set(as.map((a) => new URL(a.href).pathname.split('/')[2]).filter(Boolean))]);
	await page.goto('/help');
	await settle(page);
	const help = await page.$$eval('a[href^="/help/"]', (as) => [...new Set(as.map((a) => new URL(a.href).pathname.split('/')[2]).filter(Boolean))]);
	await ctx.close();
	return { sections: sections.filter((s) => !EXCLUDE_SECTIONS.has(s)), help };
}
const found = await discover();
console.log('settings sections:', found.sections.join(' '));
console.log('help pages:', found.help.join(' '));
const HELP_ALL = process.env.HELP_ALL === '1';

const ROUTES = [
	['login', '/login', { signedIn: false }],
	['welcome', '/welcome'],
	['search-empty', '/search'],
	['search-q', '/search?q=lantern'],
	['search-browse', '/search?browse=1'],
	['search-compact', '/search?q=lantern&density=compact'],
	['search-none', '/search?q=zzzzqqqxxnotfound'],
	['search-badq', '/search?q=size%3A%3E%3Ebanana+%28'],
	['detail', `/t/${lantern[0].hash}`],
	['detail-pack', `/t/${pack.hash}`],
	['detail-missing', `/t/${'f'.repeat(40)}`],
	['compare', `/compare?h=${lantern.map((t) => t.hash).slice(0, 3).join(',')}`],
	['discover', '/discover'],
	['alerts', '/alerts'],
	['alert-1', '/alerts/1'],
	['insights', '/insights'],
	['insights-discover', '/insights/discover'],
	['insights-fetch', '/insights/fetch'],
	['insights-understand', '/insights/understand'],
	['insights-index', '/insights/index'],
	['insights-serve', '/insights/serve'],
	['logs', '/logs'],
	['help', '/help'],
	...(HELP_ALL ? found.help : found.help.slice(0, 1)).map((s) => [`help-${s}`, `/help/${s}`]),
	['settings', '/settings'],
	...found.sections.map((s) => [`settings-${s}`, `/settings/${s}`]),
	['notfound', '/nope/nothing']
];

const only = process.env.ONLY ? new RegExp(process.env.ONLY) : null;
const WIDTHS = [320, 390, 768, 1024, 1366, 1440, 1920, 2560];
const DEFAULT_CELLS = WIDTHS.flatMap((w) => [`${w}:light`, `${w}:dark`, `${w}:theme`]).join(',');
const CELLS = (process.env.CELLS ?? DEFAULT_CELLS).split(',').map((c) => c.split(':'));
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

for (const [w, kind] of CELLS) {
	const width = +w;
	const base = { width, height: width < 700 ? 800 : 900, coarse: width < 700 };
	const ctxs = {};
	const ctxFor = async (opts) => {
		const k = JSON.stringify(opts);
		return (ctxs[k] ??= await context(browser, { ...base, ...opts }));
	};
	for (const [i, [name, path, extra]] of ROUTES.entries()) {
		if (only && !only.test(name)) continue;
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
		const cell = `${name}@${w}-${tag}`;
		if (existsSync(`${OUT}/${cell}.json`) && !process.env.FORCE) continue;
		await visit(await ctxFor(opts), cell, path);
	}
	for (const c of Object.values(ctxs)) await c.close();
}
save(`_summary-${process.pid}`, summary);
await browser.close();
