# 1.0 security review 4: content safety (the filter engine, the child-safety core, packs and lists, classification and enrichment, and every path that weakens protection)

The method is [`README.md`](README.md). Blocking and important findings are held (§5): this page names only their id, severity, surface and status. Their detail is with the runner. Content-safety findings stay partly held even after their fix (§5): their full record will describe the class of flaw and what the fix does, never evasion terms or patterns.

## 1. Head
- **Commit reviewed:** `6126693d60e2547f3587b3de3ea7f0286e85f5f1` (`main`).
- **Date:** 2026-12-04 (UTC). The review started at about 01:46Z, just after `main` merged `6126693d` (01:44:57Z), and was pinned to it before any code was read.
- **Slice:** M8-SEC-4.

## 2. Threat model
- **Assets:**
  - the protection the child-safety core gives: the locked floor (CS-1a/1b, CS-8a), CS-0a, the pattern rules, and failing closed;
  - the user's CS-1 list and CS-8 payload signatures, tombstones, sealed quarantine names and the seal key;
  - the filter configuration: your rules and exceptions, CSX-5, Always allow, pack switches and versions, list subscriptions, class rules and corrections, and Show adult;
  - the admin-password confirmation and the impact preview that gate every weakening change (§20.10, §20.11);
  - the user's index and search data: no hidden, quarantined, dropped or Adult-gated item may show through any read path, output, log or metric.
- **Attackers:**
  - a torrent publisher on the DHT or in a swarm: names, file lists, sizes, padding, Unicode, very large torrents;
  - a source, feed, importer or list host the user added, or someone on the path to an `http://` one;
  - a compromised worker or companion;
  - a hostile answer from an enrichment provider;
  - a LAN client with a session but without the admin password, and one without a login;
  - a local user who can edit the configuration, the environment or the data folder, and a restored or rolled-back snapshot.
- **Entry points:**
  - **The engine:** `crates/filter` (engine, core, matcher, tokenizer and normalization, the CS-0a work budget, payload signatures, rules and exceptions, lists, packs, seal, held set, loading, reclassify, strictness, flood).
  - **Ingest:** `crates/pipeline` (prepare, the writer's commit re-check, remote intake and the worker wire, identify, enrich, adult enrichment, always-adult sources, the torrent cache and upload, unverified claims, the core re-judge, the setup hold), `crates/classify` (Adult detection and the effective class), the importers (`crates/sources-importers`, `lodestar import`), and adult enrichment in `crates/sources-plugins`.
  - **Weakening and configuration:** `/filters*` and `/classify*` (`crates/api/src/filters.rs` and `filters/`), the content settings, `config.toml` and `LODESTAR_*`, the CLI, rollback and restore (`crates/store/src/snapshots.rs`), list subscriptions (`crates/lodestar/src/subscriptions.rs`), and the cluster filter snapshot.
  - **Reads:** search, counts, facets, suggest, live search, discover, detail and files, compare, collections, export, Torznab, RSS feeds, alerts, SSE events, Send to client, insights, logs and metrics, and the DHT node's own answers.
- **Trust boundaries:**
  - wire and claim text → normalization → the core, within its work budget;
  - a worker → the coordinator (prepare's verdict against the authoritative commit);
  - a source, importer or enrichment answer → classification → the Adult reading, which decides CS-5 and CSX-2;
  - list bytes → the list parser and the floor;
  - an HTTP client → weakening routes (session, password, preview) and read routes (visibility);
  - disk, configuration, environment, the CLI and snapshots → the engine's state.

## 3. What was checked
- **Hand reads.** Five fresh Opus reviewers each read one part of the surface. Each was given the code and the spec sections (architecture §20, owner-decisions §1.8, §2.16, §2.17, §2.69, §2.70, and this folder's README), not anyone's view of the code:
  1. the engine and the child-safety core (`crates/filter`);
  2. packs, list subscriptions and hash-list imports;
  3. every weakening switch and who can use it, including configuration, the CLI, rollback, and the cluster;
  4. ingest, classification and enrichment;
  5. every read path, output, log and metric.

  This session then checked every blocking and important finding against the code itself, and sent each one's detail to the runner to check against the findings it already holds (Track Q).
- **Checks at each entry point:** bounds on sizes, counts and time; panics and allocations reachable from untrusted input; authentication, the password and the impact preview on every weakening path; secrets and names in logs; failing closed when anything can't load; and that a worker's verdict or setting never loosens the coordinator's.
- **Spec checked (§20):** the evaluation order (floor, CS-0a, CSX-5, the rest of the core with CSX-1 to CSX-4, your exceptions, your rules, packs and lists); the locked rules taking no exception or switch; CSX-1 to CSX-5's declared limits; the CS-0a work budget; signatures' specificity; quarantine sealing and purge; pack and list defaults and upgrades; the §20.13 list limits and sanity gate; the §20.9 Adult reading and "filtering ignores corrections, except to be stricter"; and §20.11's "no audit log".
- **Earlier fixes re-checked at this head:** the fixes for FILTER-01 and FILTER-03, fail-closed loading, and rollback holds.
- **Probes.** Findings in the engine were reproduced with a throwaway crate in the session's scratch folder that depends on `crates/filter` and `crates/classify` by path, using synthetic stand-in term lists only. It was never committed or pushed.
- **`/security-review`:** it ran as the supplementary pass, by a fresh Opus reviewer following its method on a local scratch repository that was never pushed, whose diff added the engine, the filter and classify routes, list subscriptions, filter loading, the writer, remote intake, adult enrichment and Adult detection (40 files, about 44,800 lines) to an empty base. The skill's own command reads the session's `origin/HEAD`, so it couldn't be pointed at the scratch repository directly. It reported one finding, which this session reproduced and sent to the runner; it is in the held rows below.
- **Tests re-run at the head:** `cargo test -p lodestar-filter`: 404 passed, 0 failed, 10 ignored.
- **Fuzzing:** the `lists` target (`fuzz/fuzz_targets/lists.rs`), the surface's fuzz target, ran in this session's own container from 02:53:29Z to 03:53:30Z: 3,601 s, 4,310,138 executions (about 1,200 a second), 15,524 new corpus units, peak memory 525 MB, **no crash**. It was built with `cargo +nightly fuzz build --target x86_64-unknown-linux-gnu` (cargo-fuzz 0.13.2) from code identical to the pinned head, seeded from `fuzz/seeds/lists`, with its corpus and artifacts in scratch only. AddressSanitizer's one-definition-rule check was turned off (`ASAN_OPTIONS=detect_odr_violation=0`), because it stops at startup on `libsqlite3-sys`'s duplicated symbols before running any input. The network parsers' fuzz targets are M8-SEC-1's.
- **No code, test or workflow was changed.**

## 4. Findings

The Surface column names the part of this review's surface a finding is in.

| Id | Severity | Status | Surface | Summary |
|---|---|---|---|---|
| S4-15 | blocking | fixed on main, held | child-safety core | held until a release with the fix (§5) |
| S4-17 | blocking | fixed on main, held | lists | held until a release with the fix (§5) |
| S4-18 | blocking | fixed on main, held | child-safety core | held until a release with the fix (§5) |
| S4-01 | important | fixed on main, held | lists | held until a release with the fix (§5) |
| S4-02 | important | fixed on main, held | lists | held until a release with the fix (§5) |
| S4-03 | important | fixed on main, held | lists | held until a release with the fix (§5) |
| S4-04 | important | fixed on main, held | lists, sources | held until a release with the fix (§5) |
| S4-05 | important | fixed on main, held | child-safety core | held until a release with the fix (§5) |
| S4-06 | important | fixed on main, held | engine | held until a release with the fix (§5) |
| S4-07 | important | fixed on main, held | filters, reads | held until a release with the fix (§5) |
| S4-08 | important | fixed on main, held | integrations and privacy (M8-SEC-7) | held until a release with the fix (§5) |
| S4-09 | important | fixed on main, held | network (M8-SEC-1) | held until a release with the fix (§5) |
| S4-10 | important | fixed on main, held | weakening | held until a release with the fix (§5) |
| S4-11 | important | fixed on main, held | API | held until a release with the fix (§5) |
| S4-12 | important | fixed on main, held | sources (M8-SEC-3) | held until a release with the fix (§5) |
| S4-13 | important | fixed on main, held | child-safety core | held until a release with the fix (§5) |
| S4-14 | important | fixed on main, held | child-safety core | held until a release with the fix (§5) |
| S4-16 | important | fixed on main, held | child-safety core | held until a release with the fix (§5) |
| S4-19 | polish | backlog | web UI and notifications | **No notice when a core rule's signed base changes or a new core rule arrives.** The gap is in what the UI and notifications show, not in what the core decides. Switches behave as §20.5.3 says (a switched-off rule stays off; a new rule arrives on), but nothing records which core rules or base versions the user has seen, so the "you're notified" and "with a notice so you can review them" parts don't exist. **Fix:** keep the last seen core rule set and versions, and show a notice when they change. |
| S4-20 | polish | backlog | lists | **A stored IP-list blob that doesn't decode is skipped silently.** `lists::apply` skips a list whose `IpSet::decode` returns nothing, with no log line or Insights exception; content data whose length isn't a multiple of 20 drops its trailing bytes silently. Only corruption or a local edit of the data folder causes it. **Fix:** surface it as an exception, as fail-closed loading does for rules. |
| S4-21 | polish | backlog | lists | **Subscribing to a stored URL does nothing silently.** `add_subscription` (`crates/store/src/subscriptions.rs`) returns the existing id unchanged, so subscribing again with **Use as a floor list** asks for the password and then doesn't mark it, and subscribing to a paused list leaves it paused. Never a loosening. **Fix:** answer 409 with what differs, or apply the stronger settings. |
| S4-22 | polish | backlog | lists | **"Keep previous" keeps the held version's `ETag`.** A held refresh stores the new version's `ETag` and `Last-Modified`, and declining it doesn't restore the old ones, so later refreshes get 304 and the list stays on the old version with an "ok" status until the upstream changes again. It fails closed. **Fix:** restore the applied version's validators when the held version is declined. |
| S4-23 | polish | backlog | lists, network | **A list's first URL may be `http://`.** `check_subscribe` accepts http or https for any list (redirects from https to http are refused). An on-path attacker can change what such a list blocks. It stays polish: the user chose an http source, and its reach is limited to what that one list blocks. **Fix:** prefer https, and warn on http. |
| S4-24 | polish | backlog | quarantine storage | **Sealed names aren't bound to their row.** `seal.rs` seals quarantine names with empty associated data, so someone who can write the database can move a sealed name from one quarantine row to another. Anyone with that access can already do more. **Fix:** use the hash and rule id as associated data. |
| S4-25 | polish | backlog | reads | **Sequential torrent ids in search hits count hidden arrivals.** The `torrents` SSE event drops `max_id` while Adult is hidden, because sequential ids would show how many hidden torrents arrived. But `SearchHit.id` is the same id, and Discover's newest list returns it, so the gaps between newest hits count Adult, filter-hidden, unverified and deleted arrivals together. **Fix:** an opaque or per-visibility cursor in hits. |
| S4-26 | polish | backlog | reads | **By-hash routes disagree about Adult torrents while Adult is hidden.** (1) `/torrents/{hash}` and `/files` answer `404 adult_hidden` where an unknown hash answers `torrent_not_found`; that answer is recorded design (architecture §16, B17 "Detail by hash"), though compare, siblings, Send, collections, user items and export answer alike on purpose. (2) Separately, `POST /classify/correct` returns a stored torrent's Adult class and holder with Show adult off, and `GET /classify` lists corrected hashes whatever Show adult says. A session holder who knows a hash learns it is stored and Adult. **Fix:** gate the `/classify` routes by Adult visibility; revisit B17's detail answer only with the decision it records. |
| S4-27 | polish | backlog | reads | **"Did you mean" reads counts that include invisible documents.** The correction step (`crates/search/src/suggest/mod.rs`) suppresses a suggestion when the word's raw document frequency, which counts hidden, Adult and deleted-but-unmerged documents, reaches its threshold. That gives a one-bit signal about invisible documents; nothing invisible is ever offered. **Fix:** decide from counts under the request's visibility. |
| S4-28 | polish | backlog | reads | **Search re-checks stored rows for Adult only.** `/search` re-checks each hit's stored row for Adult but not for the hidden flag, while export, Torznab and compare check both, so a torrent a re-judge just hid stays in search and Discover until the next index commit. Torznab's `total` counts rows its stored check then drops. The saved-search RSS feed follows **Show adult content** rather than a setting of its own, which §20.9 allows. **Fix:** re-check the hidden flag too, and count after the check. |
| S4-29 | polish | backlog | weakening | **The impact preview isn't enforced on the server.** There is no preview token: a client that sends the password on its first `POST /filters/apply` applies a weakening change without having received the warning. Only the holder of the admin password can do it, and state-bound fields (core switch, held list version, pack base and versions, chosen floor removals) do refuse a change that moved since the preview. **Fix:** a short-lived preview token bound to the change. |
| S4-30 | polish | backlog | weakening, logs | **A default Info line records every filtering change.** `filters.rule_set_updated version=N` is logged on every apply, release and name reveal, so the log is a timestamped history of filtering actions, against the spirit of §20.11's "no timestamp history". It names no item or kind. The log design is the owner's opt-in decision (§2.11, `crates/api/src/log_events.rs` lines 1-6), so changing it touches an owner decision. **Fix:** log it at Debug, or only on start, with the owner's agreement. |
| S4-31 | polish | backlog | weakening | **Strengthening changes can destroy index data without the password.** A session holder can report any hashes as child-abuse material, which locks them in the floor and deletes the stored torrents, or add a broad drop rule. The spec makes strengthening password-free; undoing needs the password. **Fix:** none required by the spec; consider a confirmation above a count. |
| S4-32 | polish | backlog | weakening, configuration | **The configuration and environment can turn Show adult on without the 18+ confirmation.** `LODESTAR_SHOW_ADULT` and `[content] show_adult` do it, as `settings/content.rs` documents; the API, settings import and `lodestar settings set` all require the confirmation. Only an administrator of the host can use them. **Fix:** document it in the user guide's safe-setup page. |
| S4-33 | polish | backlog | classification | **Removing an Is adult class rule or correction needs no password.** Future ingest is then not read as Adult, so CS-5a/5b stop reaching those torrents; existing holds stay, and a Not adult rule can't remove detection's own Adult. The spec counts corrections as classification, not filtering. **Fix:** treat removing an Is adult rule as weakening. |
| S4-34 | polish | not a flaw | cluster | **A worker receives the whole filter configuration.** The cluster filter snapshot (`crates/lodestar/src/cluster/filter.rs`) carries CS-1 hashes with their origins, CS-8 signatures, core switches, your rules' text, CSX-5 keywords, exceptions, Always allow and every list's hashes. This is the recorded design ([`docs/decisions/2026-11-07-WK-8.md`](../../decisions/2026-11-07-WK-8.md)); the coordinator drops a worker's verdict and judges again, so a compromised worker learns the configuration but can't loosen it. Not a flaw: WK-8 records this as the design. M8-SEC-6 judges the worker trust boundary. |
| S4-35 | polish | backlog | engine | **A non-floor dropping list is checked before CS-0a in some pre-checks.** `Engine::blocked_hash` also returns a subscribed dropping list's decision, and several callers (reclassify, unverified claims, the torrent cache, the importer, prepare) run it before the floor and CS-0a judgment, so a hold is recorded under the list instead of CS-0a. Unsubscribing releases it and the refetch is held by CS-0a, so nothing gets through. The order decides which rule a hold is recorded under, not whether it's held; the core's decision is unchanged. **Fix:** have the pre-check return only floor decisions, or run CS-0a first. |
| S4-36 | polish | backlog | cluster | **Two remote-record fields are stored unjudged.** `torrent_extra` (up to 64 KiB) and, with raw archiving on, `torrent_raw` from a remote worker are stored as sent; `raw` isn't checked to hash to the key, and neither is judged. No read path serves either. **Fix:** check `raw` against the key, or rebuild both from the decoded record. |

**Existing held findings re-confirmed at this head** (no new id; named by id, severity and surface only): FILTER-05 (blocking, child-safety core) and APIFEAT-01 (blocking, rules). This review's new detail on them is with the runner.

## 5. Cross-surface notes
- **S4-04** also belongs to M8-SEC-3.
- **S4-08** belongs to M8-SEC-7.
- **S4-09** belongs to M8-SEC-1.
- **S4-12** belongs to M8-SEC-3.
- **S4-34** and **S4-36** belong to M8-SEC-6, which judges the worker trust boundary.
- **S4-24** belongs to M8-SEC-8 as well.
