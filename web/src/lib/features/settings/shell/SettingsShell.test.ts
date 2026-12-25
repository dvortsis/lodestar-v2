import { afterEach, beforeAll, beforeEach, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { createRawSnippet } from 'svelte';
import { setLocale } from '$lib/paraglide/runtime.js';
import { stubLayout } from '$lib/ui/lists/testing/layout';
import SettingsShell from './SettingsShell.svelte';

const page = vi.hoisted(() => ({ url: new URL('http://x/settings'), params: {} }));
vi.mock('$app/state', () => ({ page }));
const nav = vi.hoisted(() => ({ after: [] as ((n: { type: string }) => void)[] }));
vi.mock('$app/navigation', () => ({
	goto: vi.fn(() => Promise.resolve()),
	afterNavigate: (run: (n: { type: string }) => void) => nav.after.push(run)
}));
const shown = vi.hoisted(() => vi.fn());
vi.mock('./find', () => {
	const entry = (label: string, key: string) => ({
		screen: 'crawler',
		screenTitle: 'Crawler',
		label,
		trail: 'Crawling › Crawler',
		href: `/settings/crawler#${key}`,
		hay: label.toLowerCase(),
		head: label.toLowerCase()
	});
	const entries = [entry('Crawl intensity', 'crawler.intensity')];
	return {
		loadFindIndex: () => Promise.resolve(entries),
		search: (all: typeof entries, q: string) => all.filter((e) => e.hay.includes(q.trim())),
		describe: () => Promise.resolve(undefined),
		forgetValues: () => {},
		show: shown
	};
});
vi.mock('$app/paths', () => ({ resolve: (path: string) => path }));

const children = createRawSnippet(() => ({ render: () => '<p>Body</p>' }));
const until = (check: () => void) => waitFor(check, { timeout: 10_000 });
const links = () =>
	screen
		.getAllByRole('link')
		.slice(2) // the "Settings" title, then the Help link (X-help)
		.map((link) => link.textContent?.trim());

beforeAll(() => stubLayout());
beforeEach(() => {
	nav.after.length = 0;
	shown.mockClear();
});
afterEach(() => {
	history.replaceState(null, '', '/');
	setLocale('en', { reload: false });
	vi.restoreAllMocks();
});

// The registry's real screens: the titles render on first paint, in §10.10.2 order, with no
// purpose line or icon module needed.
const EN = [
	'Appearance',
	'Keyboard',
	'Language & region',
	'Crawler',
	'Network & VPN',
	'Sources',
	'Workers',
	'Jobs',
	'Companions',
	'Add torrent files',
	'Storage & retention',
	'Search & ranking',
	'Trackers',
	'Filters & Safety',
	'Blocklist subscriptions',
	'Integrations',
	'Outputs',
	'Notifications',
	'Insights & digest',
	'General',
	'Updates',
	'Logging',
	'Security',
	'About'
];

it('renders every title at once, in navigation order', () => {
	render(SettingsShell, { children });
	expect(links()).toEqual(EN);
	// X-help: one Help link beside the title, to the Settings topic.
	expect(screen.getByRole('link', { name: 'Help' }).getAttribute('href')).toBe('/help/settings');
});

it('renders the titles in Chinese, in the same order', () => {
	setLocale('zh', { reload: false });
	render(SettingsShell, { children });
	const zh = links();
	expect(zh).toHaveLength(EN.length);
	expect(zh.slice(3, 10)).toEqual([
		'爬虫',
		'网络与 VPN',
		'来源',
		'工作节点',
		'任务',
		'配套组件',
		'添加种子文件'
	]);
	expect(zh).toContain('语言和地区');
});

it('loads the search only when the box is focused, then shows matching settings in place of the list', async () => {
	render(SettingsShell, { children });
	const box = screen.getByRole('searchbox');
	// Until it is focused the box is a plain input.
	expect(box.getAttribute('role')).toBeNull();
	await fireEvent.focus(box);
	await until(() => expect(screen.getByRole('combobox')).toBeTruthy());
	await fireEvent.input(box, { target: { value: 'intensity' } });
	await until(() => expect(screen.getAllByRole('option').length).toBeGreaterThan(0));
	expect(screen.queryByRole('navigation')).toBeNull();
	await fireEvent.input(box, { target: { value: '' } });
	await until(() => expect(screen.getByRole('navigation')).toBeTruthy());
	expect(links()).toEqual(EN);
});

it('says so when no setting matches', async () => {
	render(SettingsShell, { children });
	const box = screen.getByRole('searchbox');
	await fireEvent.focus(box);
	await until(() => expect(screen.getByRole('combobox')).toBeTruthy());
	await fireEvent.input(box, { target: { value: 'nothing like this' } });
	await until(() => expect(screen.getByRole('status').textContent).toContain('nothing like this'));
});

it('goes to the part its address names each time a Settings page has opened, until the person acts', async () => {
	render(SettingsShell, { children });
	const opened = (type = 'goto') => nav.after.forEach((run) => run({ type }));
	const settled = () => new Promise((r) => setTimeout(r));
	opened();
	await settled();
	expect(shown).not.toHaveBeenCalled();
	history.replaceState(null, '', '#security-password');
	opened('popstate');
	await until(() => expect(shown).toHaveBeenCalledTimes(1));
	const [id, signal] = shown.mock.lastCall as [string, AbortSignal];
	expect(id).toBe('security-password');
	expect(signal.aborted).toBe(false);
	await fireEvent.keyDown(document.body, { key: 'a' });
	expect(signal.aborted).toBe(true);
	// Another page opens: the first is over.
	opened();
	await until(() => expect(shown).toHaveBeenCalledTimes(2));
	opened('enter');
	await until(() => expect(shown).toHaveBeenCalledTimes(3));
	expect((shown.mock.calls[1] as [string, AbortSignal])[1].aborted).toBe(true);
	// The app opened here and is in use already.
	screen.getByRole('searchbox').focus();
	opened('enter');
	await settled();
	expect(shown).toHaveBeenCalledTimes(3);
	// Scrolled before the module that goes there was in.
	(document.activeElement as HTMLElement).blur();
	opened();
	vi.stubGlobal('scrollY', 500);
	await settled();
	vi.unstubAllGlobals();
	expect(shown).toHaveBeenCalledTimes(3);
});
