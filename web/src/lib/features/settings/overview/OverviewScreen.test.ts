// The Overview's order (X-overview-order-narrow, §10.10.2): the shell hands it the list of screens,
// and it renders that list after Needs attention and Start here, before Changed from default, so
// below 1024 px the page reads in that order in the DOM itself. Which copy shows at which width is
// CSS (jsdom applies no media queries); the e2e spec `settings-overview-narrow.keyboard.test.ts`
// checks that, with the Tab order, in a browser.
import { beforeAll, expect, it, vi } from 'vitest';
import { render, waitFor } from '@testing-library/svelte';
import { stubLayout } from '$lib/ui/lists/testing/layout';
import IconGear from '~icons/ph/gear-bold';
import { screens } from '../shell/screens';
import OverviewScreen from './OverviewScreen.svelte';
import ShellWithOverview from './testing/ShellWithOverview.svelte';

const page = vi.hoisted(() => ({ url: new URL('http://x/settings'), params: {} }));
vi.mock('$app/state', () => ({ page }));
beforeAll(() => stubLayout());
vi.mock('$app/navigation', () => ({
	goto: vi.fn(() => Promise.resolve()),
	afterNavigate: vi.fn()
}));
vi.mock('$app/paths', () => ({ resolve: (path: string) => path }));
// The reads never answer: the sections render their headings and loading lines, which is all the
// order needs.
vi.mock('$lib/api/client', () => ({
	api: { get: () => new Promise(() => {}) },
	isAbort: () => true
}));
vi.mock('../form/schema', () => ({
	loadSettingsIndex: () => new Promise(() => {}),
	fieldAnchor: (key: string) => key
}));

const before = (a: Element, b: Element) =>
	(a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0;
const titles = (nav: Element) => [...nav.querySelectorAll('a')].map((a) => a.textContent?.trim());
const until = (check: () => void) => waitFor(check, { timeout: 10_000 });

// Once mounted, the shell imports find-keys.ts (the `/` key, through the keys registry, and the
// icons in nav-icons.ts), and each screen's NavIcon imports its `iconLoad`. A test that ends with
// one of those imports still loading leaves it to resolve after the file's environment is torn
// down, which vitest reports as an EnvironmentTeardownError. The icons show when both are in:
// every screen with no icon of its own has swapped the gear for its own icon, in each list.
async function iconsLoaded(container: Element) {
	const gear = render(IconGear).container.querySelector('svg')!.innerHTML;
	const lists = [...container.querySelectorAll('nav')];
	expect(lists).toHaveLength(2);
	// One screen of each kind, or the wait below skips that import and the teardown flake (#1431)
	// returns unnoticed: one whose icon comes from find-keys, and one with its own `iconLoad`.
	const kinds = screens.filter((s) => !s.icon).map((s) => (s.iconLoad ? 'iconLoad' : 'find-keys'));
	expect(new Set(kinds)).toEqual(new Set(['find-keys', 'iconLoad']));
	await until(() => {
		const gears = lists.flatMap((nav) => {
			const links = [...nav.querySelectorAll('a')];
			expect(links).toHaveLength(screens.length);
			// Each screen by its own link; a missing link or icon counts as one still loading.
			const shown = (id: string) =>
				links.find((a) => a.getAttribute('href') === `/settings/${id}`)?.querySelector('svg')
					?.innerHTML ?? gear;
			return screens.filter((s) => !s.icon && shown(s.id) === gear).map((s) => s.id);
		});
		expect(gears).toEqual([]);
	});
}

it('renders the shell list of screens between Start here and Changed from default', async () => {
	const { container } = render(ShellWithOverview);
	const search = container.querySelector('input[type="search"]')!;
	const attention = container.querySelector('#overview-attention')!;
	const start = container.querySelector('#overview-start')!;
	const changed = container.querySelector('#overview-changed')!;
	const aside = container.querySelector('aside nav')!;
	const here = container.querySelector('.overview-nav nav')!;
	expect(here.getAttribute('aria-label')).toBe('Settings sections');
	// Search, Needs attention, Start here, the list, Changed from default.
	expect(before(search, attention)).toBe(true);
	expect(before(attention, start)).toBe(true);
	expect(before(start, here)).toBe(true);
	expect(before(here, changed)).toBe(true);
	// The same list as the two-pane one, every screen in navigation order.
	expect(titles(here)).toEqual(titles(aside));
	expect(titles(here).length).toBeGreaterThanOrEqual(10);
	await iconsLoaded(container);
});

it('renders no list of its own outside the shell', () => {
	const { container } = render(OverviewScreen);
	expect(container.querySelector('#overview-start')).not.toBeNull();
	expect(container.querySelector('nav')).toBeNull();
});
