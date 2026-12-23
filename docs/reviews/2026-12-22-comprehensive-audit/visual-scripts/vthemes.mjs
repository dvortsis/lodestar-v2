// Key screens in every non-Riverstone theme at 1366 (viewport shots, no axe: the nightly all-themes job runs axe).
import { readFileSync } from 'node:fs';
import { launch, context, settle, wake, OUT } from '../../../review/2026-11-13-ui-ux/scripts/lib.mjs';
import { routes } from './vroutes.mjs';
const file = JSON.parse(readFileSync(new URL('../../../../web/build/themes.json', import.meta.url), 'utf8'));
const KEY = (process.env.KEY ?? 'search-q,detail,insights,settings-appearance').split(',');
const browser = await launch();
let R;
for (const t of file.themes) {
	const vars = Object.fromEntries(file.keys.map((k, i) => [k, t.values[i]]));
	const ctx = await context(browser, { width: 1366, height: 900, mode: t.mode, theme: { mode: t.mode, [t.mode]: { id: t.id, vars } } });
	const family = t.id.replace(/-(light|dark)$/, '');
	// The signed-in app syncs appearance from the server's preferences; answer that read with this theme.
	await ctx.route('**/api/v1/settings/preferences', async (route) => {
		if (route.request().method() !== 'GET') return route.continue();
		const res = await route.fetch(); const body = await res.json();
		body.fields.theme.value = family; body.fields.theme_dark.value = ''; body.fields.mode.value = t.mode;
		await route.fulfill({ response: res, json: body });
	});
	const page = await ctx.newPage();
	R ??= await routes(page);
	for (const [name, path] of R.filter((r) => KEY.includes(r[0]))) {
		try {
			await page.goto(path, { waitUntil: 'domcontentloaded' }); await settle(page); await wake(page); await settle(page, 300);
			const applied = await page.evaluate(() => document.documentElement.getAttribute('data-theme'));
			await page.screenshot({ path: `${OUT}/theme-${name}--${t.id}.png`, fullPage: false, animations: 'disabled' });
			console.log(name, t.id, applied === t.id ? 'ok' : `APPLIED=${applied}`);
		} catch (e) { console.log('FAIL', name, t.id, String(e).slice(0, 120)); }
	}
	await ctx.close();
}
await browser.close();
