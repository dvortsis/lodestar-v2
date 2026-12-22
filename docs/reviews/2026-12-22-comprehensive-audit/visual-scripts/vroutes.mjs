// Route list for the 2026-12-22 visual audit: seeds plus links discovered in the running app.
import { readFileSync } from 'node:fs';
import { settle, wake } from '../../../review/2026-11-13-ui-ux/scripts/lib.mjs';
const FIX = process.env.FIXDIR ?? '/tmp/lodestar-fixture';
export async function routes(page) {
	const man = JSON.parse(readFileSync(`${FIX}/fixture.json`, 'utf8'));
	const lantern = man.torrents.filter((t) => t.name.includes('Lantern')).slice(0, 4);
	const pack = man.torrents.find((t) => t.name.startsWith('Field Recordings Archive')) ?? man.torrents[0];
	const first = lantern[0] ?? man.torrents[0];
	const R = [
		['search-empty', '/search'],
		['search-q', '/search?q=lantern'],
		['search-browse', '/search?browse=1'],
		['search-compact', '/search?q=lantern&density=compact'],
		['search-table', '/search?q=lantern&view=table'],
		['search-cards', '/search?q=lantern&density=cards'],
		['search-none', '/search?q=zzzzqqqxxnotfound'],
		['search-badq', '/search?q=size%3A%3E%3Ebanana+%28'],
		['search-drawer', `/t/${first.hash}?q=lantern`],
		['detail', `/t/${first.hash}`],
		['detail-pack', `/t/${pack.hash}`],
		['detail-missing', `/t/${'f'.repeat(40)}`],
		['compare', `/compare?h=${(lantern.length >= 2 ? lantern : man.torrents).map((t) => t.hash).slice(0, 3).join(',')}`],
		['compare-empty', '/compare'],
		['discover', '/discover'],
		['alerts', '/alerts'],
		['alert-1', '/alerts/1'],
		['insights', '/insights'],
		['settings', '/settings'],
		['logs', '/logs'],
		['help', '/help'],
		['welcome', '/welcome'],
		['notfound', '/nope/nothing']
	];
	const seen = new Set(R.map((r) => r[1]));
	for (const [hub, prefix] of [['/settings', '/settings/'], ['/help', '/help/'], ['/insights', '/insights/']]) {
		await page.goto(hub, { waitUntil: 'domcontentloaded' });
		await settle(page); await wake(page); await settle(page, 400);
		const hrefs = await page.evaluate((p) => [...new Set([...document.querySelectorAll('a[href]')].map((a) => new URL(a.href, location.href)).filter((u) => u.origin === location.origin && u.pathname.startsWith(p) && u.pathname.length > p.length).map((u) => u.pathname))], prefix);
		for (const h of hrefs.sort()) if (!seen.has(h)) { seen.add(h); R.push([h.slice(1).replace(/\//g, '-'), h]); }
	}
	return R;
}
