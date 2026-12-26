// Settings → About: the stale-tab check, the version and diagnostics text, the links and the
// missing-API slots.
import { render, screen, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { m } from '$lib/paraglide/messages.js';
import { applyLocale } from '$lib/i18n/locale.svelte';
import AboutScreen from './AboutScreen.svelte';
import { info } from './testing/system';
import {
	diagnosticsText,
	isStale,
	links,
	ownBuild,
	problemUrl,
	repoBase,
	showUiBuild,
	URL_LIMIT,
	versionText,
	type System
} from './logic';

describe('stale-tab check', () => {
	it('is stale only when both builds are known and differ', () => {
		expect(isStale('a', 'b')).toBe(true);
		expect(isStale('a', 'a')).toBe(false);
		expect(isStale('a', null)).toBe(false);
		expect(isStale('', 'b')).toBe(false);
		expect(isStale('a', undefined)).toBe(false);
	});
});

describe('the Interface build row', () => {
	it('is hidden for the 0.0.0 placeholder, an empty id and an id that repeats the version or commit', () => {
		const i = info();
		expect(showUiBuild('0.0.0', i)).toBeNull();
		expect(showUiBuild(null, i)).toBeNull();
		expect(showUiBuild(i.version, i)).toBeNull();
		expect(showUiBuild(i.build.commit!.slice(0, 7), i)).toBeNull();
		expect(showUiBuild('ui-1', i)).toBe('ui-1');
	});
});

describe('text and links', () => {
	it('puts the build details in the version text', () => {
		const t = versionText(info(), 'ui-1');
		expect(t).toContain('Lodestar 0.5.2');
		expect(t).toContain('Target: x86_64-unknown-linux-musl');
		expect(t).toContain('UI build: ui-1');
	});
	it('leaves unknown build values out instead of printing null', () => {
		const t = versionText(info({ build: { ...info().build, commit: null, rustc: null } }), 'x');
		expect(t).not.toMatch(/null|Commit|Rust:/);
	});
	it('keeps the data directory, the time zone and setting values out of the diagnostics', () => {
		const t = diagnosticsText(info(), 'ui-1');
		expect(t).toContain('network.proxy_url (env)');
		expect(t).not.toContain('/home/someone');
		expect(t).not.toContain('Berlin');
	});
	it('only links to an https repository, and points a release at its tag', () => {
		expect(repoBase('http://example.com/x')).toBeNull();
		expect(repoBase('javascript:alert(1)')).toBeNull();
		expect(repoBase('https://github.com/a/b.git/')).toBe('https://github.com/a/b');
		expect(links(info())?.source).toBe('https://github.com/example/lodestar/tree/v0.5.2');
		expect(links(info({ channel: 'nightly' }))?.source).toContain('/tree/0123456789abcdef');
		expect(links(info({ repository: '' }))).toBeNull();
	});
	it('thanks for support without promising anything for it', () => {
		// The approved words. Support is voluntary: no features, downloads or priority in return.
		expect(m.settings_about_support({}, { locale: 'en' })).toBe(
			"Lodestar is free. If it's useful to you, you can buy its maker a coffee."
		);
		expect(m.settings_about_support({}, { locale: 'zh' })).toBe(
			'Lodestar 是免费的。如果它对你有用，可以请作者喝杯咖啡。'
		);
	});
	it("asks for support only in the project's own build", () => {
		const own = 'https://github.com/dvortsis/lodestar-v2';
		for (const url of [own, `${own}.git`, `${own}/`, own.replace('dvortsis', 'Dvortsis')])
			expect(ownBuild(url), url).toBe(true);
		for (const url of [
			'https://github.com/example/lodestar-v2',
			`${own}-fork`,
			`${own}/tree/main`,
			own.replace('https', 'http'),
			'',
			null,
			undefined
		])
			expect(ownBuild(url), String(url)).toBe(false);
	});
	it('prefills the issue only while the URL is short enough', () => {
		const base = 'https://github.com/a/b';
		expect(problemUrl(base, 'short')).toBe(`${base}/issues/new?body=short`);
		expect(problemUrl(base, 'x'.repeat(URL_LIMIT))).toBeNull();
		expect(problemUrl(null, 'x')).toBeNull();
	});
});

describe('the screen', () => {
	const json = (body: unknown, status = 200) =>
		new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });
	beforeEach(() => vi.stubGlobal('fetch', vi.fn()));
	afterEach(() => {
		vi.unstubAllGlobals();
		applyLocale('en');
	});

	it('offers a reload when the server runs another UI build', async () => {
		vi.mocked(fetch).mockImplementation(async (input) =>
			String(input).includes('/system') ? json(info()) : json({}, 500)
		);
		render(AboutScreen);
		expect(await screen.findByText(/older version of Lodestar/)).toBeTruthy();
		expect(screen.getByRole('button', { name: 'Reload' })).toBeTruthy();
	});
	it('shows a retry and keeps the page when the server is unreachable', async () => {
		vi.mocked(fetch).mockResolvedValue(json({ error: { code: 'x', message: 'down' } }, 500));
		render(AboutScreen);
		await waitFor(() => expect(screen.getByRole('alert')).toBeTruthy());
		expect(screen.getByRole('button', { name: 'Try again' })).toBeTruthy();
	});
	it('keeps the version block when only the update state fails', async () => {
		vi.mocked(fetch).mockImplementation(async (input) =>
			String(input).includes('/system')
				? json(info({ build: { ...info().build, ui_build_id: null } }))
				: json({ error: { code: 'x', message: 'down' } }, 500)
		);
		render(AboutScreen);
		expect(await screen.findByRole('heading', { name: 'Lodestar 0.5.2' })).toBeTruthy();
		expect(await screen.findByText("Couldn't read the update state.")).toBeTruthy();
	});
	it.each([
		['en', 'Workers', /^Workers: On · 2 joined · last contact 1 hour ago · \S.*\d/],
		['zh', '工作节点', /^工作节点: 开 · 已加入 2 个 · 上次连接 1小时前 · \S.*\d/]
	] as const)(
		'reads each connection as one line, with its spaces (%s)',
		async (lang, name, line) => {
			applyLocale(lang);
			const connections = [
				{
					added: null,
					kind: 'workers',
					state: 'on',
					count: 2,
					last_checked_at: Date.now() / 1000 - 3600,
					settings: 'workers'
				}
			] as System['connections'];
			vi.mocked(fetch).mockImplementation(async (input) =>
				String(input).includes('/system') ? json(info({ connections })) : json({}, 500)
			);
			render(AboutScreen);
			const link = await screen.findByRole('link', { name });
			const item = link.closest('li')!.cloneNode(true) as HTMLElement;
			for (const el of item.querySelectorAll('.sr-only')) el.remove();
			expect(item.textContent!.trim().replace(/\s+/g, ' ')).toMatch(line);
		}
	);
	it('says what each connection really does', async () => {
		const row = (
			kind: string,
			state: string | null,
			count: number | null,
			added = null as number | null
		) => ({
			added,
			kind,
			state,
			count,
			last_checked_at: null,
			settings: 'none'
		});
		for (const [connection, text] of [
			[row('dht', 'paused', null), 'DHT and peers: Paused · still answers other nodes'],
			[row('trackers', 'waiting', 10), 'Trackers: Waiting for the VPN · 10 enabled'],
			[row('sources', null, null), 'Sources and plugins: Unknown'],
			[row('integrations', 'off', 0), 'Integrations and notifications: Off'],
			[row('integrations', 'on', 2), 'Integrations and notifications: On · 2 set up'],
			[row('updates', null, null), 'Updates: Not available here'],
			[
				row('companions', 'on', 1, 1),
				'Companions: On · 1 installed · 1 added · these programs make connections of their own'
			],
			[row('companions', 'off', 0, 0), 'Companions: Off'],
			[row('workers', 'on', 0), 'Workers: On · none joined'],
			[row('workers', 'on', 1), 'Workers: On · 1 joined']
		] as const) {
			const connections = [connection] as unknown as System['connections'];
			vi.mocked(fetch).mockImplementation(async (input) =>
				String(input).includes('/system') ? json(info({ connections })) : json({}, 500)
			);
			const { unmount } = render(AboutScreen);
			const name = text.split(':')[0]!;
			const item = await screen.findByText(
				(_, el) => el?.tagName === 'LI' && el.textContent!.trim().startsWith(`${name}:`)
			);
			expect(item.textContent!.trim().replace(/\s+/g, ' ')).toBe(text);
			unmount();
		}
	});
	it('prints the tagline once (the lockup), marks external links with an icon and shows dates as text', async () => {
		vi.mocked(fetch).mockImplementation(async (input) =>
			String(input).includes('/system')
				? json(info({ build: { ...info().build, ui_build_id: '0.0.0' } }))
				: json({}, 500)
		);
		const { container } = render(AboutScreen);
		await screen.findByRole('heading', { name: 'Lodestar 0.5.2' });
		const tagline = screen.getAllByText('Every node is a new discovery');
		expect(tagline).toHaveLength(1);
		expect(tagline[0]!.classList.contains('sr-only')).toBe(true);
		expect(screen.queryByText('Interface build')).toBeNull();
		const external = container.querySelectorAll('a[target="_blank"]');
		expect(external.length).toBeGreaterThan(0);
		for (const a of external) expect(a.querySelector('svg')).toBeTruthy();
		// Started (and the update and connection checks) show the date as text, not only in a tooltip.
		const started = screen.getByText('Started').nextElementSibling!;
		expect(started.querySelector('span[aria-hidden="true"]')?.textContent).toMatch(/^ · .*\d/);
		// The build date is visible text in the row, not only a tooltip.
		expect(screen.getByText('Build date').nextElementSibling?.textContent).toMatch(/\d/);
	});
});
