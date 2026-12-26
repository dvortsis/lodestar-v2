// How far a companion's start got, in words: for the row, the install dialog, Sources' setup and the
// wizard. Each loads it only once a start has failed, so none of them carries it.
import { m } from '$lib/paraglide/messages.js';

const START: Record<string, () => string> = {
	start_no_answer: m.settings_companions_code_start_no_answer,
	start_ended: m.settings_companions_code_start_ended,
	start_not_made: m.settings_companions_code_start_not_made,
	start_port_taken: m.settings_companions_code_start_port_taken,
	start_noexec: m.settings_companions_code_start_noexec,
	start_noexec_unknown: m.settings_companions_code_start_noexec_unknown
};

/** A code newer than this UI gets the plainest of the three, which claims least. */
export const startWords = (code: string): string =>
	(Object.hasOwn(START, code) ? START[code]! : m.settings_companions_code_start_no_answer)();
