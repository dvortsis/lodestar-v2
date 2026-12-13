# X-aud-search-tz decisions

Audit finding F-023 (`2026-12-12-runner-records-r50.md`): every search request sent `tz: null`, so the server read `time:` in UTC while the page shows dates in the user's zone. Web only: no API change.

## 1. Which requests carry `tz`, and what the server does with it
- **Requests:** `POST /search` (the results store's pages, and the live banner's fallback probe), `POST /facets`, `POST /search/live` (the live count's registration) and `POST /search/hidden` (the toolbar's "N hidden", which sent no `tz` at all). All four now send it, from one helper, `web/src/lib/features/search/query/zone.ts` `searchTz()`.
- **What it changes on the server:** only `time:` (time of day, `TimeOfDay` in `crates/search/src/compile.rs`) reads the offset. A cursor page and `/facets` with a `lease` use the offset the lease was made with, so a later page always matches its first. Calendar days (`discovered:2026-01-01`, "that UTC day" in `crates/search/src/query.rs`) are fixed at parse time with no `tz`, and the filter strip labels them in UTC (`query/clauses.ts`), so they stay UTC days. Making them the user's days would need the parser to take a zone: an API change and a core slice.
- **Not changed (outside this slice's paths):** `state/search.svelte.ts` `setAst` still posts `/search` with `tz: null`, but it reads only the canonical text from the answer, which `tz` doesn't change. The detail drawer's `GET /search` (one torrent by hash) and Block this's (what a filter rule would match) have no `time:`.

## 2. The offset is the zone the page shows dates in
- **The brief said the browser's offset;** the page shows dates in the display time zone setting (§10.12, `displayTimeZone()`), which is the browser's zone on Automatic (the default) but can be any saved zone. `searchTz()` sends that zone's offset: on Automatic, `-new Date().getTimezoneOffset()`; for a saved zone, the offset `Intl` reports for it now (`timeZoneName: 'longOffset'`). It reads the zone through the formatters' `globalThis.lodestarZone` hook rather than importing `i18n/locale.svelte.ts`, for the reason `format/shared.ts` gives. A saved zone this browser doesn't know falls back to the browser's offset, as the date formatters fall back to the browser's zone. So `time:22:00..02:00` means the hours the rows and tooltips show, whichever zone that is.
- **Read at request time, never at module load and never tracked:** a daylight-saving change during a session, or a new zone saved in Settings, applies to the next request. A page already shown keeps the offset it was asked with (its lease does too). The read is untracked so a zone change doesn't re-run the effects that load results, facets or the live count.
- **Null for anything the API would refuse** (outside −840 to 840, or not a whole minute): the server then reads UTC, as before, rather than failing the search with `bad_tz`. UTC itself sends 0, never −0.

## 3. A zone name is out of scope
- An offset is right until the zone's next daylight-saving change: a `time:` clause over a range that crosses one (the results span months) reads every torrent in the offset of today. A zone name (an IANA `tz`) would fix that, but the API takes only minutes (`crates/api/src/dto/search.rs`), so it needs an API change and a core slice.

## 4. Runner grant (the builder as acting runner, 2026-12-13T01:05Z, §2.26)
- **The display time zone's offset, not only the browser's:** approved as §2 has it (Automatic sends the browser's offset; a saved zone, its offset through `Intl`; an unknown zone falls back to the browser's, as the date formatters do). The slice's title says so: "Search sends the display time zone's offset, so time-of-day filters match what the page shows".
- **Day filters stay UTC days:** the server fixes them at parse time and the filter strip labels them in UTC (§1), so this slice changes `time:` only. Calendar days in the user's zone need the parser to take a zone; the builder records that as a core follow-up.
- **Size limits** (`web/.size-limit.mjs` joins this slice's owns for these four entries only, each raised to its `npm run size:ci` measurement and no more, within the grant):

  | Entry | Limit before | Measured and new limit | Raise | Granted up to |
  |---|---|---|---|---|
  | Search results (lazy) | 45,590 B | 45,819 B | +229 B | +230 B |
  | Results toolbar (lazy) | 5,808 B | 5,814 B | +6 B | +6 B |
  | Facet rail (lazy) | 20,848 B | 20,858 B | +10 B | +10 B |
  | Search index-state banners (on demand) | 4,637 B | 4,639 B | +2 B | +2 B |

## Tests
- `query/zone.test.ts`: positive, negative, part-hour, zero (never −0) and edge offsets on Automatic; a new offset read on every call; a saved zone's offset over the browser's, with New York's winter and summer offsets; a saved zone at UTC; an unknown saved zone falling back to the browser's offset; out-of-range, fractional and NaN offsets sending null.
- `results/results.test.ts`, `facets/facets.test.ts`, `live/live.svelte.test.ts` and `toolbar/ResultsToolbar.test.ts`: with a mocked browser offset east of UTC, west of UTC and at UTC, each request sends it as `tz` (the results' first and next pages; the live registration and the probe), and the results and facets stores send a changed offset with the next request. Each fails on `main`'s code.
