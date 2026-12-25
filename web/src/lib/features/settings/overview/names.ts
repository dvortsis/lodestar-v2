// Plain words for the settings that only hand-built screens show (VA-028). The settings schema names
// a message for every label, but those screens write their own, so Changed from default had only the
// raw key ("group_versions"). One message per field: "label | value=words | value=words".
//
// Loaded with the Overview's rows. Where a screen has the same words, these are copies, as in
// `shell/find-parts.ts` and for the same reason (the screens' first views); `names.test.ts` fails
// when one differs, and when a field of the schema has neither a label nor an entry here.
import { formatDateTime } from '$lib/format';
import { currentLocale } from '$lib/i18n/locale.svelte';
import { m } from '$lib/paraglide/messages.js';
import { displayValue } from '../form/display';
import { fieldLabel } from '../form/messages';
import type { FieldSpec } from '../form/types';

export const NAMES: Readonly<Record<string, () => string>> = {
	'content.show_adult': m.settings_overview_name_show_adult,
	'content.torznab_adult': m.settings_overview_name_torznab_adult,
	'content.stremio_adult': m.settings_overview_name_stremio_adult,
	'content.export_adult': m.settings_overview_name_export_adult,
	'updates.mode': m.settings_overview_name_update_mode,
	'updates.level': m.settings_overview_name_update_level,
	'updates.security_fixes': m.settings_overview_name_security_fixes,
	'updates.wait_days': m.settings_overview_name_wait_days,
	'updates.window': m.settings_overview_name_window,
	'updates.allow_reindex': m.settings_overview_name_allow_reindex,
	'updates.channel': m.settings_overview_name_channel,
	'updates.notify_before': m.settings_overview_name_notify_before,
	'updates.notify_after': m.settings_overview_name_notify_after,
	'updates.notify_failure': m.settings_overview_name_notify_failure,
	'preferences.theme': m.settings_overview_name_theme,
	'preferences.theme_dark': m.settings_overview_name_theme_dark,
	'preferences.mode': m.settings_overview_name_mode,
	'preferences.density': m.settings_overview_name_density,
	'preferences.motion': m.settings_overview_name_motion,
	'preferences.illustrations': m.settings_overview_name_illustrations,
	'preferences.shortcuts': m.settings_overview_name_shortcuts,
	'preferences.shortcut_keys': m.settings_overview_name_shortcut_keys,
	'preferences.group_versions': m.settings_overview_name_group_versions,
	'logging.temporary_verbosity': m.settings_overview_name_temporary_verbosity,
	'logging.temporary_until': m.settings_overview_name_temporary_until,
	'logging.data': m.settings_overview_name_data,
	'logging.data_until': m.settings_overview_name_data_until,
	'logging.kinds': m.settings_overview_name_kinds,
	'logging.peer_activity_until': m.settings_overview_name_peer_until,
	'logging.change_details_until': m.settings_overview_name_changes_until
};

/** The log outputs' labels are in a map of their own (`LoggingScreen.svelte`). */
const LOG_OUTPUT = /^settings\.logging\.(?=console_|file_|event_log_)/;
export const labelKey = (key: string): string => key.replace(LOG_OUTPUT, 'settings.logoutput.');

const words = (spec: FieldSpec): string[] | undefined => NAMES[spec.key]?.().split(' | ');

export const nameOf = (spec: FieldSpec): string =>
	words(spec)?.[0] ?? fieldLabel({ ...spec, labelKey: labelKey(spec.labelKey) });

/** An address or a path, which reads best in Mono; words and numbers don't. */
const CODE = /[/\\:.]/;

/** A changed value in words, and whether it's code. */
export function valueOf(spec: FieldSpec, value: unknown): { text: string; code: boolean } {
	const plain = (text: string) => ({ text, code: false });
	const word = words(spec)?.find((w) => w.startsWith(`${String(value)}=`));
	if (word) return plain(word.slice(word.indexOf('=') + 1));
	// Until when something is on: a time, not seconds.
	if (spec.name.endsWith('_until') && typeof value === 'number' && value > 0)
		return plain(formatDateTime(value, currentLocale()));
	// A list of keys or kinds has no short form: that it's set is what the row says.
	if (value !== null && typeof value === 'object' && !Array.isArray(value))
		return plain(m.settings_overview_secret_set());
	const text = displayValue(spec, value);
	const free = Array.isArray(value) || (typeof value === 'string' && spec.kind !== 'enum');
	return { text, code: free && CODE.test(text) };
}
