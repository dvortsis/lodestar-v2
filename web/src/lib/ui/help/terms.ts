// The terms `TermHelp` explains (§10.14.1). Keys are the glossary's (docs/ui-glossary.md), and the
// text is its own message, written for the §10.0 reader, not copied from the glossary.
import { m } from '$lib/paraglide/messages.js';

export const TERMS = {
	junk: { label: () => m.help_term_junk_label(), text: () => m.help_term_junk() },
	unverified: { label: () => m.help_term_unverified_label(), text: () => m.help_term_unverified() },
	backfill: { label: () => m.help_term_backfill_label(), text: () => m.help_term_backfill() },
	trackers_reporting: {
		label: () => m.help_term_trackers_reporting_label(),
		text: () => m.help_term_trackers_reporting()
	},
	composition: {
		label: () => m.help_term_composition_label(),
		text: () => m.help_term_composition()
	},
	clone: { label: () => m.help_term_clone_label(), text: () => m.help_term_clone() },
	version_group: {
		label: () => m.help_term_version_group_label(),
		text: () => m.help_term_version_group()
	},
	estimate: { label: () => m.help_term_estimate_label(), text: () => m.help_term_estimate() },
	dht_estimate: {
		label: () => m.help_term_dht_estimate_label(),
		text: () => m.help_term_dht_estimate()
	},
	size_binary: {
		label: () => m.help_term_size_binary_label(),
		text: () => m.help_term_size_binary()
	},
	seeders: { label: () => m.help_term_seeders_label(), text: () => m.help_term_seeders() },
	never_scraped: {
		label: () => m.help_term_never_scraped_label(),
		text: () => m.help_term_never_scraped()
	},
	hidden_by_filters: {
		label: () => m.help_term_hidden_by_filters_label(),
		text: () => m.help_term_hidden_by_filters()
	},
	searchable: { label: () => m.help_term_searchable_label(), text: () => m.help_term_searchable() },
	discovered: { label: () => m.help_term_discovered_label(), text: () => m.help_term_discovered() },
	alert: { label: () => m.help_term_alert_label(), text: () => m.help_term_alert() },
	resolved_title: {
		label: () => m.help_term_resolved_title_label(),
		text: () => m.help_term_resolved_title()
	}
} satisfies Record<string, { label: () => string; text: () => string }>;

export type TermKey = keyof typeof TERMS;
export const TERM_KEYS = Object.keys(TERMS) as TermKey[];
