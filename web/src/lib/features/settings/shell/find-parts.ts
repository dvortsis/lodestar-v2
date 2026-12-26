// The parts of the hand-built Settings screens that search can find (§10.10.3). The settings schema
// knows nothing of them, so they're listed here: the screen, the id on the part's heading (or on its
// section when it has none), and one message, "label | other words people look for".
//
// The label is the screen's own, copied: sharing the screens' messages would move them into chunks
// that every first view of those screens then loads (measured: 120 to 280 B each).
// `find-parts.test.ts` fails when a copy differs from the screen's label, when a listed place is gone,
// and when a hand-built screen has a section heading that is neither listed here nor left out there
// with a reason.
//
// Loaded only with the search (find.ts). A part shows no value.
import { m } from '$lib/paraglide/messages.js';

/** The screen's id (`''` is the Overview), the place's id, and "label | other words". */
export type Part = readonly [screen: string, id: string, text: () => string];

export const PARTS: readonly Part[] = [
	['', 'start-backups', m.settings_find_part_start_backups],
	['appearance', 'ap-theme', m.settings_find_part_ap_theme],
	['appearance', 'ap-density', m.settings_find_part_ap_density],
	['appearance', 'ap-motion', m.settings_find_part_ap_motion],
	['appearance', 'ap-illustrations', m.settings_find_part_ap_illustrations],
	['appearance', 'ap-adult', m.settings_find_part_ap_adult],
	['keyboard', 'shortcuts-single', m.settings_find_part_shortcuts_single],
	['keyboard', 'shortcuts-keys-heading', m.settings_find_part_shortcuts_keys],
	['import', 'upload-files', m.settings_find_part_upload_files],
	['filters', 'filters-core-h', m.settings_find_part_filters_core],
	['filters', 'filters-packs-h', m.settings_find_part_filters_packs],
	['filters', 'filters-rules-h', m.settings_find_part_filters_rules],
	['filters', 'filters-overrides-h', m.settings_find_part_filters_overrides],
	['filters', 'filters-exceptions-h', m.settings_find_part_filters_exceptions],
	['filters', 'filters-allow-h', m.settings_find_part_filters_allow],
	['filters', 'filters-undo-h', m.settings_find_part_filters_undo],
	['filters', 'filters-queue-h', m.settings_find_part_filters_queue],
	['blocklists', 'blocklists-mine-h', m.settings_find_part_blocklists_mine],
	['blocklists', 'blocklists-catalog-h', m.settings_find_part_blocklists_catalog],
	['outputs', 'outputs-torznab', m.settings_find_part_outputs_torznab],
	['outputs', 'outputs-bitmagnet', m.settings_find_part_outputs_bitmagnet],
	['general', 'settings-portability', m.settings_find_part_settings_portability],
	['updates', 'updates-how', m.settings_find_part_updates_how],
	['logging', 'logging-events', m.settings_find_part_logging_events],
	['logging', 'logging-data', m.settings_find_part_logging_data],
	['logging', 'logging-optins', m.settings_find_part_logging_optins],
	['logging', 'logging-files', m.settings_find_part_logging_files],
	['security', 'security-password', m.settings_find_part_security_password],
	['security', 'security-sessions', m.settings_find_part_security_sessions],
	['security', 'security-keys-heading', m.settings_find_part_security_keys],
	['security', 'security-proxy', m.settings_find_part_security_proxy],
	['security', 'security-cookies', m.settings_find_part_security_cookies],
	['about', 'about-version', m.settings_find_part_about_version],
	['about', 'about-support', m.settings_find_part_about_support],
	['about', 'about-build', m.settings_find_part_about_build],
	['about', 'about-install', m.settings_find_part_about_install],
	['about', 'about-formats', m.settings_find_part_about_formats],
	['about', 'about-help', m.settings_find_part_about_help],
	['about', 'about-privacy', m.settings_find_part_about_privacy],
	['about', 'about-diagnostics', m.settings_find_part_about_diagnostics],
	['about', 'about-legal', m.settings_find_part_about_legal],
	['about', 'about-licences', m.settings_find_part_about_licences]
];

/** Fields of the schema that a hand-built screen shows through the form engine: the screen, by
 * the field's section and group. The other `preferences` groups are parts above. */
export const HAND_BUILT_FIELDS: Readonly<Record<string, string>> = {
	'preferences.region': 'language',
	'watch.watch': 'import'
};
