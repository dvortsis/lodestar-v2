// New for M8-DR-a (docs/review/v1/early): every Setup and Welcome step at the eight M8-DR widths.
// Needs an unclaimed fixture server (started without LODESTAR_FIXTURE_PASSWORD) at BASE (required)
// and its setup token in TOKEN. Phase A shows Legal Notice, Setup token and
// Admin password at each width; only the last page submits the password, claiming the server with
// PASSWORD. Phase B walks /welcome at each width with "Skip this step" and "Continue",
// so no setting is saved. Every wait is a condition with a 10 s deadline.
if (!process.env.BASE) throw new Error('set BASE to the unclaimed server');
const { launch, context, settle, probe, axe, save, shot, until, PASSWORD } = await import('./lib.mjs');

const TOKEN = process.env.TOKEN;
if (!TOKEN) throw new Error('set TOKEN to the setup token from the server log');
const WIDTHS = (process.env.WIDTHS ?? '320,390,768,1024,1366,1440,1920,2560').split(',').map(Number);
const MODE = process.env.MODE ?? 'light';
const browser = await launch();
const rows = [];

const h2 = (page) => page.evaluate(() => [...document.querySelectorAll('main h2')].find((h) => h.getBoundingClientRect().width > 0)?.textContent?.trim() ?? '');
async function snap(page, w, label) {
	await settle(page);
	const cell = `wiz-${label}@${w}-${MODE}`;
	const p = await probe(page);
	const a = await axe(page).catch((e) => [{ id: 'axe-failed', help: String(e).slice(0, 200), n: 0, targets: [] }]);
	await shot(page, cell);
	save(cell, { cell, url: page.url(), probe: p, axe: a });
	rows.push({ cell, hOverflow: p.hOverflow, poke: p.poke.length, small: p.smallCount, clipped: p.clippedCount, axe: a.map((v) => `${v.id}:${v.impact}(${v.n})`).join(',') });
	console.log(JSON.stringify(rows.at(-1)));
}
async function nextStep(page, before) {
	return until(page, (b) => {
		const h = [...document.querySelectorAll('main h2')].find((x) => x.getBoundingClientRect().width > 0);
		return h && h.textContent.trim() !== b;
	}, before);
}

// Phase A: unclaimed. The token check is rate-limited, so one page per pointer type (touch below
// 700 px, mouse above) is resized through its widths, and each step is checked once per page.
const groups = [WIDTHS.filter((w) => w < 700), WIDTHS.filter((w) => w >= 700)].filter((g) => g.length);
for (const [gi, ws] of groups.entries()) {
	const coarse = ws[0] < 700;
	const ctx = await context(browser, { width: ws[0], height: coarse ? 800 : 900, mode: MODE, coarse, signedIn: false });
	const page = await ctx.newPage();
	const each = async (label) => {
		for (const w of ws) {
			await page.setViewportSize({ width: w, height: coarse ? 800 : 900 });
			await snap(page, w, label);
		}
	};
	await page.goto('/setup');
	await each('1-legal');
	await page.locator('main input[type=checkbox]').first().check();
	let before = await h2(page);
	await page.getByRole('button', { name: 'Continue' }).click();
	if (!(await nextStep(page, before))) {
		console.log('  token step did not appear', ws);
		await ctx.close();
		continue;
	}
	await each('2-token');
	await page.getByLabel(/Setup token/).fill(TOKEN);
	before = await h2(page);
	await page.getByRole('button', { name: 'Continue' }).click();
	if (!(await nextStep(page, before))) {
		console.log('  password step did not appear', ws);
		await ctx.close();
		continue;
	}
	await each('3-password');
	if (gi === groups.length - 1) {
		const pw = page.locator('main input[type=password]');
		for (let j = 0; j < (await pw.count()); j++) await pw.nth(j).fill(PASSWORD);
		await page.keyboard.press('Enter');
		await page.waitForURL(/\/welcome/, { timeout: 10000 });
	}
	await ctx.close();
}

// Phase B: the wizard, signed in, nothing saved.
for (const w of WIDTHS) {
	const ctx = await context(browser, { width: w, height: w < 700 ? 800 : 900, mode: MODE, coarse: w < 700 });
	const page = await ctx.newPage();
	await page.goto('/welcome');
	const hasTitle = () => until(page, () => !![...document.querySelectorAll('main h2')].find((h) => h.getBoundingClientRect().width > 0 && h.textContent.trim()));
	if (!(await hasTitle())) {
		console.log('  no wizard step heading at', w);
		await ctx.close();
		continue;
	}
	for (let k = 0; k < 14; k++) {
		await settle(page);
		const title = await h2(page);
		await snap(page, w, `4-${String(k).padStart(2, '0')}-${title.replace(/\W+/g, '_').slice(0, 24)}`);
		const skip = page.getByRole('button', { name: 'Skip this step' });
		const cont = page.getByRole('button', { name: 'Continue', exact: true });
		const btn = (await skip.count()) ? skip : (await cont.count()) ? cont : null;
		if (!btn) break;
		await btn.first().click();
		if (!(await nextStep(page, title))) {
			console.log('  no next step after', title, 'at', w);
			break;
		}
	}
	await ctx.close();
}
save(`_wizard-${MODE}`, rows);
await browser.close();
