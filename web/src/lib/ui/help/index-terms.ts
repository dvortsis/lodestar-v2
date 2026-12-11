// The terms /help lists that no help topic uses (§10.14.1), so they have no "What's this?". Only
// HelpIndex imports this module, which keeps their text out of the popover's lazy chunk. A term a
// topic starts to use moves to `terms.ts`.
import { m } from '$lib/paraglide/messages.js';
import type { Term } from './terms';

export const INDEX_TERMS = {
	unverified: { label: () => m.help_term_unverified_label(), text: () => m.help_term_unverified() },
	trackers_reporting: {
		label: () => m.help_term_trackers_reporting_label(),
		text: () => m.help_term_trackers_reporting()
	},
	composition: {
		label: () => m.help_term_composition_label(),
		text: () => m.help_term_composition()
	},
	dht_estimate: {
		label: () => m.help_term_dht_estimate_label(),
		text: () => m.help_term_dht_estimate()
	},
	size_binary: {
		label: () => m.help_term_size_binary_label(),
		text: () => m.help_term_size_binary()
	},
	never_scraped: {
		label: () => m.help_term_never_scraped_label(),
		text: () => m.help_term_never_scraped()
	},
	hidden_by_filters: {
		label: () => m.help_term_hidden_by_filters_label(),
		text: () => m.help_term_hidden_by_filters()
	},
	searchable: { label: () => m.help_term_searchable_label(), text: () => m.help_term_searchable() },
	resolved_title: {
		label: () => m.help_term_resolved_title_label(),
		text: () => m.help_term_resolved_title()
	}
} satisfies Record<string, Term>;
