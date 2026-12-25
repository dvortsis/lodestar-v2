// Plain words for the settings that only hand-built screens show (VA-028). The settings schema names
// a message for every label, but those screens write their own, so Changed from default had only the
// raw key ("group_versions"). One message per field: "label | value=words | value=words".
//
// Loaded with the Overview's rows. Where a screen has the same words, these are copies, as in
// `shell/find-parts.ts` and for the same reason (the screens' first views); `names.test.ts` fails
// when one differs, and when a field of the schema has neither a label nor an entry here.
import { formatCount, formatDateTime } from '$lib/format';
import { currentLocale } from '$lib/i18n/locale.svelte';
import { m } from '$lib/paraglide/messages.js';
import { displayValue } from '../form/display';
import { fieldLabel, settingText } from '../form/messages';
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

/** Its values' words: the lasting verbosity has the temporary one's. */
const valueWords = (spec: FieldSpec) =>
	spec.key === 'logging.verbosity'
		? NAMES['logging.temporary_verbosity']!().split(' | ')
		: words(spec);

/** Names that aren't translated, as `themes.json` and the language list have them. */
const NAME: Readonly<Record<string, string>> = {
	en: 'English',
	zh: '中文',
	midnight: 'Midnight OLED / Daylight',
	'okabe-ito': 'Okabe-Ito',
	'paper-ink': 'Paper & Ink',
	'rose-pine': 'Rosé Pine'
};
/** A theme's name from its id: `tokyo-night` → "Tokyo Night". */
const themeName = (id: string): string => {
	const family = id.replace(/^custom-|-(light|dark)$/g, '');
	return NAME[family] ?? family.replace(/-/g, ' ').replace(/\b\w/g, (c) => c.toUpperCase());
};

/** An address or a path, which reads best in Mono; words and numbers don't. */
const CODE = /[/\\:.]/;

/** A changed value in words, and whether it's code. */
export function valueOf(spec: FieldSpec, value: unknown): { text: string; code: boolean } {
	const plain = (text: string) => ({ text, code: false });
	const word = valueWords(spec)?.find((w) => w.startsWith(`${String(value)}=`));
	if (word) return plain(word.slice(word.indexOf('=') + 1));
	// Until when something is on: a time, not seconds; -1 is until it's turned off.
	if (spec.name.endsWith('_until') && typeof value === 'number' && value)
		return plain(
			value < 0 ? m.settings_overview_until_off() : formatDateTime(value, currentLocale())
		);
	if (spec.name === 'digest_hour') return plain(`${String(value).padStart(2, '0')}:00`);
	if (typeof value === 'string' && value) {
		if (/theme/.test(spec.name)) return plain(themeName(value));
		if (spec.name === 'language') return plain(NAME[value] ?? value);
	}
	if (Array.isArray(value)) {
		if (!value.length) return plain(m.settings_overview_none());
		// The download clients: how many, never what's in them.
		if (typeof value[0] === 'object') return plain(formatCount(value.length, currentLocale()));
		// Channels, by the names their settings' groups have.
		if (/^route_|_channels$/.test(spec.name))
			return plain(
				value.map((v) => settingText(`settings.group.${v}`) ?? String(v).toUpperCase()).join(', ')
			);
	}
	// A list of keys or kinds has no short form: that it's set is what the row says.
	if (value !== null && typeof value === 'object' && !Array.isArray(value))
		return plain(m.settings_overview_secret_set());
	const text = displayValue(spec, value);
	const free =
		Array.isArray(value) ||
		(typeof value === 'string' &&
			spec.kind !== 'enum' &&
			!/^(default_client|time_zone|window)$/.test(spec.name));
	return { text, code: free && CODE.test(text) };
}
