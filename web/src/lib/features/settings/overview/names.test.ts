import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { afterEach, beforeAll, describe, expect, it } from 'vitest';
import { m } from '$lib/paraglide/messages.js';
import { setLocale } from '$lib/paraglide/runtime.js';
import { loadMessages, settingText } from '../form/messages';
import { indexView } from '../form/schema';
import type { FieldKey } from '../form/types';
import { FIELD_SCREENS } from '../shell/find';
import { HAND_BUILT_FIELDS } from '../shell/find-parts';
import { INERT, screens } from '../shell/screens';
import { changedFromDefault } from './logic';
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

/** The hand-built screens' own source: a setting they have is named in it. */
const SOURCES: Readonly<Record<string, Record<string, string>>> = {
	appearance: import.meta.glob<string>('/src/lib/features/appearance/*.{svelte,ts}', {
		eager: true,
		query: '?raw',
		import: 'default'
	}),
	keyboard: import.meta.glob<string>('/src/lib/features/shortcuts/*.{svelte,ts}', {
		eager: true,
		query: '?raw',
		import: 'default'
	}),
	outputs: import.meta.glob<string>('/src/lib/features/settings/outputs/*.{svelte,ts}', {
		eager: true,
		query: '?raw',
		import: 'default'
	}),
	updates: import.meta.glob<string>('/src/lib/features/settings/updates/*.{svelte,ts}', {
		eager: true,
		query: '?raw',
		import: 'default'
	}),
	logging: import.meta.glob<string>('/src/lib/features/settings/logging/*.{svelte,ts}', {
		eager: true,
		query: '?raw',
		import: 'default'
	})
};

describe('where a changed setting is listed', () => {
	it('links every row to a screen that has the setting', () => {
		const own = (section: string) =>
			screens.find((s) => s.sections?.includes(section))?.id ??
			screens.find((s) => s.id === section)?.id;
		const groups = changedFromDefault(
			(key) => (INERT.has(key) ? undefined : view.spec(key)),
			golden.sections.map((s: { section: string; fields: { name: string }[] }) => ({
				section: s.section,
				revision: 1,
				restart_required: [],
				fields: Object.fromEntries(
					s.fields.map((f) => [f.name, { value: 1, source: 'db', env: null, is_default: false }])
				)
			})),
			own
		);
		const wrong: string[] = [];
		let links = 0;
		for (const g of groups)
			for (const { spec: s, unset } of g.rows) {
				const screen = screens.find((x) => x.id === g.id);
				// Logging's form shows these groups of its fields, in Outputs.svelte.
				const has: boolean =
					(s.section === 'logging' && ['console', 'file'].includes(s.group)) ||
					!!screen?.sections?.includes(s.section) ||
					(FIELD_SCREENS.has(g.id) && s.section === g.id) ||
					HAND_BUILT_FIELDS[`${s.section}.${s.group}`] === g.id ||
					Object.entries(SOURCES[g.id] ?? {}).some(
						([file, code]) => !file.includes('.test.') && new RegExp(`\\b${s.name}\\b`).test(code)
					);
				// A row without a link is a setting no Settings screen sets, and only that.
				if (has === unset || !g.linked) wrong.push(`${s.key} under ${g.id}`);
				if (!unset) links++;
			}
		expect(wrong.join('\n')).toBe('');
		expect(links).toBeGreaterThan(60);
	});
});
