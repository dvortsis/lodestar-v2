// SRC-06: what a running source's own polls report, worded for its row. Only `HealthNote.svelte`
// imports this, so the Sources dialogs, which share `sources.ts`, don't carry it.
import { m } from '$lib/paraglide/messages.js';

const FAILURES: Record<string, () => string> = {
	http_status: m.sources_failure_http_status,
	blocked: m.sources_failure_blocked,
	transport: m.sources_failure_transport,
	egress: m.sources_failure_egress,
	setup: m.sources_failure_setup,
	no_items: m.sources_failure_no_items,
	not_a_feed: m.sources_failure_not_a_feed,
	api_error: m.sources_failure_api_error,
	state_unsaved: m.sources_failure_state_unsaved
};

/** Why a source's last poll gave nothing, worded; null for none or a code this build doesn't know. */
export function failureText(code: string | null): string | null {
	const word = code !== null && Object.hasOwn(FAILURES, code) ? FAILURES[code] : undefined;
	return word ? word() : null;
}
