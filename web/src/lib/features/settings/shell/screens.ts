// The Settings screen registry (§10.10.2): which screens exist, in which group and order. A feature
// registers a screen by exporting `screen` (one), `screens` (several) or a default of either from a
// tiny `screen.ts`: `features/settings/<part>/screen.ts` or `features/<feature>/screen.ts`.
// `/settings/[section]` finds it here. Keep screen.ts small, since every Settings page loads it: a
// hand-built screen's body and a screen's extras are dynamic imports (`load`, `extra`).
//
// What an entry costs on every Settings first view, measured by inserting entries into the built
// chunk, gzip -9 (X-settings-registry-slim): 25 B for its title in en and zh, and ≈ 40–60 B for
// the entry with its `iconLoad` and `load` (each new chunk Vite names in the preload lists adds
// ≈ 10 B; Logging's entry measured 81 B in #289). The navigation shows every title on first paint,
// so titles stay here: in the shell's chunk they would cost the same on every first view, and a
// feature couldn't register itself. Keep the rest off:
// - a purpose line or notice goes in the file's lazy `about` module (`About`), never in the entry;
// - an icon goes through `iconLoad` (an eager Phosphor icon is ≈ 300–400 B);
// - a large body is forwarded through a tiny `body.ts` (Security, Logging), so its long preload
//   list stays out of here.

import type { Component } from 'svelte';
import { m } from '$lib/paraglide/messages.js';
import type { FieldSpec } from '../form/types';
import type { SettingsIndexView } from '../form/schema';

export const groups = [
	{ id: 'preferences', label: () => m.settings_shell_preferences() },
	{ id: 'crawling', label: () => m.settings_shell_crawling() },
	{ id: 'library', label: () => m.settings_shell_library() },
	{ id: 'connections', label: () => m.settings_shell_connections() },
	{ id: 'system', label: () => m.settings_shell_system() }
] as const;

export type ScreenGroup = (typeof groups)[number]['id'];

/** The order inside each group (§10.10.2); an id not listed goes last, by title. */
export const SCREEN_ORDER: Record<ScreenGroup, readonly string[]> = {
	preferences: ['appearance', 'keyboard', 'language'],
	crawling: ['crawler', 'network', 'sources', 'workers', 'jobs', 'companions'],
	library: ['storage', 'search', 'trackers', 'filters'],
	connections: ['integrations', 'outputs', 'notifications', 'insights'],
	system: ['general', 'updates', 'logging', 'security', 'about']
};

// Screens that can't act in this run (§10.10.2): the navigation and find leave them out, and a
// direct link still opens the screen, which explains itself. `availability.ts` reads `/system`
// and sets it (the shell through find-keys.ts, once the navigation shows, and the command palette); the shell keeps its own reactive copy.
// Record: docs/decisions/2026-12-19-X-dra-companions-nav.md.
let hiddenIds: readonly string[] = [];
/** Whether the navigation and find leave this screen out. */
export const isHidden = (id: string): boolean => hiddenIds.includes(id);
/** The screens known to be left out so far: none until `/system` has answered. */
export const hiddenNow = (): readonly string[] => hiddenIds;
/** What `/system` said (availability.ts); tests reset it. */
export const setHidden = (ids: readonly string[]): void => void (hiddenIds = ids);

/** A screen's longer strings, loaded off the first view (`Screen.about`). */
export interface About {
	/** The one-sentence purpose under a generated screen's heading, also matched by the filter. */
	purpose?: () => string;
	/** A line above a generated screen's form (why it's read-only, say). */
	notice?: () => string;
}

export interface Screen {
	/** The URL segment: `/settings/<id>`. */
	id: string;
	group: ScreenGroup;
	title: () => string;
	/**
	 * The `About` of the screens of one registry file, by screen id: one lazy module the file's
	 * entries share. It loads when a generated screen opens and when the filter is first used, so no
	 * first view carries these strings.
	 */
	about?: () => Promise<Record<string, About>>;
	/** A `~icons/ph/*` component; the gear when absent. */
	icon?: Component;
	/** The same, loaded after the navigation shows (the gear holds its place), for a screen whose icon
	 * would otherwise weigh on every Settings page. */
	iconLoad?: () => Promise<{ default: Component }>;
	/**
	 * A hand-built screen, loaded when it opens. It renders everything below the shell, its own
	 * `<h1>` included. Name its file `*Screen.svelte`: `.size-limit.mjs` keeps it off a section's
	 * first view by that name.
	 */
	load?: () => Promise<{ default: Component }>;
	/** A generated screen: the schema sections whose fields the form engine shows. */
	sections?: readonly string[];
	/** Every field of a generated screen is read-only (its guarded flow isn't built yet). */
	readOnly?: boolean;
	/** A panel after a generated screen's form, loaded once the form shows. */
	extra?: () => Promise<{ default: Component }>;
}

const isScreen = (v: unknown): v is Screen =>
	typeof v === 'object' &&
	v !== null &&
	typeof (v as Screen).id === 'string' &&
	groups.some((g) => g.id === (v as Screen).group) &&
	typeof (v as Screen).title === 'function' &&
	(typeof (v as Screen).load === 'function' ||
		(Array.isArray((v as Screen).sections) && (v as Screen).sections!.length > 0));

/**
 * The screens these modules' default exports hold (one screen, or a list), in navigation order. A
 * screen listed twice counts once; anything that isn't a screen, and a repeated id after its first,
 * is left out (and named in development).
 */
export function collect(modules: Record<string, unknown>): Screen[] {
	const seen = new Set<unknown>();
	const ids = new Set<string>();
	const out: Screen[] = [];
	const take = (value: unknown, path: string) => {
		// A module without a default export would otherwise vanish from the navigation.
		if (value === undefined && import.meta.env.DEV)
			console.error(`settings: ${path} has no default export`);
		for (const v of Array.isArray(value) ? value : [value]) {
			if (v === undefined || seen.has(v)) continue;
			seen.add(v);
			if (isScreen(v) && !ids.has(v.id)) {
				ids.add(v.id);
				out.push(v);
			} else if (import.meta.env.DEV) {
				console.error(`settings: ${path} exports an invalid or repeated screen`);
			}
		}
	};
	for (const [path, value] of Object.entries(modules).sort(([a], [b]) => a.localeCompare(b)))
		take(value, path);
	const group = (s: Screen) => groups.findIndex((g) => g.id === s.group);
	const rank = (s: Screen) => {
		const at = SCREEN_ORDER[s.group].indexOf(s.id);
		return at < 0 ? SCREEN_ORDER[s.group].length : at;
	};
	return out.sort(
		(a, b) => group(a) - group(b) || rank(a) - rank(b) || a.title().localeCompare(b.title())
	);
}

export const screens: readonly Screen[] = collect(
	// Only each module's default export: no module namespace object per screen in the chunk every
	// Settings page loads (OUT-2 paid for its registry entry this way).
	import.meta.glob(['/src/lib/features/settings/*/screen.ts', '/src/lib/features/*/screen.ts'], {
		eager: true,
		import: 'default'
	})
);

/**
 * Fields the server stores and shows but nothing reads yet (`settings/transport.rs`: "change nothing
 * but what's saved"), so a switch for them would do nothing. They're left out of the screens and of
 * Settings search until they act (UI review I18).
 */
export const INERT: ReadonlySet<string> = new Set(['transport.utp', 'transport.fallback_to_tcp']);

export function screenFields(screen: Screen, index: SettingsIndexView): FieldSpec[] {
	return index
		.fieldsOf([...(screen.sections ?? [])])
		.filter((spec) => !INERT.has(spec.key))
		.map((spec) => ({
			...spec,
			readOnly:
				spec.readOnly ||
				screen.readOnly === true ||
				(spec.danger !== undefined && spec.danger !== 'disruptive')
		}));
}

/** The screen's `About`, or none when it has none. A chunk that fails to load rejects. */
export async function aboutOf(screen: Screen): Promise<About> {
	return (await screen.about?.())?.[screen.id] ?? {};
}
