// Run by workers.sh: claims the server, joins two real workers and captures the Workers screen and the
// status pill with none, one online, one offline, and after that one is revoked, at every width.
import { spawn } from 'node:child_process';
import { readFileSync, openSync } from 'node:fs';
import { setTimeout as pause } from 'node:timers/promises';
import { launch, context, watch, settle, wake, probe, axe, save, shot, signIn, box, cells, BASE, PASSWORD, WIDTHS } from './lib.mjs';

const { DATA, LODESTAR } = process.env;
/** Polls until `fn` gives something, for at most a minute. */
async function poll(what, fn) {
	for (const end = Date.now() + 60_000; Date.now() < end; await pause(250)) {
		const got = await fn().catch(() => undefined);
		if (got) return got;
	}
	throw new Error(`waited a minute for ${what}`);
}
await poll('the server', async () => (await fetch(`${BASE}/healthz`)).ok);
const token = await poll('the setup token', async () => /\b[A-Z0-9]{4}(?:-[A-Z0-9]{4}){3}\b/.exec(readFileSync(`${DATA}/main.log`, 'utf8'))?.[0]);
const notice = await (await fetch(`${BASE}/api/v1/legal/notice`)).json();
const setup = await fetch(`${BASE}/api/v1/setup`, { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ token, password: PASSWORD, notice_version: notice.version }) });
if (!setup.ok) throw new Error(`setup: ${setup.status} ${await setup.text()}`);

const browser = await launch();
// The API calls go through a signed-in page, as the app's own do.
const { cookies, origins } = await signIn(browser);
const headers = { cookie: cookies.map((c) => `${c.name}=${c.value}`).join('; '), 'content-type': 'application/json', origin: BASE };
const value = origins[0]?.localStorage[0]?.value;
if (value) headers['X-Lodestar-Page'] = value;
async function api(method, path, body) {
	const res = await fetch(`${BASE}/api/v1${path}`, { method, headers, body: body && JSON.stringify(body) });
	const text = await res.text();
	if (!res.ok) throw new Error(`${method} ${path}: ${res.status} ${text}`);
	return text ? JSON.parse(text) : null;
}
const workers = async () => (await api('GET', '/workers')).workers;

/** Starts a real worker process that joins with a one-time token. */
async function join(name, folder) {
	const made = await api('POST', '/workers/tokens', { name, password: PASSWORD });
	const log = openSync(`${DATA}/${folder}.log`, 'w');
	const child = spawn(LODESTAR, ['worker', '--join', 'https://127.0.0.1:8091', '--token-file', '-', '--data', `${DATA}/${folder}`], { stdio: ['pipe', log, log] });
	child.stdin.end(made.token);
	await poll(`${name} to be online`, async () => (await workers()).find((w) => w.status === 'online' && w.name === name));
	return child;
}

const CELLS = cells(WIDTHS.flatMap((w) => [`${w}:light`, `${w}:dark`]).join(','));
async function capture(state, says) {
	for (const cell of CELLS) {
		const ctx = await context(browser, { ...box(cell.width), mode: cell.mode });
		const page = await ctx.newPage();
		const log = watch(page);
		await page.goto('/settings/workers', { waitUntil: 'domcontentloaded' });
		await settle(page);
		await wake(page);
		await page.waitForSelector('[data-testid="status-pill"]', { timeout: 15000 });
		const reached = !says || (await page.locator('main').innerText()).includes(says);
		const id = `workers-${state}@${cell.tag}`;
		const p = await probe(page);
		const a = await axe(page);
		await shot(page, id);
		save(id, { cell: id, reached, probe: p, axe: a, log: JSON.parse(JSON.stringify(log)) });
		console.log(reached ? 'ok ' : 'NOT REACHED', id, 'hOverflow', p.hOverflow, 'clipped', p.clippedCount, 'axe', a.map((v) => `${v.id}(${v.n})`).join(',') || '-');
		if (!reached) process.exitCode = 1;
		await ctx.close();
	}
}

const running = [];
try {
	await capture('none');
	running.push(await join('attic', 'w1'));
	await capture('online', 'attic');
	running.push(await join('cellar', 'w2'));
	running[1].kill('SIGTERM');
	await poll('cellar to be offline', async () => (await workers()).find((w) => w.name === 'cellar' && w.status === 'offline'));
	await capture('offline', 'cellar');
	const cellar = (await workers()).find((w) => w.name === 'cellar');
	await api('POST', `/workers/${cellar.id}/revoke`);
	// A revoked worker leaves the list.
	await poll('cellar to be gone', async () => !(await workers()).some((w) => w.name === 'cellar'));
	await capture('revoked', 'attic');
} finally {
	for (const child of running) child.kill('SIGTERM');
	await browser.close();
}
