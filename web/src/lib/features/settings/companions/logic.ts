// Companions' words and shapes. Every failure shows a plain sentence per stable code; an unknown
// code gets a generic sentence that never prints the code, the server's text or a request body.
import { ApiError } from '$lib/api/client';
import { m } from '$lib/paraglide/messages.js';
import type { components } from '$lib/api/schema';

export type Companion = components['schemas']['Companion'];
export type InstallOffer = components['schemas']['InstallOffer'];
export type RemovalPlan = components['schemas']['RemovalPlan'];
export type SandboxLevel = NonNullable<Companion['sandbox']>['level'];
export type Detected = components['schemas']['DetectedCompanion'];
export type Template = components['schemas']['CompanionTemplate'];
export type TemplateRequest = components['schemas']['TemplateRequest'];

/** What an install or an update is refused for, in words (the row's `refusal`, or a 409's code). */
const CODES: Record<string, () => string> = {
	native_in_container: m.settings_companions_code_native_in_container,
	unsupported_platform: m.settings_companions_code_unsupported_platform,
	awaiting_pin: m.settings_companions_code_awaiting_pin,
	no_build: m.settings_companions_code_awaiting_pin,
	guided_only: m.settings_companions_code_guided_only,
	already_current: m.settings_companions_code_already_current,
	confirmation_mismatch: m.settings_companions_code_confirmation_mismatch,
	unsandboxed_unconfirmed: m.settings_companions_code_unsandboxed_unconfirmed,
	not_wired: m.settings_companions_code_not_wired,
	busy: m.settings_companions_code_busy,
	not_installed: m.settings_companions_code_not_installed,
	companions_unavailable: m.settings_companions_code_unavailable,
	unknown_companion: m.settings_companions_code_unknown_companion,
	bad_password: m.settings_companions_code_bad_password,
	confirm_required: m.settings_companions_code_confirm_required,
	rate_limited: m.settings_companions_code_rate_limited,
	no_credential: m.settings_companions_code_no_credential,
	bad_value: m.settings_companions_code_bad_value,
	no_target: m.settings_companions_code_no_target,
	handover_later: m.settings_companions_code_handover_later,
	installed: m.settings_companions_code_installed,
	already_added: m.settings_companions_code_already_added,
	generated_pending: m.settings_companions_code_generated_pending,
	not_detected: m.settings_companions_code_not_detected,
	address_refused: m.settings_companions_code_address_refused,
	bad_template_input: m.settings_companions_code_bad_template_input,
	no_template: m.settings_companions_code_no_template,
	companion_unreachable: m.settings_companions_code_unreachable,
	companion_not_ready: m.settings_companions_code_not_ready,
	companion_starting: m.settings_companions_code_starting,
	companion_unauthorized: m.settings_companions_code_unauthorized,
	companion_protocol: m.settings_companions_code_protocol,
	network: m.settings_companions_code_network,
	managed_client_in_use: m.settings_companions_code_managed_client_in_use,
	managed_source_in_use: m.settings_companions_code_managed_source_in_use,
	sink_refused: m.settings_companions_code_sink_refused,
	timed_out: m.settings_companions_code_timed_out
};

/** A plain sentence for a refusal code; a code nobody here knows gets the generic one. */
export function wordsFor(code: string | null | undefined): string {
	const f = code && Object.hasOwn(CODES, code) ? CODES[code] : undefined;
	return (f ?? m.settings_companions_code_other)();
}

/**
 * Whether its traffic follows the crawl interface (the row's `interface`), in words. Null when the
 * row says nothing: no interface set, or a code newer than this UI (never guessed).
 */
const INTERFACE: Record<string, () => string> = {
	follows: m.settings_companions_if_follows,
	cant_follow: m.settings_companions_if_cant_follow,
	not_run_by_lodestar: m.settings_companions_if_not_run_by_lodestar
};
export function interfaceWords(code: string | null | undefined): string | null {
	const f = code && Object.hasOwn(INTERFACE, code) ? INTERFACE[code] : undefined;
	return f ? f() : null;
}

/** Whether a failed request was refused because a companion Lodestar runs is still starting. */
export function isStarting(e: unknown): boolean {
	return e instanceof ApiError && e.code === 'companion_starting';
}

/**
 * Whether an install was refused for want of the sandbox acknowledgement: its offer is fetched
 * again, so the dialog shows the current level and, for none, the checkbox.
 */
export const needsFreshOffer = (e: unknown): boolean =>
	e instanceof ApiError && e.code === 'unsandboxed_unconfirmed';

/**
 * Whether a start that never got well is why (the row's `failure`, or an install's refusal). Its
 * words load with what shows them (`start.ts`).
 */
export const isStart = (code: string): boolean => code.startsWith('start_');

/** What became of an install whose dialog was closed meanwhile: how far a start got included. */
export async function installWords(e: unknown): Promise<string> {
	if (e instanceof ApiError && isStart(e.code)) {
		const { code } = e;
		const words = await import('./start').catch(() => null);
		if (words) return words.startWords(code);
	}
	return failureWords(e);
}

/** A plain sentence for a failed request. Never the error's own text. */
export function failureWords(e: unknown): string {
	return wordsFor(e instanceof ApiError ? e.code : null);
}

export const isHealth = (h: unknown): h is 'unknown' | 'healthy' | 'unhealthy' =>
	h === 'unknown' || h === 'healthy' || h === 'unhealthy';

/** Prowlarr's saved route is SOCKS5: its email, FlareSolverr and indexer-proxy traffic leaves outside it. */
export const prowlarrOnSocks = (items: Companion[]) =>
	items.find((x) => x.id === 'prowlarr')?.egress?.setting?.route === 'socks5';

const UNITS = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB'] as const;
const digitsFor = (unit: number, v: number) => (unit === 0 ? 0 : v < 10 ? 2 : v < 100 ? 1 : 0);
/** Digits for `v`, taken from its rounded value so 9.996 prints `10.0`, not `10.00`. */
function settle(unit: number, v: number): number {
	const d = digitsFor(unit, v);
	return Math.min(d, digitsFor(unit, Number(v.toFixed(d))));
}

/**
 * A download size in IEC units: the same scaling and digits as `src/lib/format`'s `formatBytes`
 * (`settle` and the step-up when rounding reaches 1024 are copied from it), with `—` for a size
 * that isn't a non-negative number. Kept here because importing the shared formatter splits its
 * chunk and adds ≈ 120 B to the routes held at their §10.1 caps (docs/decisions/2026-11-11-CMP-9a.md).
 */
export function bytesText(bytes: number, locale: string): string {
	if (!Number.isFinite(bytes) || bytes < 0) return '\u2014';
	let v = bytes;
	let unit = 0;
	while (unit < UNITS.length - 1 && v >= 1024) {
		v /= 1024;
		unit++;
	}
	let d = settle(unit, v);
	if (unit < UNITS.length - 1 && Number(v.toFixed(d)) >= 1024) {
		v /= 1024;
		unit++;
		d = settle(unit, v);
	}
	const num = new Intl.NumberFormat(locale, { minimumFractionDigits: d, maximumFractionDigits: d });
	return `${num.format(v)}\u00a0${UNITS[unit]}`;
}
