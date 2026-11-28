// The five stable destinations (§10.3), the overflow menu and the active-state rule. Labels are
// message calls so a language change re-renders them.
import { m } from '$lib/paraglide/messages.js';

// `resolve()` is typed by route id; our links are dynamic strings (query, density), so they are
// cast to one id. There is no base path, so it returns the path unchanged.
export type Route = '/search';

export type DestinationId = 'search' | 'discover' | 'alerts' | 'insights' | 'settings';

export interface Destination {
	id: DestinationId;
	href: string;
	label: () => string;
}

export const DESTINATIONS: readonly Destination[] = [
	{ id: 'search', href: '/search', label: () => m.shell_nav_search() },
	{ id: 'discover', href: '/discover', label: () => m.shell_nav_discover() },
	{ id: 'alerts', href: '/alerts', label: () => m.shell_nav_alerts() },
	{ id: 'insights', href: '/insights', label: () => m.shell_nav_insights() },
	{ id: 'settings', href: '/settings', label: () => m.shell_nav_settings() }
];

export interface MoreItem {
	id: 'import' | 'backup' | 'logs' | 'syntax' | 'help' | 'about';
	href: string;
	label: () => string;
}

// The overflow menu's items. Only existing routes are offered (§10.3), and
// nav.test.ts fails when an href names neither a route nor a registered Settings screen.
// Import opens Settings → Add torrent files (UP-2), labelled "Import" as §10.3 names it (the
// screen's own words cost the Search route a byte over its budget). Backup returns when its
// Settings screen registers; the Syntax guide, when /help/syntax exists.
export const MORE: readonly MoreItem[] = [
	{ id: 'import', href: '/settings/import', label: () => m.shell_more_import() },
	{ id: 'logs', href: '/logs', label: () => m.shell_more_logs() },
	{ id: 'help', href: '/help', label: () => m.help_title() },
	{ id: 'about', href: '/settings/about', label: () => m.shell_more_about() }
];

/** Whether `pathname` is inside the destination (`/insights/harvest` is inside `/insights`). */
export function isActive(destination: Destination, pathname: string): boolean {
	const root = '/' + destination.href.split('/')[1];
	if (destination.id === 'search' && pathname.startsWith('/t/')) return true;
	return pathname === root || pathname.startsWith(root + '/');
}

// Density in links lives in density.ts, so link-only pages don't load this table (X-alert-search-headroom).
export { withDensity } from './density';
