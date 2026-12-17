# Runner records r62 decisions

Covers #1510 to #1519: X-cr-latency-regimes, the G-import-10M run sheet, its R3 and R3b results, X-sec-S6-18, the first part of X-sec-S6-18b, and the two search slices that R3b led to.

## Slices
- **X-cr-latency-regimes (#1511):** the crawler gate reads discovery to searchable by backlog regime (`docs/owner-decisions.md` §2.115). Its calls are in its decisions file; the flags and the call below are the runner's.
- **G-import-10M (#1512, the run sheet; #1514, R3's results; #1515, the R3b driver; #1516, R3b's results): not passed yet, on search alone.**
  - **R3 passes import, size, memory, cold start, restore and removal** on testerbox's SATA SSD: 3,129/s end to end, 893.7 B a torrent, 413 MB idle, removal 50 of 50.
  - **Three search rows were over their lines in R3:** keyword p95 at 1 and 4 clients (30 ms line) and file-clause p95 at 4 clients (150 ms line).
  - **R3b classified them** by a rule written down before the run (the run sheet, "The rule"). Keyword at 1 client is bound by disk; keyword and the file clause at 4 clients are bound by CPU, with the machine 94 % busy, 97.5 % of it the server, and no iowait.
  - **The gate stays open** for a re-measure (R3c) after the search slices below. R3 stays the gate's record for every other row.
- **X-sec-S6-18 (#1513):** S6-18 (important); surface: the companion manager (M8-SEC-6). Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5).
- **X-sec-S6-18b (#1517 and a second PR):** the S6-18 follow-up (important); surface: the integrations, their settings, API and screen (M8-SEC-6). Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). S6-18 is published as fixed only once both PRs land. Its entry blocks G-v1-security.
- **X-search-load-10m (#1518):** each file clause's join is built once a query and kept across requests in a budgeted cache, with a direct lookup when the set is small. At 1M, file p95 at 4 clients fell from about 300 ms to under 90 ms in the slice's own measure. Its decisions file records its figures, including one ungated 1M row about 15 % slower and the "first seen" row (every cache empty) still over the line at 4 clients.
- **X-search-load-10m-b (#1519):** the four polish items from #1518's review: a full cache entry evicts its least recently used segment, and nested passes over one query share its joins.
- **R3c is posted to testerbox** at main 102d70e8, with R3b's driver and rule. It decides `keyword_4` and `file_4`.

## §2.19 flags (refinements of owner decisions; the runner flags them to the owner)
- **#1511:**
  - the crawler gate requires both the backlog's size and its oldest wait as series;
  - the 98 % coverage of rule 4.2 applies to each regime on its own, so a run whose backlog regime is thin on samples through heavy queue drops reads `not_measured`, and the gate fails.
- **#1513 and X-sec-S6-18b:** their calls are flagged under §2.19 in their own decisions files.
- **X-sec-S6-18b:** an approval made in the integrations' settings asks for the password; the guided plan's approval doesn't. That's a behaviour, listed in its decisions file.

## §2.26 calls (performance and UX; the runner's)
- **#1511:** a backlog regime with fewer than 100 samples is "thin", and informational only.
- **R3b's rule** (#1515), set by the runner before the run: a row bound by disk speed is "fail on SATA" (r61's SATA rule) and doesn't count against the gate; a row bound by CPU counts as it stands.
- **Keyword p95 at 1 client** is "fail on SATA": cold 30.8 ms, warm 8.8 ms. It doesn't count against G-import-10M.
- **Keyword and file-clause p95 at 4 clients** count. G-import-10M isn't passed on search until R3c brings them under their lines.
- **X-search-load-10m's cross-request cache** is 8 MB, and the slice's step 0 deferred fair scheduling between concurrent queries.
- **X-sec-S6-18b's approval step** loads on demand under a size entry of its own, at its measured size plus 0.25 kB. The two entries that load it may grow by at most 0.5 kB each. A raise of about 4 kB to each was refused, under the owner's smallest-UI priority.

## Grants recorded
- **X-sec-S6-18b:** `crates/api/**`, `web/src/lib/features/settings/**`, the regenerated `web/src/lib/api/openapi.json` and `schema.d.ts`, and `fuzz/Cargo.lock` (its lock lines only). `web/.size-limit.mjs` for the approval step's entry and the two limits above.
- **`runner/slices.yaml`:** X-sec-S6-18b's `owns` cover these grants at crate and folder level.

## Plan and dashboard
- **`runner/slices.yaml`:** entries for X-sec-S6-18b, X-search-load-10m and X-search-load-10m-b. G-import-10M depends on the two search slices, and G-v1-security on X-sec-S6-18b.
- **`runner/dashboard.yaml`:** the three new slices are placed beside their neighbours.

## Notes
- **B-22 holds as fixed:** the scheduled Release on main at d9d2a470 passed the Windows MSI smoke.
- **Decisions files of held fixes** keep to what the code does, at component level. The r61 review found two that describe fixed mechanisms in detail; later fix slices are told this in their briefs.
- **The owner's Windows checks** for S6-18 and its follow-up (not yet run):
  - whether the service account can read another user's listener's account and program path;
  - whether `qwinsta console` works on the owner's Windows edition;
  - a cold PowerShell start within the 10 s connect deadline;
  - PowerShell's cost per new connection, and per request through a local SOCKS proxy run by another process.
- **A later owner question, not asked yet:** approving listeners that can't be verified, such as ports a container publishes through NAT.
- **Follow-up candidates from #1519's review (not sliced):** freeing join sets outside their lock, a byte check in the eviction test, and a note that nested passes hold their sets until the outer pass ends.
