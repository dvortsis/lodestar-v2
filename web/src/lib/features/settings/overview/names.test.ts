import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { afterEach, beforeAll, describe, expect, it } from 'vitest';
import { themeLabel } from '$lib/format/label-theme';
import { m } from '$lib/paraglide/messages.js';
import { setLocale } from '$lib/paraglide/runtime.js';
import { loadMessages, settingText } from '../form/messages';
import { indexView } from '../form/schema';
import { CHOICES, channelLabel } from '../screens2/channels';
import type { FieldKey } from '../form/types';
import { FIELD_SCREENS } from '../shell/find';
import { HAND_BUILT_FIELDS } from '../shell/find-parts';
import { INERT, screens } from '../shell/screens';
import { changedFromDefault, UNUSED } from './logic';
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
const specs = view
	.fieldsOf(golden.sections.map((s: { section: string }) => s.section))
	.filter((s) => !UNUSED.test(s.key));
const spec = (key: string) => view.spec(key as FieldKey)!;

/** The screens' own words, where one has the same: the copies in NAMES must match them. */
const SAME: Readonly<Record<string, readonly (() => string)[]>> = {
	'content.show_adult': [m.appearance_adult_label],
	'content.torznab_adult': [m.settings_outputs_torznab_adult_heading],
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

	it.each(['en', 'zh'] as const)('has a word for every choice of every setting (%s)', (lang) => {
		setLocale(lang, { reload: false });
		const raw: string[] = [];
		let choices = 0;
		for (const s of specs)
			for (const choice of s.enum ?? []) {
				choices++;
				const own = `settings.${s.section}.${s.name}.option.${choice}`;
				// Its own message, or one of NAMES (a word that is the raw value has neither).
				if (settingText(own) === undefined && valueOf(s, choice).text === choice)
					raw.push(`${s.key}=${choice}`);
			}
		expect(raw).toEqual([]);
		expect(choices).toBeGreaterThan(60);
		for (const [field, list] of Object.entries(CHOICES)) {
			const s = specs.find((x) => x.name === field)!;
			for (const id of list) {
				const said = valueOf(s, [id]).text;
				if (id === 'rss') expect(said).toBe('RSS');
				else expect(said, `${field}=${id}`).toBe(channelLabel(id));
			}
		}
	});

	it.each(['en', 'zh'] as const)("has the Logging screen's own words (%s)", (lang) => {
		setLocale(lang, { reload: false });
		const verbosity = [
			m.settings_logging_verbosity_errors,
			m.settings_logging_verbosity_warnings,
			m.settings_logging_verbosity_normal,
			m.settings_logging_verbosity_detailed,
			m.settings_logging_verbosity_everything
		];
		for (const key of ['logging.verbosity', 'logging.temporary_verbosity'])
			expect(spec(key).enum!.map((v) => valueOf(spec(key), v).text)).toEqual(
				verbosity.map((x) => x())
			);
		for (const s of specs.filter((s) => s.name.endsWith('_until')))
			expect(valueOf(s, -1).text, s.key).toBe(m.settings_logging_for_until_off());
	});

	it('names every theme as Appearance does', () => {
		const { themes } = JSON.parse(
			readFileSync(join(import.meta.dirname, '../../../../../static/themes.json'), 'utf8')
		) as { themes: { id: string; family: string }[] };
		expect(themes.length).toBeGreaterThan(40);
		for (const { id } of themes) {
			const family = id.replace(/-(light|dark)$/, '');
			for (const v of [id, family])
				expect(valueOf(spec('preferences.theme'), v).text, v).toBe(themeLabel(v, themes));
		}
		expect(valueOf(spec('preferences.theme_dark'), 'custom-my-own-dark').text).toBe('My Own');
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
		expect(said('updates.window', '02:00-05:00')).toBe('02:00-05:00');
		expect(said('preferences.time_zone', 'Europe/London')).toBe('Europe/London');
		expect(said('preferences.language', 'zh')).toBe('中文');
		expect(said('insights.digest_hour', 8)).toBe('08:00');
		expect(said('notifications.route_alerts', ['email', 'ntfy'])).toBe('Email, ntfy');
		// Emptied, and a list whose items hold an address and a user name: only how many.
		for (const key of ['trackers.trackers', 'integrations.clients', 'notifications.route_alerts'])
			expect(said(key, []), key).toBe('None');
		const client = { id: 'home', name: 'Home', url: 'http://192.0.2.5:8080', username: 'someone' };
		expect(said('integrations.clients', [client, client])).toBe('2');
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
					s.fields.map((f) => [
						f.name,
						{ value: f.name === 'clients' ? [] : 1, source: 'db', env: null, is_default: false }
					])
				)
			})),
			own
		);
		expect(
			groups.flatMap((g) => g.rows.map((r) => r.spec.key)).filter((k) => UNUSED.test(k))
		).toEqual([]);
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
