// One session in a real browser against a real server: tabs, downloads, a password change,
// signing out, an update, and moving to a new address. Each test starts a
// `lodestar serve` of its own (E2E_FIXTURE_BIN), because they change the password and spend sign-ins.
import { spawn, type ChildProcess } from 'node:child_process';
import {
	closeSync,
	mkdtempSync,
	openSync,
	readFileSync,
	rmSync,
	statSync,
	writeFileSync
} from 'node:fs';
import { createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { expect as baseExpect, test as base, type Page } from '@playwright/test';

const BIN = process.env.E2E_FIXTURE_BIN;
const PASSWORD = 'correct horse battery';
const KEY = 'lodestar.page';
const expect = baseExpect.configure({ timeout: 15_000 });

const freePort = () =>
	new Promise<number>((resolve) => {
		const s = createServer().listen(0, '127.0.0.1', () => {
			const { port } = s.address() as AddressInfo;
			s.close(() => resolve(port));
		});
	});

interface Lodestar {
	url: string;
}

const test = base.extend<{ lodestar: Lodestar }>({
	// eslint-disable-next-line no-empty-pattern -- Playwright needs the pattern
	lodestar: async ({}, use) => {
		const dir = mkdtempSync(join(tmpdir(), 'lodestar-session-'));
		const port = await freePort();
		writeFileSync(
			join(dir, 'lodestar.toml'),
			`data_dir = '${dir}'\n[http]\nbind = "127.0.0.1:${port}"\n[dht]\nenabled = false\n[scrape]\nenabled = false\n`
		);
		const log = join(dir, 'console.log');
		const out = openSync(log, 'w');
		const child: ChildProcess = spawn(BIN!, ['--config', join(dir, 'lodestar.toml'), 'serve'], {
			env: {
				...process.env,
				PUID: '0',
				PGID: '0',
				LODESTAR_ALLOW_ROOT: '1'
			},
			stdio: ['ignore', out, out]
		});
		const url = `http://127.0.0.1:${port}`;
		try {
			const seen = () => readFileSync(log, 'utf8');
			await expect
				.poll(
					() =>
						fetch(`${url}/healthz`).then(
							(r) => r.ok,
							() => false
						),
					{ timeout: 60_000 }
				)
				.toBe(true);
			const token = /setup token\s+([0-9A-F]{4}(?:-[0-9A-F]{4}){3})/.exec(seen())?.[1];
			const notice = await (await fetch(`${url}/api/v1/legal/notice`)).json();
			const set = await fetch(`${url}/api/v1/setup`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({ token, password: PASSWORD, notice_version: notice.version })
			});
			expect(set.status, seen()).toBe(200);
			// Answered here, so a sign-in goes where it was going, not to "Do you use a VPN?".
			const { page_value } = (await set.json()) as { page_value: string };
			const answered = await fetch(`${url}/api/v1/crawler/start`, {
				method: 'POST',
				headers: {
					'Content-Type': 'application/json',
					Cookie: set.headers.get('set-cookie')!.split(';')[0]!,
					'X-Lodestar-Page': page_value
				},
				body: JSON.stringify({ vpn: false })
			});
			expect(answered.status).toBe(200);
			await use({ url });
		} finally {
			const gone = new Promise((r) => child.once('exit', r));
			if (child.exitCode === null && child.kill('SIGTERM')) await gone;
			closeSync(out);
			rmSync(dir, { recursive: true, force: true });
		}
	}
});

test.skip(!BIN, 'E2E_FIXTURE_BIN is not set');
test.use({ storageState: undefined });

const value = (page: Page) => page.evaluate((k) => localStorage.getItem(k), KEY);
const atSignIn = (page: Page) => expect(page).toHaveURL(/\/login/);
/** Fills the sign-in form the page is on, and waits to be let in. */
async function signIn(page: Page, password = PASSWORD) {
	await page.locator('input[type=password]').fill(password);
	await page.getByRole('button', { name: 'Sign in' }).click();
	await expect(page).not.toHaveURL(/\/login/);
}
async function open(page: Page, url: string) {
	await page.goto(url);
	await expect(page.getByRole('navigation').first()).toBeVisible();
	await expect(page).not.toHaveURL(/\/login/);
}

test('a page from before the update signs in once more', async ({ lodestar, page }) => {
	await page.goto(lodestar.url);
	await signIn(page);
	// What an older version left: its cookie, and no value.
	await page.evaluate((k) => localStorage.removeItem(k), KEY);
	let logins = 0;
	page.on('request', (r) => {
		if (r.url().endsWith('/api/v1/login')) logins++;
	});
	await page.goto(`${lodestar.url}/settings/logging`);
	await atSignIn(page);
	await signIn(page);
	await expect(page).toHaveURL(`${lodestar.url}/settings/logging`);
	await page.reload();
	await open(page, `${lodestar.url}/insights`);
	expect(logins).toBe(1);
});

test('a password change in another tab, and signing out', async ({ lodestar, context, page }) => {
	await page.goto(lodestar.url);
	await signIn(page);
	await open(page, `${lodestar.url}/insights`);
	const changer = await context.newPage();
	await open(changer, `${lodestar.url}/settings/security`);
	const before = await value(page);
	const fields = changer.locator('input[type=password]');
	await fields.nth(0).fill(PASSWORD);
	await fields.nth(1).fill('another long password');
	await fields.nth(2).fill('another long password');
	await changer.getByRole('button', { name: 'Change password' }).click();
	await expect.poll(() => value(changer)).not.toBe(before);
	// The first tab goes on without a sign-in, in place and after a reload.
	await page.getByRole('link', { name: 'Search' }).first().click();
	await expect(page).toHaveURL(/\/search/);
	await page.reload();
	await expect(page).toHaveURL(/\/search/);

	await context.newPage().then(async (status) => {
		await status.goto(`${lodestar.url}/status`);
		await status.locator('#logout').click();
		await expect(status.locator('#login')).toBeVisible();
	});
	expect((await value(page)) ?? '').toBe('');
	expect((await context.cookies()).filter((c) => c.name === 'lodestar_session')).toEqual([]);
	await page.goto(`${lodestar.url}/insights`);
	await atSignIn(page);
	await signIn(page, 'another long password');
	await expect(page).toHaveURL(/\/insights/);
});

test('each download works on a plain click', async ({ lodestar, page }) => {
	await page.goto(lodestar.url);
	await signIn(page);
	const save = async (path: string, link: string) => {
		await open(page, lodestar.url + path);
		const download = page.waitForEvent('download', { timeout: 15_000 });
		await page.locator(link).first().click();
		const file = await download;
		expect(file.url()).toContain('ticket=');
		expect(await file.failure()).toBeNull();
		return { size: statSync(await file.path()).size, url: file.url() };
	};
	expect((await save('/settings/logging', '[data-testid=log-download-all]')).size).toBeGreaterThan(
		0
	);
	const one = '[data-testid^="log-file-"] a[download]';
	expect((await save('/settings/logging', one)).size).toBeGreaterThan(0);
	// Nothing is stored here, so this file is empty; and Insights shows no CSV link, so its
	// address goes through the same ticket by hand.
	const { url } = await save('/settings/outputs', '[data-testid=outputs-bitmagnet-start]');
	const csv = await page.evaluate(async (key) => {
		const res = await fetch('/api/v1/download-ticket', {
			method: 'POST',
			headers: {
				'Content-Type': 'application/json',
				'X-Lodestar-Page': localStorage.getItem(key)!
			},
			body: JSON.stringify({ path: '/api/v1/insights/export.csv?panel=trend&range=30d' })
		});
		return (await fetch((await res.json()).url)).status;
	}, KEY);
	expect(csv).toBe(200);

	// A link that no longer works leads back.
	await page.goto(`${url}0`);
	await page.getByRole('link', { name: 'Go back to Lodestar' }).click();
	await expect(page).toHaveURL(`${lodestar.url}/settings/outputs`);
});

test('a new address: sign in there, then keep it', async ({ lodestar, page }) => {
	await page.goto(lodestar.url);
	await signIn(page);
	const port = await freePort();
	const call = (method: string, path: string, body?: unknown) =>
		page.evaluate(
			async ([method, path, body, key]) => {
				const res = await fetch(`/api/v1${path}`, {
					method: method as string,
					headers: {
						'Content-Type': 'application/json',
						'X-Lodestar-Page': localStorage.getItem(key as string)!
					},
					body: body === undefined ? undefined : JSON.stringify(body)
				});
				return { status: res.status, body: await res.json().catch(() => null) };
			},
			[method, path, body, KEY] as const
		);
	const { body: now } = await call('GET', '/settings/network');
	const saved = await call('PATCH', '/settings', {
		network: { if_revision: now.revision, http_bind: `127.0.0.1:${port}` }
	});
	expect(saved.status, JSON.stringify(saved.body)).toBe(200);
	const restarted = await call('POST', '/system/restart', {});
	expect(restarted.status, JSON.stringify(restarted.body)).toBeLessThan(300);

	const next = `http://127.0.0.1:${port}`;
	await expect
		.poll(
			() =>
				fetch(`${next}/healthz`).then(
					(r) => r.ok,
					() => false
				),
			{ timeout: 60_000 }
		)
		.toBe(true);
	await page.goto(next);
	await signIn(page);
	await page.getByRole('button', { name: /keep/i }).click();
	await expect(page.getByTestId('keep-countdown')).toHaveCount(0);
	await expect.poll(async () => (await call('GET', '/system')).body.address_change).toBeNull();
});
