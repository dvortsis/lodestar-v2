import { untrack } from 'svelte';

/**
 * A search's `tz`: minutes east of UTC (−840 to 840, `crates/api/src/search.rs` `tz_param`) in
 * the zone the page shows dates in (the display time zone setting, else the browser's, §10.12),
 * so `time:` reads the hour the user sees. Read on every request and never tracked, so a
 * daylight-saving change or a newly saved zone applies to the next request. Null (the server's
 * UTC, as before) for a value the API would refuse.
 *
 * An offset holds only until the zone's next daylight-saving change: a zone name would need an
 * API change (docs/decisions/2026-12-12-X-aud-search-tz.md).
 */
export function searchTz(): number | null {
	const at = new Date();
	// Through the formatters' hook (`i18n/locale.svelte.ts`): importing that module here would move
	// it between chunks and cost routes size, as `format/shared.ts` notes. Typed here as `app.d.ts`
	// declares it, since the e2e typecheck reaches this file without `app.d.ts`.
	const zone = untrack(() => (globalThis as { lodestarZone?: () => string }).lodestarZone?.());
	let east = -at.getTimezoneOffset();
	if (zone && zone !== Intl.DateTimeFormat().resolvedOptions().timeZone) {
		try {
			// A saved zone's offset now, from its name: "…, GMT+05:45", or "…, GMT" at UTC.
			const m = /GMT(?:([+-])(\d\d):(\d\d))?$/.exec(
				new Intl.DateTimeFormat('en', { timeZone: zone, timeZoneName: 'longOffset' }).format(at)
			);
			if (m) east = m[1] ? (m[1] == '-' ? -1 : 1) * (+m[2]! * 60 + +m[3]!) : 0;
		} catch {
			// A zone this browser doesn't know (saved elsewhere): dates show in the browser's zone,
			// so the browser's offset stands.
		}
	}
	if (!Number.isInteger(east) || east < -840 || east > 840) return null;
	return east || 0; // UTC itself: 0, never -0
}
