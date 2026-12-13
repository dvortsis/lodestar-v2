# X-aud-search-tz (builder brief, 2026-12-12)

**Slice:** X-aud-search-tz (read its `runner/slices.yaml` entry on main and audit finding F-023 via `docs/decisions/2026-12-12-runner-records-r50.md`). Web, Opus worker. Fresh Opus review.
**Branch:** `slice/X-aud-search-tz` from current `main`.
**PR title (exact):** `X-aud-search-tz: Search sends the browser's UTC offset, so time and day filters match what the page shows`
**Owns:** as the slices.yaml entry (`web/src/lib/features/search/**`, `web/src/lib/api/client.test.ts`, `docs/decisions/2026-12-12-X-aud-search-tz.md`). The slice already has its entry in `runner/slices.yaml`: don't add one. Stop and ask for anything outside.

## Problem
Results, facets and live search send `tz: null`, so the server reads time and day filters in UTC while the page shows dates in the user's zone. The API's `tz` is minutes east of UTC (-840 to 840; `crates/api/src/dto/search.rs`), so send `-new Date().getTimezoneOffset()`, read at request time (not cached at module load, so a DST change mid-session is right for new requests). A DST-correct zone name would need an API change and is out of scope; record that.

## Do
1. Step 0: find every request that carries `tz` (results, facets, live, counts, saved-search or alert previews if they share the builder) and confirm the server reads it for time and day filters.
2. Send the offset everywhere the search request is built, in one place if the code allows.
3. Tests: vitest cases with a mocked offset (positive, negative, zero) that fail on main; no fixed sleeps, deadline waits of at least 10 s.
4. Web set: npm run check, npx vitest run, npm run build, npm run size:ci (a raise needs the builder first: stop and report with measurements), Playwright for any touched e2e spec.

## Runner grant and decisions (builder as acting runner, 2026-12-13T01:05Z, §2.26)
- **Send the display time zone's offset**, not only the browser's: the page shows dates in the display zone setting (§10.12), so the filter must use the same zone. Keep the committed version (Automatic = browser offset; a saved zone through Intl; an unknown zone falls back as the date formatters do).
- **Size grant:** `web/.size-limit.mjs` joins this slice's owns for these entries only, each raised to the measured size and no more, with a comment naming the slice: Search results (lazy) up to +230 B; Results toolbar (lazy) up to +6 B over its limit; Facet rail (lazy) up to +10 B; Search index-state banners up to +2 B.
- **Title:** `X-aud-search-tz: Search sends the display time zone's offset, so time-of-day filters match what the page shows` (update the slices.yaml entry's title to match).
- **Day filters** stay UTC days (the server fixes them at parse); the decisions file says so. The builder records a core follow-up for calendar days in the user's zone.
