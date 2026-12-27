// The rail's sections (docs/plan/2026-12-27-v1.1-new-design.md §2), the menu's items and the
// active-state rule. Labels are message calls so a language change re-renders them. Activity, Sources
// and Filters open today's Settings screens until their own pages are built.
import { m } from '$lib/paraglide/messages.js';
import type { IconName } from '$lib/kit/icons.gen';

// `resolve()` is typed by route id; our links are dynamic strings (query, density), so they are
// cast to one id. There is no base path, so it returns the path unchanged.
export type Route = '/search';

export interface Destination {
	id: string;
	href: string;
	label: () => string;
	icon: IconName;
	/** A line stands between the groups. */
	group: 1 | 2 | 3;
	/** Other paths that belong to the section. */
	also?: readonly string[];
}

export const DESTINATIONS: readonly Destination[] = [
	{ id: 'home', href: '/home', label: () => m.look_nav_home(), icon: 'home', group: 1 },
	{
		id: 'search',
		href: '/search',
		label: () => m.shell_nav_search(),
		icon: 'search',
		group: 1,
		also: ['/t', '/compare']
	},
	{
		id: 'discover',
		href: '/discover',
		label: () => m.shell_nav_discover(),
		icon: 'compass',
		group: 1
	},
	{ id: 'alerts', href: '/alerts', label: () => m.shell_nav_alerts(), icon: 'bookmark', group: 1 },
	{
		id: 'insights',
		href: '/insights',
		label: () => m.shell_nav_insights(),
		icon: 'gauge',
		group: 2
	},
	{
		id: 'activity',
		href: '/settings/jobs',
		label: () => m.look_nav_activity(),
		icon: 'queue',
		group: 2,
		also: ['/settings/import']
	},
	{
		id: 'sources',
		href: '/settings/sources',
		label: () => m.look_nav_sources(),
		icon: 'database',
		group: 2,
		also: ['/settings/companions', '/settings/workers']
	},
	{
		id: 'filters',
		href: '/settings/filters',
		label: () => m.look_nav_filters(),
		icon: 'shield',
		group: 3,
		also: ['/settings/blocklists']
	},
	{
		id: 'settings',
		href: '/settings',
		label: () => m.shell_nav_settings(),
		icon: 'settings',
		group: 3,
		also: ['/logs']
	}
];

export interface MoreItem {
	id: 'import' | 'backup' | 'logs' | 'syntax' | 'help' | 'about';
	href: string;
	label: () => string;
}

// The menu's items. Only existing routes are offered (§10.3), and nav.test.ts fails when an href
// names neither a route nor a registered Settings screen.
export const MORE: readonly MoreItem[] = [
	{ id: 'import', href: '/settings/import', label: () => m.shell_more_import() },
	{ id: 'logs', href: '/logs', label: () => m.shell_more_logs() },
	{ id: 'help', href: '/help', label: () => m.help_title() },
	{ id: 'about', href: '/settings/about', label: () => m.shell_more_about() }
];

const within = (path: string, root: string) => path === root || path.startsWith(root + '/');

/** The section of `pathname`: the one with the longest matching path. */
export function sectionOf(pathname: string): Destination | undefined {
	let best: Destination | undefined;
	let length = 0;
	for (const d of DESTINATIONS)
		for (const root of [d.href, ...(d.also ?? [])])
			if (root.length > length && within(pathname, root)) [best, length] = [d, root.length];
	return best;
}
export const isActive = (d: Destination, pathname: string) => sectionOf(pathname) === d;

// Density in links lives in density.ts, so link-only pages don't load this table (X-alert-search-headroom).
export { withDensity } from './density';
