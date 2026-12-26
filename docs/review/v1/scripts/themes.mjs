// Chosen screens in every theme but Riverstone, viewport only and without axe (the nightly all-themes
// job runs axe on every route). `WIDTH=390` for phones, `KEY=insights,insights-fetch` for the screens.
// From the audit's vthemes.mjs; the theme is applied as in lib.mjs `context()`.
import { launch, context, settle, wake, shot, box, FAMILIES } from './lib.mjs';
import { routes } from './routes.mjs';

const WIDTH = +(process.env.WIDTH ?? 1366);
const KEY = (process.env.KEY ?? 'search-q,detail,insights,settings-appearance').split(',');
const browser = await launch();
const R = (await routes(browser)).filter(([name]) => KEY.includes(name));
if (R.length !== KEY.length) throw new Error('unknown route in KEY');
let wrong = 0;
for (const id of FAMILIES.flatMap((f) => [`${f}-light`, `${f}-dark`])) {
	const ctx = await context(browser, { ...box(WIDTH), theme: id });
	const page = await ctx.newPage();
	for (const [name, path] of R) {
		await page.goto(path, { waitUntil: 'domcontentloaded' });
		await settle(page);
		await wake(page);
		const applied = await page.evaluate(() => document.documentElement.getAttribute('data-theme'));
		if (applied !== id) wrong++;
		await shot(page, `theme-${name}@${WIDTH}--${id}`, false);
		console.log(name, id, applied === id ? 'ok' : `APPLIED=${applied}`);
	}
	await ctx.close();
}
await browser.close();
if (wrong) {
	console.log(`${wrong} captures show another theme`);
	process.exitCode = 1;
}
