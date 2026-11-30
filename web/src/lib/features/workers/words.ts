// A refused or failed request in plain words (§10.14: what happened, then what to do). The server's
// own sentence is used where there's no message of ours; it never carries a secret.
import { ApiError } from '$lib/api/client';
import { m } from '$lib/paraglide/messages.js';

export function failureWords(e: unknown, name: string): string {
	if (!(e instanceof ApiError) || e.status === 0) return m.workers_error_network();
	switch (e.code) {
		case 'workers_off':
			return m.workers_error_off();
		case 'unknown_worker':
			return m.workers_error_unknown();
		case 'worker_offline':
			return m.workers_error_offline({ name });
		case 'worker_quarantined':
			return m.workers_error_quarantined({ name });
		case 'too_many_workers':
			return m.workers_error_too_many();
	}
	return e.message
		? m.workers_error_reason({ reason: e.message })
		: m.workers_error_code({ code: e.code });
}

/** A password the server refused or asked for, as the field's error; `null` for anything else. */
export function passwordWords(e: unknown): string | null {
	if (!(e instanceof ApiError)) return null;
	if (e.code === 'bad_password') return m.workers_password_wrong();
	if (e.code === 'confirm_required') return m.workers_password_needed();
	if (e.code === 'rate_limited') return m.workers_password_rate_limited();
	return null;
}
