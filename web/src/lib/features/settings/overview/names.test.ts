import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { afterEach, beforeAll, describe, expect, it } from 'vitest';
import { m } from '$lib/paraglide/messages.js';
import { setLocale } from '$lib/paraglide/runtime.js';
import { loadMessages, settingText } from '../form/messages';
import { indexView } from '../form/schema';
import type { FieldKey } from '../form/types';
import { INERT } from '../shell/screens';
import { labelKey, NAMES, nameOf, valueOf } from './names';

// B2's golden `GET /settings`: every field the server has.
const text = readFileSync(
	join(
		import.meta.dirname,
		'../../../../../../crates/lodestar/src/settings/golden/settings_index.txt'
	),
	'utf8'
);
const golden = JSON.parse(text.slice(text.indexOf('\n') + 1));
const view = indexView(golden);
const specs = view.fieldsOf(golden.sections.map((s: { section: string }) => s.section));
const spec = (key: string) => view.spec(key as FieldKey)!;

/** The screens' own words, where one has the same: the copies in NAMES must match them. */
const SAME: Readonly<Record<string, readonly (() => string)[]>> = {
	'content.show_adult': [m.appearance_adult_label],
	'content.export_adult': [m.settings_outputs_adult_heading],
	'updates.mode': [
		m.settings_updates_how_heading,
		m.settings_updates_mode_off,
		m.settings_updates_mode_notify,
		m.settings_updates_mode_auto,
		m.settings_updates_mode_image
	],
	'updates.level': [
		m.settings_updates_level_heading,
		m.settings_updates_level_fixes,
		m.settings_updates_level_features,
		m.settings_updates_level_all
	],
	'updates.security_fixes': [m.settings_updates_security_label],
	'updates.wait_days': [m.settings_updates_adv_wait],
	'updates.window': [m.settings_updates_adv_window],
	'updates.allow_reindex': [m.settings_updates_adv_reindex],
	'updates.channel': [
		m.settings_updates_adv_channel,
		m.settings_updates_adv_channel_stable,
		m.settings_updates_adv_channel_beta
	],
	'preferences.theme': [m.appearance_theme],
	'preferences.mode': [
		m.appearance_mode,
		m.appearance_mode_system,
		m.appearance_mode_light,
		m.appearance_mode_dark
	],
	'preferences.density': [
		m.appearance_density,
		m.appearance_density_compact,
		m.appearance_density_comfortable,
		m.appearance_density_cards
	],
	'preferences.motion': [
		m.appearance_motion,
		m.appearance_motion_system,
		m.appearance_motion_reduced,
		m.appearance_motion_full
	],
	'preferences.illustrations': [m.appearance_illustrations],
	'preferences.shortcuts': [m.shortcuts_single_label],
	'preferences.shortcut_keys': [m.shortcuts_field_label],
	'preferences.group_versions': [m.search_collapse_toggle],
	'logging.data': [
		m.settings_logging_preset,
		m.settings_logging_preset_private,
		m.settings_logging_preset_hashes,
		m.settings_logging_preset_full
	],
	'logging.kinds': [m.settings_logging_data]
};

beforeAll(() =>
	loadMessages([...golden.sections.map((s: { section: string }) => s.section), 'logoutput'])
);
afterEach(() => setLocale('en', { reload: false }));

describe('the words of Changed from default', () => {
	it.each(['en', 'zh'] as const)('names every setting the server has (%s)', (lang) => {
		setLocale(lang, { reload: false });
		const raw = specs
			.filter((s) => !INERT.has(s.key) && !NAMES[s.key] && !settingText(labelKey(s.labelKey)))
			.map((s) => s.key);
		expect(raw, 'add these to names.ts').toEqual([]);
		for (const s of specs) expect(nameOf(s), s.key).not.toContain('_');
	});

	it('has only fields the server has, with words for each of their choices', () => {
		for (const [key, words] of Object.entries(NAMES)) {
			const s = spec(key);
			expect(s, key).toBeDefined();
			const choices = words().split(' | ').slice(1);
			expect(choices.map((c) => c.split('=')[0]).sort(), key).toEqual(
				[...(s.enum ?? [])].map(String).sort()
			);
		}
	});

	it.each(['en', 'zh'] as const)("uses the screens' own words (%s)", (lang) => {
		setLocale(lang, { reload: false });
		for (const [key, own] of Object.entries(SAME)) {
			const [label, ...choices] = NAMES[key]!().split(' | ');
			const mine = [label, ...choices.map((c) => c.slice(c.indexOf('=') + 1))];
			expect(mine.slice(0, own.length), key).toEqual(own.map((x) => x()));
		}
	});

	it('writes values as words, and only addresses and paths as code', () => {
		const said = (key: string, value: unknown) => {
			const { text: t, code } = valueOf(spec(key), value);
			return code ? `\`${t}\`` : t;
		};
		expect(said('updates.mode', 'notify')).toBe('Check and notify');
		expect(said('preferences.group_versions', false)).toBe('Off');
		expect(said('crawler.intensity', 'low')).toBe('Low');
		expect(said('crawler.timeout_secs', 21)).toBe('21 seconds');
		expect(said('notifications.email_username', 'lodestar')).toBe('lodestar');
		expect(said('notifications.email_host', 'mail.example')).toBe('`mail.example`');
		expect(said('watch.folder', '/watch')).toBe('`/watch`');
		expect(said('trackers.trackers', ['udp://t.example:1'])).toBe('`udp://t.example:1`');
		// No key, JSON or bare seconds.
		expect(said('preferences.shortcut_keys', { 'search.focus': 'f' })).toBe('Set');
		expect(said('logging.data_until', 1_766_600_000)).toMatch(/2025/);
	});
});
