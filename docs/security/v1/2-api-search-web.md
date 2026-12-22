# 1.0 security review 2: the API, auth, sessions and setup, outputs, the query language and search, and the web UI

The method is [`README.md`](README.md). Blocking and important findings are held (§5): this page names only their id, severity, surface and status. Their detail is with the runner. Polish findings are written in full.

## 1. Head
- **Commit reviewed:** `5c6d77134b16206793c53934a63479c52640de8a` (`main`).
- **Date:** 2026-12-13 (UTC). The branch was made from `main` at that commit and the head was pinned at about 16:25Z, before any code was read. Every finding refers to it.
- **Slice:** M8-SEC-2.

## 2. Threat model
- **Assets:**
  - the admin account and its password;
  - sessions and their cookies;
  - API keys and feed tokens (Torznab, RSS);
  - the setup token and first-run setup;
  - the admin-password confirmation on safety-weakening and destructive changes (§20.11);
  - the user's data: the index, search history and recent searches, saved searches, collections and settings;
  - the secrets settings hold (source and integration credentials);
  - what the child-safety core and the filter hide: no hidden, quarantined, dropped or Adult-gated item may show through an output;
  - the host's availability: CPU, memory, threads and file descriptors, against denial of service.
- **Attackers:**
  - a client on the LAN with no login;
  - a LAN client with a session but without the admin password;
  - the holder of a feed token or a scoped API key;
  - a hostile web page in the user's browser: CSRF, DNS rebinding, cross-origin reads, clickjacking, open redirects;
  - a torrent publisher on the DHT, whose names, file lists and metadata reach the index, the outputs and the UI: stored XSS, CSV, XML and feed injection, and very large or pathological text;
  - a misconfigured or hostile reverse proxy, and forwarded headers;
  - another user of the same browser profile.
- **Entry points:**
  - **The HTTP stack:** `crates/lodestar/src/{http.rs,web.rs,web_build.rs,services.rs}` (the listener, routing, static serving, headers and CSP).
  - **Auth:** `crates/api/src/auth.rs` and `auth/` (guard, sessions, limits, proxy auth), `keys.rs`, `extract.rs`, `error.rs`, setup and password change, `settings.rs` and `settings/`, `system.rs`, `updates.rs`, `user_items.rs`, `saved.rs`, `collections.rs`.
  - **Outputs:** Torznab (`torznab.rs`, `torznab/`), the saved-search RSS feed (`alerts.rs` with `crates/integrations/src/notify/rss.rs`), export (`export.rs`), the Insights CSV (`insights/csv.rs`), the SSE stream (`events.rs`), live search (`search_live.rs`), webhooks (`webhooks.rs`), the digest preview (`digest.rs`), compare.
  - **The query language and search:** `crates/search` (the tokenizer, `query.rs`, `compile.rs`, `natural.rs`, `regex.rs`, `regex_verify.rs`, `prefix.rs`, `cursor.rs`, `count.rs`, `sorted.rs`, `collapse.rs`, `lease.rs`, `cache.rs`, `facets.rs`, `suggest/`, `files.rs`, `percolate.rs`, `doc.rs`), `crates/release-parser`, and the API's `search.rs`, `facets.rs`, `suggest.rs`, `discover.rs`, `compare.rs`, `upload.rs`.
  - **The web UI:** `web/src` (rendering of untrusted names and metadata, links built from data, client storage, routing after sign-in, workers).
- **Trust boundaries:**
  - a network client → the listener → the auth guard → handlers;
  - a feed token or API key → the scoped read routes;
  - a browser origin → state-changing routes (same-origin JSON, `SameSite=Strict`, Origin against Host);
  - a reverse proxy → forwarded addresses and the user header;
  - torrent-supplied text → the tokenizer and the index → HTML, XML, CSV and JSON outputs;
  - a query string → the parser and compiler → the index, within its cost budgets.

## 3. What was checked
- **Hand reads.** Five fresh Opus reviewers each read one part of the surface. Each was given the code and the spec sections (architecture §8, §9, §10, §12, §18.6 and §20.9 and §20.11 where they touch outputs and the password gate, the decisions they cite, and this folder's README), not anyone's view of the code:
  1. auth, sessions, CSRF, setup and the setup token, password changes, API keys and feed tokens, rate limits, proxy auth, settings, and the HTTP server stack;
  2. the outputs: Torznab, RSS, export, the Insights CSV, SSE, live search, webhooks, the digest and compare, for what each leaks and how each authenticates;
  3. the query path's cost and bounds: the parser and compiler, regex and trigram prefilters, prefixes, leases, cursors, counts, facets, suggestions, percolation, and every route that runs a search;
  4. the parsers of untrusted text on this side: the tokenizer, the release-name parser, Torznab's query parameters, uploads and the request extractors;
  5. the web UI and its headers: the CSP and other headers, rendering of untrusted data, links, client storage, the service worker, open redirects and downloads.

  This session then checked every blocking and important finding against the code itself, and sent each one's detail to the runner to check against the findings it already holds.
- **Checks at each entry point:** bounds on sizes, counts, depth and time; panics and allocations reachable from untrusted input; authentication and same-origin checks on every route, including errors and fallbacks; secrets in responses, logs and client storage; escaping for each output format; and that every read path applies the same visibility as search.
- **Probes.** Claims were checked with throwaway code in the session's scratch folder, never committed or pushed. Timings were taken on a loaded 4-core container, so they're indicative.
- **`/security-review`:** it ran as the supplementary pass, by a fresh Opus reviewer. The reviewer used a local scratch repository that was never pushed: its diff added the surface's code to an empty base (464 files, about 120,100 lines). The skill's own command diffs the session's working directory against `origin/HEAD`, so it couldn't be pointed at the scratch repository. The reviewer followed its method by hand instead: a diff-focused read for exploitable flaws, then a filter that drops anything below high confidence.
  - **Result:** no finding at high confidence.
  - **Below the filter:** it noted one item. That item is an existing held finding, so it got no new id.
- **Earlier fixes re-checked at this head.** The code-review fixes on this surface are present: SEARCH-02 (`sig:` key part in the browse cache), SEARCH-03 (row faults passed by), SEARCH-04 (`TOKENIZER_VERSION` 2, composed before classifying), SEARCH-05 (the search gate and budget), SEARCH-06 (replay reads first), SEARCH-07 (the free-space check), SEARCH-08 (provenance fields in `docs/query-language.md`), APIFEAT-03 (the Serve counters) and APIFEAT-06 (stream replacement and the send deadline). Three code-review findings still hold at this head; see §4.
- **Tests re-run at the head:** `cargo test -p lodestar-search -p lodestar-release-parser -p lodestar-api` gave 1,599 passed, 0 failed, 4 ignored. That covers the re-checked fixes' tests, such as `payload_sig`, `index`, `rebuild`, `tokenizer_props`, `doc_examples`, `events` and `insights`, and the routes this review read.
- **Fuzzing.** The surface's four fuzz targets ran in this session's own container from 16:38:15Z to 17:38:22Z, at the same time, one process each. None crashed.

  | Target | Run time | Executions | Final corpus | Peak memory | Result |
  |---|---|---|---|---|---|
  | `query` | 3,603 s | 441,607 | 2,659 units | 1,158 MB | no crash |
  | `regex_plan` | 3,601 s | 448,086 | 3,082 units | 928 MB | no crash |
  | `tokenizer` | 3,601 s | 5,758,029 | 2,328 units | 517 MB | no crash |
  | `release` | 3,601 s | 5,962,697 | 6,023 units | 613 MB | no crash |

  - **Build:** `cargo +nightly fuzz build --target x86_64-unknown-linux-gnu <target>` (cargo-fuzz 0.13.2), from code identical to the pinned head.
  - **Run:** `-rss_limit_mb=2048 -timeout=10`, seeded from `fuzz/seeds/<target>` where a seed folder exists (`release` has none). The corpora and artifacts stayed in scratch only.
  - **AddressSanitizer:** its one-definition-rule check was turned off (`ASAN_OPTIONS=detect_odr_violation=0`), as in M8-SEC-4, because it stops at startup on `libsqlite3-sys`'s duplicated symbols.
  - The Torznab and RSS fuzz targets parse what sources send, which is M8-SEC-3's surface.
- **No code, test or workflow was changed.**

## 4. Findings

The Surface column names the part of this review's surface a finding is in.

| Id | Severity | Status | Surface | Summary |
|---|---|---|---|---|
| S2-01 | blocking | fixed on main, held | search, indexing | held until a release with the fix (§5) |
| S2-02 | blocking | fixed on main, held | HTTP server | held until a release with the fix (§5) |
| S2-03 | blocking | fixed on main, held | search API | held until a release with the fix (§5) |
| S2-04 | important | fixed on main, held | outputs (export) | held until a release with the fix (§5) |
| S2-05 | important | fixed on main, held | outputs (RSS) | held until a release with the fix (§5) |
| S2-06 | important | fixed on main, held | API headers | held until a release with the fix (§5) |
| S2-07 | important | fixed on main, held | auth, rate limits | held until a release with the fix (§5) |
| S2-08 | important | fixed on main, held | auth, rate limits | held until a release with the fix (§5) |
| S2-09 | important | fixed on main, held | search API (export) | held until a release with the fix (§5) |
| S2-10 | important | fixed on main, held | query language | held until a release with the fix (§5) |
| S2-11 | important | fixed on main, held | filter engine (M8-SEC-4) | held until a release with the fix (§5) |
| S2-20 | important | fixed on main, held | auth (proxy) | held until a release with the fix (§5) |
| S2-12 | polish | backlog | outputs (Insights CSV) | **Insights CSV header names don't go through the cell writer.** `render` in `crates/api/src/insights/csv.rs` joins the column names as they are, and extra columns come from row keys. Today every dynamic key is a server code (the loss-reason maps), so nothing is reachable. A later panel keyed by data would inherit it. **Fix:** write header names through `csv_cell` too. |
| S2-13 | polish | backlog | outputs (SSE) | **The `torrents` event's `added` count includes torrents search won't show.** `take` in `crates/api/src/events.rs` subtracts Adult arrivals while Adult is hidden, but counts filter-hidden and unverified arrivals, so the "N new" figure can be more than a search then finds. Only session holders see it, and quarantined and dropped torrents are never indexed, so they aren't counted. It's the count-side sibling of S4-25. **Fix:** count only arrivals that pass the default search visibility. |
| S2-14 | polish | backlog | API headers | **`X-Content-Type-Options: nosniff` is missing on some responses:** the API's JSON and error envelopes (`crates/api/src/error.rs`), `/metrics` and `/healthz` (`crates/lodestar/src/http.rs`), and the settings export (`crates/api/src/settings.rs`). None is a type a browser would run, and the settings export is an attachment, so there's no way to exploit it. **Fix:** set `nosniff` on every response from one layer. |
| S2-15 | polish | backlog | outputs (Torznab) | **Torznab's XML has no sandbox CSP.** The saved-search RSS feed is sent with `Content-Security-Policy: default-src 'none'; sandbox`, Torznab's XML (`crates/api/src/torznab.rs`) isn't. Its escaping is sound (`torznab/xml.rs`), so nothing is reachable. **Fix:** send the same policy on Torznab's responses. |
| S2-16 | polish | backlog | web UI headers | **No `Cross-Origin-Opener-Policy` and no `X-Frame-Options` on the UI's HTML.** The CSP's `frame-ancestors 'none'` covers framing in current browsers. Without COOP, a page that opened the app keeps a handle to its window and could navigate that tab elsewhere. **Fix:** `Cross-Origin-Opener-Policy: same-origin` and `X-Frame-Options: DENY` on HTML. |
| S2-17 | polish | backlog | web UI storage | **Recent searches outlive a session that ends without signing out.** `lodestar.search.recent` in `localStorage` (`web/src/lib/features/search/assist/recent.ts`) is cleared on sign-out and by **Clear**, but not when a session expires, and proxy-auth users have no sign-out. Keeping recents is in the spec (§10.4). **Fix:** clear them when the app finds its session gone, and say in Settings where they're kept. |
| S2-18 | polish | backlog | API | **`parse_hash` accepts a non-canonical hash.** `u8::from_str_radix` in `crates/api/src/torrents.rs` accepts a leading `+`, so a 40-character `+a+b…` parses as `0a0b…`. It always maps to a valid hash, and `open_cursor` already guards against the same quirk. Every by-hash route uses it. **Fix:** check that every character is a hex digit first. |
| S2-19 | polish | backlog | API | **`PurgeRequest` derives `Debug` with the password in it.** `crates/api/src/dto/jobs.rs`, used by `POST /sources/{id}/purge`. Every other request that carries a password redacts it in `Debug` (`ConfirmRequest`, `ProxyUpdate`, `CreateKeyRequest`, `RollbackRequest`, `WorkerPurgeRequest` and the rest). Nothing logs it today. **Fix:** the same redacting `Debug` as the others. |

**Code-review findings still present at this head** (no new id): APISEC-01 (important, API keys) and APIFEAT-05 (important, collections), both for `X-crfix-api-keys`, which hasn't merged; and APIFEAT-04 (important, digest), whose sending moved to `X-notify-dispatch`, which hasn't merged. Their detail is with the runner.

**Existing held findings seen again** were sent to the runner and got no new id. APISEC-02 (important, API and auth) was seen again; the notes are with the runner.

**Suggested fix grouping**, by component, for the runner's `X-*` slices:
1. `crates/search`: S2-01 and S2-10.
2. `crates/filter`: S2-11.
3. `crates/api` search routes: S2-03 and S2-09.
4. `crates/lodestar` and `crates/api`: S2-02 and S2-06.
5. `crates/api` auth: S2-07, S2-08 and S2-20.
6. Outputs (`crates/api` and `crates/integrations`): S2-04 and S2-05.

Polish S2-12 to S2-19 can ride with the group whose files they touch, or go to the backlog.

**Found and dropped as already recorded:** two polish candidates are S4-28: `/search` re-checks stored rows for Adult only, not the hidden flag, and the saved-search RSS feed follows **Show adult content** rather than a setting of its own.

## 5. Cross-surface notes
- **S2-11** belongs to M8-SEC-4 (the filter engine).
- **S2-05** also belongs to M8-SEC-7.
- **S2-13** also touches M8-SEC-4 (reads): it's the count-side sibling of S4-25.
