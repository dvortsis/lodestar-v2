// Plan rows 11 (the server lost and back) and 17 (what follows a change): unsaved, saved with Undo, the
// restart notice, a key shown once. These save to the server, so run it on a fixture made for it.
// CELLS as everywhere, default 390 and 1366, light and dark.
import { launch, context, watch, settle, wake, probe, axe, save, shot, stream, emit, until, box, cells, only, PASSWORD } from './lib.mjs';

const text = (page, source) => until(page, (s) => new RegExp(s).test(document.body.innerText.replace(/[\u2019]/g, "'")), source, 20000);
let missed = 0;
async function take(page, log, id, reached) {
	await settle(page); // a dialog still fading in reads as low contrast
	const p = await probe(page);
	const a = await axe(page);
	await shot(page, id, false);
	save(id, { cell: id, reached, probe: p, axe: a, log: JSON.parse(JSON.stringify(log)) });
	if (!reached) missed++;
	console.log(reached ? 'ok ' : 'NOT REACHED', id, 'hOverflow', p.hOverflow, 'clipped', p.clippedCount, 'axe', a.map((v) => `${v.id}(${v.n})`).join(',') || '-');
}

const FLOWS = {
	/** One field changed, then saved, then taken back, so the server ends as it began. */
	async save(page, log, id) {
		await page.goto('/settings/crawler', { waitUntil: 'domcontentloaded' });
		await settle(page);
		await wake(page);
		await page.locator('[data-field="crawler.paused"]').getByRole('switch').click();
		await take(page, log, id('unsaved'), await text(page, '1 unsaved change'));
		await page.getByTestId('save-bar').getByRole('button', { name: /^Save/ }).click();
		await take(page, log, id('saved'), await text(page, 'Undo'));
		await page.getByRole('button', { name: 'Undo' }).first().click();
		await settle(page);
	},
	/** A setting that applies at the next start. */
	async restart(page, log, id) {
		await page.goto('/settings/storage', { waitUntil: 'domcontentloaded' });
		await settle(page);
		await wake(page);
		const field = page.locator('[data-field="storage.archive_raw"]').getByRole('switch');
		await field.click();
		await page.getByTestId('save-bar').getByRole('button', { name: /^Save/ }).click();
		await take(page, log, id('restart'), await text(page, '[Rr]estart'));
		await page.getByRole('button', { name: 'Undo' }).first().click().catch(() => {});
		await settle(page);
	},
	/** The key that is shown once. It is made up by the fixture server and works nowhere else. */
	async key(page, log, id) {
		await page.goto('/settings/outputs', { waitUntil: 'domcontentloaded' });
		await settle(page);
		await wake(page);
		await page.getByRole('textbox', { name: /^App/ }).fill(`review-${Date.now() % 100000}`);
		await page.getByRole('button', { name: 'Create key' }).click();
		const dialog = page.getByRole('dialog');
		await take(page, log, id('key-password'), await dialog.waitFor({ timeout: 15000 }).then(() => true, () => false));
		await dialog.getByLabel(/^Your password/).fill(PASSWORD);
		await dialog.getByRole('button', { name: 'Create key' }).click();
		await take(page, log, id('key-shown'), await until(page, () => [...document.querySelectorAll('input, code, [role=dialog]')].some((e) => /lsk_\w{12}/.test(e.value ?? e.textContent))));
	},
	/** The server goes away and comes back. */
	async lost(page, log, id) {
		await page.goto('/insights', { waitUntil: 'domcontentloaded' });
		await settle(page);
		await wake(page);
		await emit(page, 'crawler', { at: Math.floor(Date.now() / 1000), dht_nodes: 480, fetch_active: 6, fetch_pending: 40, fetched: 120, harvested: 300, paused: false, searchable: 1234567, stored: 90, torrents: 1240000 });
		const down = (route) => route.abort('connectionrefused');
		await page.route('**/api/**', down);
		await page.evaluate(() => window.__drStream.lose());
		await take(page, log, id('lost'), await text(page, "reach Lodestar|Reconnecting|Connection lost"));
		await page.unroute('**/api/**', down);
		await page.evaluate(() => window.__drStream.back());
		await take(page, log, id('back'), await until(page, () => !/reach Lodestar|Reconnecting|Connection lost/.test(document.body.innerText.replace(/[\u2019]/g, "'")), undefined, 40000));
	}
};

const pick = process.env.FLOW ? new RegExp(process.env.FLOW) : only;
const browser = await launch();
for (const cell of cells('390:light,390:dark,1366:light,1366:dark'))
	for (const [name, flow] of Object.entries(FLOWS)) {
		if (!pick.test(name)) continue;
		const ctx = await context(browser, { ...box(cell.width), mode: cell.mode });
		if (name === 'lost') await stream(ctx);
		const page = await ctx.newPage();
		try {
			await flow(page, watch(page), (step) => `flow-${step}@${cell.tag}`);
		} catch (e) {
			missed++;
			await shot(page, `flow-FAILED-${name}@${cell.tag}`, false);
			console.log('FAILED', name, cell.tag, String(e).slice(0, 300));
		}
		await ctx.close();
	}
await browser.close();
if (missed) process.exitCode = 1;
