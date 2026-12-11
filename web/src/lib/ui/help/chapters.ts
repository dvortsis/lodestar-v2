// The in-app help topics (§10.14.1): one per screen's guide chapter, bundled so help works offline.
// Text is written under the user-docs skill and mirrors docs/user/. `guide` is the chapter file
// (and section) of the full guide, linked only from /help and only when the build names its repository.
import { m } from '$lib/paraglide/messages.js';
import type { HelpSlug } from './slug';
import type { TermKey } from './terms';

export interface Chapter {
	/** File (and `#section`) under docs/user/ in the project's repository. */
	guide: string;
	title: () => string;
	lead: () => string;
	items: (() => string)[];
	/** A term an item uses, by item index: its "What's this?" follows the item. */
	terms?: Partial<Record<number, TermKey>>;
	note?: () => string;
}

export const CHAPTERS: Record<HelpSlug, Chapter> = {
	'getting-started': {
		guide: '01-before-you-start.md',
		title: () => m.help_ch_getting_started_title(),
		lead: () => m.help_ch_getting_started_lead(),
		items: [
			() => m.help_ch_getting_started_1(),
			() => m.help_ch_getting_started_2(),
			() => m.help_ch_getting_started_3()
		]
	},
	search: {
		guide: '05-use-lodestar.md#51-search-and-filter',
		title: () => m.help_ch_search_title(),
		lead: () => m.help_ch_search_lead(),
		items: [() => m.help_ch_search_1(), () => m.help_ch_search_2(), () => m.help_ch_search_3()],
		terms: { 1: 'estimate', 2: 'junk' }
	},
	torrent: {
		guide: '05-use-lodestar.md#52-inspect-a-torrent',
		title: () => m.help_ch_torrent_title(),
		lead: () => m.help_ch_torrent_lead(),
		items: [() => m.help_ch_torrent_1(), () => m.help_ch_torrent_2(), () => m.help_ch_torrent_3()],
		terms: { 2: 'seeders' }
	},
	discover: {
		guide: '05-use-lodestar.md#53-browse-discover-and-insights',
		title: () => m.help_ch_discover_title(),
		lead: () => m.help_ch_discover_lead(),
		items: [() => m.help_ch_discover_1(), () => m.help_ch_discover_2()],
		terms: { 0: 'discovered', 1: 'backfill' }
	},
	insights: {
		guide: '05-use-lodestar.md#53-browse-discover-and-insights',
		title: () => m.help_ch_insights_title(),
		lead: () => m.help_ch_insights_lead(),
		items: [
			() => m.help_ch_insights_1(),
			() => m.help_ch_insights_2(),
			() => m.help_ch_insights_3()
		]
	},
	alerts: {
		guide: '05-use-lodestar.md#51-search-and-filter',
		title: () => m.help_ch_alerts_title(),
		lead: () => m.help_ch_alerts_lead(),
		items: [() => m.help_ch_alerts_1(), () => m.help_ch_alerts_2(), () => m.help_ch_alerts_3()],
		terms: { 0: 'alert' },
		note: () => m.help_ch_alerts_note()
	},
	compare: {
		guide: '05-use-lodestar.md#52-inspect-a-torrent',
		title: () => m.help_ch_compare_title(),
		lead: () => m.help_ch_compare_lead(),
		items: [() => m.help_ch_compare_1(), () => m.help_ch_compare_2()],
		terms: { 0: 'version_group', 1: 'clone' }
	},
	logs: {
		guide: '03-keep-lodestar-safe.md#34-keep-logs-private',
		title: () => m.help_ch_logs_title(),
		lead: () => m.help_ch_logs_lead(),
		items: [() => m.help_ch_logs_1(), () => m.help_ch_logs_2(), () => m.help_ch_logs_3()]
	},
	settings: {
		guide: '03-keep-lodestar-safe.md',
		title: () => m.help_ch_settings_title(),
		lead: () => m.help_ch_settings_lead(),
		items: [
			() => m.help_ch_settings_1(),
			() => m.help_ch_settings_2(),
			() => m.help_ch_settings_3()
		],
		terms: { 2: 'update_fix' }
	},
	safety: {
		guide: '03-keep-lodestar-safe.md',
		title: () => m.help_ch_safety_title(),
		lead: () => m.help_ch_safety_lead(),
		items: [
			() => m.help_ch_safety_1(),
			() => m.help_ch_safety_2(),
			() => m.help_ch_safety_3(),
			() => m.help_ch_safety_4()
		]
	},
	connect: {
		guide: '07-connect-other-apps.md',
		title: () => m.help_ch_connect_title(),
		lead: () => m.help_ch_connect_lead(),
		items: [() => m.help_ch_connect_1(), () => m.help_ch_connect_2()],
		terms: { 0: 'torznab_key' }
	},
	companions: {
		guide: '08-add-companions.md',
		title: () => m.help_ch_companions_title(),
		lead: () => m.help_ch_companions_lead(),
		items: [() => m.help_ch_companions_1(), () => m.help_ch_companions_2()]
	},
	problem: {
		guide: '06-troubleshooting.md',
		title: () => m.help_ch_problem_title(),
		lead: () => m.help_ch_problem_lead(),
		items: [
			() => m.help_ch_problem_1(),
			() => m.help_ch_problem_2(),
			() => m.help_ch_problem_3(),
			() => m.help_ch_problem_4(),
			() => m.help_ch_problem_5()
		]
	}
};

/** The order topics are listed in on /help: getting started first, "Something's wrong" last. */
export const CHAPTER_ORDER = [
	'getting-started',
	'search',
	'torrent',
	'discover',
	'insights',
	'alerts',
	'compare',
	'logs',
	'settings',
	'safety',
	'connect',
	'companions',
	'problem'
] as const satisfies readonly HelpSlug[];
