// Settings that nothing reads yet say so, in both languages, as Transport's uTP fields do
// (X-crfix-integrations): notification routing, the digest and the search log wait for
// X-notify-dispatch and the query-log writer. Remove a key here when its consumer lands.
import { describe, expect, it } from 'vitest';
import en from './messages/en.json';
import zh from './messages/zh.json';
import updatesEn from './updates/messages/en.json';
import updatesZh from './updates/messages/zh.json';

const INACTIVE = [
	'settings_notifications_route_alerts',
	'settings_notifications_route_updates',
	'settings_notifications_route_health',
	'settings_insights_digest',
	'settings_insights_digest_day',
	'settings_insights_digest_hour',
	'settings_insights_digest_channels',
	'settings_insights_query_logging',
	'settings_insights_query_retention_days'
];

// One help sentence per group says why (trimmed for size); every label carries the marker.
const EXPLAINED = [
	'settings_notifications_route_alerts',
	'settings_insights_digest',
	'settings_insights_query_logging'
];

const messages: Record<'en' | 'zh', Record<string, string>> = { en, zh };
const marker = {
	en: { label: ' (not active yet)', help: 'Not active yet:' },
	zh: { label: '（尚未生效）', help: '尚未生效：' }
};

describe('settings nothing reads yet', () => {
	for (const lang of ['en', 'zh'] as const) {
		it(`say "not active yet" in ${lang}, as Transport's do`, () => {
			const m = messages[lang];
			for (const key of INACTIVE) {
				expect(m[`${key}_label`], key).toMatch(
					new RegExp(`${marker[lang].label.replace(/[()]/g, '\\$&')}$`)
				);
			}
			for (const key of EXPLAINED) {
				expect(m[`${key}_help`], key).toContain(marker[lang].help);
			}
			// The same words as Transport's fields.
			expect(m.settings_transport_utp_label).toContain(marker[lang].label);
			const updates: Record<string, string> = lang === 'en' ? updatesEn : updatesZh;
			expect(updates.settings_updates_adv_notify).toContain(marker[lang].label);
			expect(updates.settings_updates_adv_notify_help).toContain(marker[lang].help);
		});
	}
});
