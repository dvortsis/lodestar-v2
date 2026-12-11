// The terms a help topic's "What's this?" explains (§10.14.1). Keys are the glossary's
// (docs/ui-glossary.md), and the text is its own message, written for the §10.0 reader, not copied
// from the glossary. Only terms a topic uses belong here: this module is in the popover's lazy chunk.
// /help also lists the terms no topic uses, from `index-terms.ts`, which only HelpIndex imports.
import { m } from '$lib/paraglide/messages.js';

export const TERMS = {
	junk: { label: () => m.help_term_junk_label(), text: () => m.help_term_junk() },
	backfill: { label: () => m.help_term_backfill_label(), text: () => m.help_term_backfill() },
	clone: { label: () => m.help_term_clone_label(), text: () => m.help_term_clone() },
	version_group: {
		label: () => m.help_term_version_group_label(),
		text: () => m.help_term_version_group()
	},
	estimate: { label: () => m.help_term_estimate_label(), text: () => m.help_term_estimate() },
	seeders: { label: () => m.help_term_seeders_label(), text: () => m.help_term_seeders() },
	discovered: { label: () => m.help_term_discovered_label(), text: () => m.help_term_discovered() },
	alert: { label: () => m.help_term_alert_label(), text: () => m.help_term_alert() },
	update_fix: { label: () => m.help_term_update_fix_label(), text: () => m.help_term_update_fix() },
	torznab_key: {
		label: () => m.help_term_torznab_key_label(),
		text: () => m.help_term_torznab_key()
	}
} satisfies Record<string, Term>;

export interface Term {
	label: () => string;
	text: () => string;
}
export type TermKey = keyof typeof TERMS;
export const TERM_KEYS = Object.keys(TERMS) as TermKey[];
