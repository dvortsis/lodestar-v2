# v0.6.0 feature manifest: the freeze list for the security release

Slice R-sec-cut, 2026-12-22. It says what a v0.5.1 user meets in v0.6.0, what stays off, and what checks each. The release's purpose is the security fixes in `docs/owner-decisions.md` §2.107 item 67; everything else comes along because it's cut from `main`.

**Authority:** owner-decisions §2.93, §2.98, §2.107 (item 67) and §2.123. The model is `docs/plan/2026-11-06-v052-feature-manifest.md`, whose classes this page uses. Choices are in `docs/decisions/2026-12-22-R-sec-cut.md`.

## 1. Baseline

| | Commit | What it is |
|---|---|---|
| v0.5.1 | `12cd25ca` | The release users have; `release/v0.5.1` left `main` at `c3f6341a` |
| v0.5.2's cut | `045d4a38` | Never released. Its manifest classifies `main` up to here |
| v0.6.0's base | `21a5b2c9` (#1632, 2026-12-22T02:12Z) | 1,370 first-parent merges after `c3f6341a`, 1,007 of them after `045d4a38` |

- **The base's CI:** 42 checks passed, 3 were skipped by their path or schedule filters, none failed or was cancelled.
- **On top of the base,** picked onto the release commit: this slice's tests, X-release-paths, the version and its pins, the Legal Notice's "applies to" line, the switch of §3.2, and the release notes. Nothing else from `main` after the base goes in.

**The 1,007 merges by area.** They were sorted by title with a script, so a merge that touches two areas counts once, in the first that matches. The rows that matter to a user are in §2 and §3.

| Area | Merges |
|---|---|
| Search, store, filters, import and the web UI | 329 |
| Tests, CI, benches and tooling | 150 |
| Security review and fixes | 146 |
| Plans, records and the runner | 106 |
| Workers and the cluster | 51 |
| Companions | 50 |
| Windows and updates | 50 |
| Crawler and DHT | 44 |
| Sources, plug-ins and enrichment | 36 |
| Test fleet and operator (not in the product) | 28 |
| User guide and documents | 17 |

## 2. What a v0.5.1 user meets without choosing it

| Change | Acceptance |
|---|---|
| **The store migrates once, one way,** from schema 12 to 26, after a snapshot of the old store | `crates/lodestar/tests/upgrade_v051.rs::a_v051_data_folder_upgrades_and_its_torrents_are_found` |
| **The search index is rebuilt once,** `v5-t1` to `v9-t2`. The old index answers meanwhile | the same test |
| **The library is judged again** by this build's filter core, in the background. The store then records a current verdict for every torrent | the same test (`wait_judged`); the judging itself, `crates/pipeline/src/core_rejudge.rs`'s tests |
| **Going back** is `lodestar rollback` with the new version, then the old version | `upgrade_v051.rs::a_rollback_puts_the_v051_store_back_and_it_upgrades_again` |
| **A damaged store is refused** and left as it was | `upgrade_v051.rs::a_damaged_v051_store_is_refused_and_left_as_it_was` |
| **The Legal Notice is asked for again** (version 3 to 6) | `upgrade_v051.rs`, first test |
| **Names must be allowed.** A request for a dotted name Lodestar doesn't know gets 421; set `LODESTAR_HTTP_ALLOWED_HOSTS`. IP addresses, one-word names and local names still work | `crates/lodestar/src/http.rs::requests_must_name_an_allowed_host` |
| **The compose file publishes the web page on this computer only,** unless `LODESTAR_WEB_IP` is set. It affects people who replace their file | `packaging/docker/check_compose.py` |
| **Sampling starts at once,** without v0.5.1's six-hour wait; safe restart is on | safe restart: `crates/lodestar/tests/legal_facts.rs::safe_restart_default_matches_section_5`; no wait: `docs/decisions/2026-11-27-CR-0w.md` |
| **Rule packs stay as they were** on an upgrade; a new install has them on | `crates/pipeline/tests/pack_seed.rs::an_upgraded_store_keeps_every_packs_state`, `::a_fresh_store_has_every_pack_on_at_the_first_filter_read` |
| **A new install doesn't crawl until setup is done** | `crates/pipeline/tests/setup_hold.rs::a_held_pipeline_runs_no_source_until_setup_then_resumes` |

**New screens and tools,** each with its own tests on `main`: Settings and the setup wizard, themes, Filters & Safety, logs, related and grouped results, file search, alerts and their delivery, importers, the watch folder, `backup --to`, updates from inside the app on Windows, and a VPN interface setting.

### 2.1 Time and disk

Measured once, at 10 million torrents (`docs/operations/imports/pilots/rebuild-10m/README.md`, r4: an i5-7400 with a SATA SSD), on a build at store schema 21 and index v8. Schemas 22 to 26 and index v9 haven't been measured at that size. The other rows are scaled from it.

| Library | Migration | Rebuild | Extra disk at its peak | |
|---|---|---|---|---|
| 100,000 | seconds | about 1 min | about 0.2 GB | scaled |
| 1 million | seconds | about 8 min | about 2 GB | scaled |
| 10 million | 28 s | 74 min | about 17 GB (13.4 for the indexes, 3.5 for the snapshot) | measured |

A slower computer takes longer. Memory peaked at about 7.2 GiB at 10 million, much of it file cache. The new judgment of stored torrents also runs in the background; its time wasn't recorded.

## 3. What stays off

### 3.1 Off by default, or refused

| Feature | Kept off by | Acceptance |
|---|---|---|
| The 12 crawler switches | defaults in `crates/lodestar/src/config.rs` | `crates/lodestar/tests/release_inactive.rs::a_default_install_crawls_as_qualified_and_leaves_the_rest_off` (its name since CR-COMB, which turns 11 of the 12 on for 1.0) |
| Update checks and automatic installs | `updates.mode = off` | the same test |
| The torrent cache, and Prowlarr or Jackett | the consent gate refuses both | `crates/lodestar/tests/consent_gate.rs` |
| Sonarr and Radarr webhooks | off; a user can turn them on, as intended | `crates/lodestar/tests/webhooks_e2e.rs::the_binary_registers_only_its_four_sources` |
| Every other source and identification plug-in | never registered | the same test |
| Adult enrichment, and the verification cursor | never set by the binary | `crates/lodestar/tests/release_defaults.rs` |
| The Nightly update channel | the API refuses it | `crates/lodestar/src/settings/updates.rs::nightly_is_refused_from_the_api` |

### 3.2 Left out of this release: workers and companions

They come with 1.0 (runner, 2026-12-22). On `main` they're off until a user turns them on; `release_inactive.rs` checks workers; a companion is only ever installed by the user, which has no default to check. The release commit goes further, with a build feature, `later`, that release builds leave out as they leave out `fixture` (`crates/lodestar/src/later.rs`, on the release line only). Without it:

- `[cluster] enabled = true` stops the start, and `lodestar worker` and `lodestar companion` refuse, each saying why in plain words;
- no companion manager starts, and every route under `/workers` and `/companions` except the empty list of workers is refused;
- `/system` reports both off with no count, so the web page leaves their screens out of Settings, find and the command palette;
- the Windows installer has no "Join an existing Lodestar as a worker" page.

The Linux, Windows and Docker smokes check the real release builds: `packaging/smoke/flow.py later` asks every such route, read from the OpenAPI document, so a new one can't be missed.

## 4. Before the tag

1. CI, E2E, Release and the nightly fuzz workflow, dispatched on the release commit, all green by each job's own result.
2. The real v0.5.1 on each platform:
   - Docker: the v0.5.1 image, this release's image on the same volume, `lodestar rollback`, then the v0.5.1 image again;
   - Windows: the same with the two MSIs;
   - the Linux binary, done once on a development build (the decisions file, D7).
3. The Legal Notice and the operator guidance checked against the release commit (owner-decisions §2.48).
4. The 24 h soak on an upgraded v0.5.1 folder, by its own run sheet.
5. The release notes, and the replaced notices in the README and the guide, ready to merge when `:latest` moves.
