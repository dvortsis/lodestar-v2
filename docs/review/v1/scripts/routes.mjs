// The routes every M8-DR script visits. The settings sections and help pages are read from the app, so
// the list follows `main`; torrent hashes come from fixture.json.
import { readFileSync } from 'node:fs';
import { context, settle, FIXDIR } from './lib.mjs';

const man = JSON.parse(readFileSync(`${FIXDIR()}/fixture.json`, 'utf8'));
const lantern = man.torrents.filter((t) => t.name.includes('Lantern')).slice(0, 4);
const pack = man.torrents.find((t) => t.name.startsWith('Field Recordings Archive'));
if (lantern.length < 3 || !pack) throw new Error('fixture.json lacks the Lantern or Field Recordings torrents');
export const HASH = lantern[0].hash;
export const PACK = pack.hash;

/** [name, path, { signedIn: false }?][] */
export async function routes(browser) {
	const ctx = await context(browser, { width: 1366 });
	const page = await ctx.newPage();
	const list = async (at) => {
		await page.goto(`/${at}`);
		await page.waitForSelector(`a[href^="/${at}/"]`, { timeout: 15000 });
		await settle(page);
		return page.$$eval(`a[href^="/${at}/"]`, (as) => [...new Set(as.map((a) => new URL(a.href).pathname.split('/')[2]).filter(Boolean))]);
	};
	// Companions hides itself where this copy can't run one, as on a fixture; its page still opens.
	const sections = [...new Set([...(await list('settings')), 'companions'])];
	const help = await list('help');
	await ctx.close();
	console.log('settings sections:', sections.join(' '));
	console.log('help pages:', help.join(' '));
	return [
	['login', '/login', { signedIn: false }],
		['welcome', '/welcome'],
		['search-empty', '/search'],
		['search-q', '/search?q=lantern'],
		['search-browse', '/search?browse=1'],
		['search-compact', '/search?q=lantern&density=compact'],
		['search-table', '/search?q=lantern&view=table'],
		['search-cards', '/search?q=lantern&density=cards'],
		['search-drawer', `/t/${lantern[0].hash}?q=lantern`],
		['search-pattern', '/search?q=' + encodeURIComponent('/lantern.*(2160p|1080p)/')],
		['search-none', '/search?q=zzzzqqqxxnotfound'],
		['search-badq', '/search?q=size%3A%3E%3Ebanana+%28'],
		['detail', `/t/${lantern[0].hash}`],
		['detail-pack', `/t/${pack.hash}`],
		['detail-missing', `/t/${'f'.repeat(40)}`],
		['compare', `/compare?h=${lantern.map((t) => t.hash).slice(0, 3).join(',')}`],
		['compare-empty', '/compare'],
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
		...help.map((s) => [`help-${s}`, `/help/${s}`]),
		['settings', '/settings'],
		...sections.map((s) => [`settings-${s}`, `/settings/${s}`]),
		['notfound', '/nope/nothing']
	];
}
