import { afterEach, describe, expect, it, vi } from 'vitest';
import { m } from '$lib/paraglide/messages.js';
import { getLocale, setLocale } from '$lib/paraglide/runtime.js';
import { HAND_BUILT_FIELDS, PARTS } from './find-parts';
import { screens } from './screens';

// The hand-built screens' own source: every `id="…"` in it, so a part whose place was renamed, or a
// new section nobody listed, fails here and not on the screen.
const SOURCES = import.meta.glob<string>(
	[
		'/src/lib/features/{appearance,shortcuts,upload,filters,blocklists,sources,workers,jobs}/**/*.svelte',
		'/src/lib/features/settings/{about,logging,outputs,overview,security,shell,updates}/**/*.svelte',
		'!**/testing/**'
	],
	{ eager: true, query: '?raw', import: 'default' }
);
const source = Object.values(SOURCES).join('\n');

/** Each part's label as its screen says it. */
const SCREEN_LABEL: Readonly<Record<string, () => string>> = {
	'start-backups': m.settings_find_start_backups,
	'ap-theme': m.appearance_theme,
	'ap-density': m.appearance_density,
	'ap-motion': m.appearance_motion,
	'ap-illustrations': m.appearance_illustrations,
	'ap-adult': m.appearance_adult,
	'shortcuts-single': m.shortcuts_single_label,
	'shortcuts-keys-heading': m.shortcuts_field_label,
	'upload-files': m.upload_files_heading,
	'filters-core-h': m.filters_core_heading,
	'filters-packs-h': m.filters_packs_heading,
	'filters-rules-h': m.filters_rules_heading,
	'filters-overrides-h': m.filters_overrides_heading,
	'filters-exceptions-h': m.filters_exceptions_heading,
	'filters-allow-h': m.filters_allow_heading,
	'filters-undo-h': m.filters_undo_heading,
	'filters-queue-h': m.filters_queue_heading,
	'blocklists-mine-h': m.blocklists_mine_heading,
	'blocklists-catalog-h': m.blocklists_catalog_heading,
	'outputs-torznab': m.settings_outputs_torznab_heading,
	'outputs-bitmagnet': m.settings_outputs_bitmagnet_heading,
	'settings-portability': m.settings_shell_portability,
	'updates-how': m.settings_updates_how_heading,
	'logging-events': m.settings_logging_events_title,
	'logging-data': m.settings_logging_data,
	'logging-optins': m.settings_logging_optins,
	'logging-files': m.settings_logging_files,
	'security-password': m.settings_security_password_heading,
	'security-sessions': m.settings_security_sessions_heading,
	'security-keys-heading': m.settings_security_keys_heading,
	'security-proxy': m.settings_security_proxy_heading,
	'security-cookies': m.settings_security_cookies_heading,
	// Its heading is "Lodestar 0.6.1", so the search has a word of its own.
	'about-version': m.settings_updates_history_col_version,
	// True in a fork too, whose About has no support line: the search doesn't know the repository.
	'about-support': () => (getLocale() === 'zh' ? '支持本项目' : 'Support this project'),
	'about-build': m.settings_about_build,
	'about-install': m.settings_about_install,
	'about-formats': m.settings_about_formats,
	'about-help': m.settings_about_help,
	'about-privacy': m.settings_about_privacy,
	'about-diagnostics': m.settings_about_diagnostics,
	'about-legal': m.settings_about_legal,
	'about-licences': m.settings_about_licences
};

/** Sections with an id that search leaves out, and why. */
const LEFT_OUT: Readonly<Record<string, string>> = {
	'about-details': 'a title over Build details, This installation and Data formats',
	'about-updates': 'a link to Updates, which is found',
	'ed-title': 'the theme editor, behind Theme',
	'filters-floor-h': 'only while entries wait; the screen shows it at its top',
	'filters-listed-h': 'behind Review queue',
	'filters-mine-h': 'behind Child-safety core rules, once something was marked',
	'filters-packs-detail-h': 'behind Packs',
	'logging-danger': 'only with files that hold torrent details; Log files is found',
	'logging-never': 'a list with nothing to set, under Data in log lines',
	'logging-preview': 'under Events',
	'outputs-key-new': 'under Torznab',
	'overview-attention': 'the Overview itself',
	'overview-changed': 'the Overview itself',
	'overview-start': 'the Overview itself; its Backups row is found',
	'security-key-new': 'under API keys and feed tokens',
	'sources-legend-h': 'an explanation, with nothing to set',
	'updates-danger': 'only after an update that can be rolled back; How to update is found by it',
	'updates-history': 'only once there is some; How to update is found by it',
	'updates-pause': 'only while updates are on; How to update is found by it',
	'updates-releases': 'only after a check; How to update is found by it',
	'updates-status': 'the top of Updates'
};

afterEach(() => {
	setLocale('en', { reload: false });
	vi.restoreAllMocks();
});

describe('the parts of the hand-built screens', () => {
	it('names a screen that exists, and each place once', () => {
		const ids = new Set(['', ...screens.map((s) => s.id)]);
		for (const [screen, id] of PARTS) expect(ids, id).toContain(screen);
		for (const id of Object.values(HAND_BUILT_FIELDS)) expect(ids).toContain(id);
		expect(new Set(PARTS.map(([, id]) => id)).size).toBe(PARTS.length);
	});

	it('has a place on its screen for every part', () => {
		for (const [, id] of PARTS) {
			// The Overview's rows take their id from the row (`start-{r.id}`).
			const there = new RegExp(`\\sid="${id}"`).test(source) || id === 'start-backups';
			expect(there, `no element with id="${id}"`).toBe(true);
		}
		expect(source).toMatch(/\sid="start-\{r\.id\}"/);
	});

	it('lists every section heading of those screens, or says here why not', () => {
		// A heading's own id, or the one a `Later` section passes to its heading.
		const headings = [...source.matchAll(/<(?:h2|h3|Later)\b[^>]*?\sid="([a-z0-9-]+)"/g)].map(
			(x) => x[1]!
		);
		expect(headings.length).toBeGreaterThan(30);
		const known = new Set([...PARTS.map(([, id]) => id), ...Object.keys(LEFT_OUT)]);
		const missing = [...new Set(headings)].filter((id) => !known.has(id));
		expect(missing, 'add these to find-parts.ts, or to LEFT_OUT with a reason').toEqual([]);
		// Nothing stays on the left-out list once its section is gone.
		expect(Object.keys(LEFT_OUT).filter((id) => !headings.includes(id))).toEqual([]);
	});

	it.each(['en', 'zh'] as const)('calls each part what its screen calls it (%s)', (lang) => {
		setLocale(lang, { reload: false });
		expect(Object.keys(SCREEN_LABEL)).toEqual(PARTS.map(([, id]) => id));
		for (const [, id, text] of PARTS) expect(text().split(' | ')[0], id).toBe(SCREEN_LABEL[id]!());
	});
});
