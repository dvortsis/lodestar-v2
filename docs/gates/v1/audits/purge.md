# Purge and isolation audit (M8-PURGE)

This audit checks every way Lodestar deletes or isolates data against architecture §18.1 and §18.9 and owner decisions §2.16, §2.17 and §2.21. Each row names the test that proves it. A row without a passing test is a finding, and becomes an `X-*` slice before R-v1-cut (`docs/plan/2026-11-06-m8-hardening.md` §4.3).

Audited at `main` 50a7bf6f8e0dcdfb5f536664f8ceef7ced8002dd on 2026-12-19. The audit is in two parts (runner, step 0):
- **Part 1 (#1570):** the purge of each source kind, and what every surface serves after it.
- **Part 2 (M8-PURGE-b, audited at `main` 92153f836fbc21ec86dbee5c5a542e0255eea0b1):** the purge by worker (WK-12, WK-13), snapshot and migration-snapshot purge and expiry, quarantine expiry, and the `secure_delete` and WAL byte scans.

## How the tests work

Part 1's tests are in `crates/api/tests/purge_audit.rs` and part 2's in `crates/api/tests/purge_audit_b.rs`. Both use the fixture in `crates/api/tests/support/purge.rs`. Rows that an existing test already proves cite that test.

- **One store, every surface.** The fixture is one store file. One connection is shared by the purge job, the user-data routes and the search indexer. The routes read through a reader of their own, as the server runs them.
- **Every kind of source.** The fixture registers one source of each kind:
  - the DHT;
  - a feed (`nyaa`, External consent);
  - an importer (`magnetico`, one import job);
  - an Account source (`prowlarr`, private finds);
  - an External enrichment service (`tmdb`).

  Each source has, as applicable:
  - a torrent only it found;
  - a claim on one torrent all of them share;
  - plugin state, a queued key, a setting, a consent record and (the Account source) a credential.

  The user has a saved-search alert, a collection entry and a mark on every torrent.
- **The real purge job.** `POST /sources/{id}/purge` runs through the router, with its password check, job and progress. The running process (`OpsApi`) is a fake whose purge calls are the store's own: `begin_source_purge`, `purge_source` (two rows a step) and `finish_source_purge`, without the binary's adult-mark and snapshot passes: the fixture has no always-adult source, and snapshots are part 2. The binary's wiring of the same calls is tested in two places:
  - `crates/lodestar/src/ops/tests.rs` (`the_purge_preview_counts_what_the_purge_removes`);
  - `crates/pipeline/tests/control.rs` (`a_purge_stops_the_source_survives_a_crash_and_finishes_when_run_again`).
- **Markers.** Every item has a word no other item has. Before the purge, each test shows its marker is served, so its absence afterwards is a result:
  - a public torrent's marker is served by all 11 surfaces below;
  - the Account source's private torrent is served by 5 of the 6 session surfaces (export leaves out private finds), and by no key.

  After the purge, no surface serves it. This is checked twice: before the search index has caught up with the purge, and after.
- **The 11 surfaces:**
  - the session's search, export (JSON), alerts list and collection;
  - an API key's search;
  - the torrent's detail and file list, to the session and to the key;
  - Torznab search;
  - the saved-search feed (feed token).

  Every surface's whole answer is scanned for the marker, except the part of a search answer that echoes the query back (`canonical`, `recovery`'s clauses), which names the word asked for.
- **Each test can fail.** With the fake's purge step made to do nothing, all six tests fail, each at the check that the job removed what its preview counted.
- **No fixed sleeps.** The job is polled until it leaves `running`, with a 30 s deadline.

## Source purge, by kind

Each test also checks three things for its source:
- **Preview against job.** The preview the dialog shows matches what the job removed: torrents deleted and kept, unverified items deleted and kept, claims, state and queued keys. Afterwards a second preview counts nothing.
- **The source's own records are gone.** Its plugin state, queued keys, claims, unverified items, consent record, credentials and settings go. The only `settings` row left naming it is `sources.purged.<plugin>`.
- **The user's records on a deleted torrent go with it.** Its alerts, collection entries and marks are deleted by `ON DELETE CASCADE`.

| Kind | What's checked | Test | Result |
|---|---|---|---|
| Feed | its only torrent, its claim on the shared torrent go from every surface and the store; its unverified item goes from the store; the shared torrent stays; other sources' state stays | `a_feed_source_purge_leaves_nothing_of_its_own_on_any_surface` | pass |
| Account | its private torrent, its private claim and its credential go; the shared torrent stays | `an_account_source_purge_drops_its_credentials_and_private_finds` | pass |
| Importer | the torrent only it imported goes from every surface and from the store | `an_importer_source_purge_removes_what_only_it_imported` | pass |
| External | its identification answer goes from the detail; the torrent it answered for is marked to be derived again (`parser_ver` 0) and logged for the index; the torrent and the other claims stay | `an_external_service_purge_takes_its_answer_and_marks_the_record` | pass |
| DHT | the torrent only it found goes from every surface; every other source's finds stay served | `a_dht_purge_keeps_what_other_sources_found` | pass |
| Any | a purged source writes nothing more: late unverified items, claims, plugin state and queued keys are refused or dropped | `a_purged_source_writes_nothing_more` | pass |

### Rows existing tests prove

| Property | Test |
|---|---|
| Purge removes only what the source alone found; the source's bit is correct on what other sources also found, in the unverified tier and in torrents (§18.9's bitset row) | `purge_removes_only_what_the_source_alone_found` (`crates/store/tests/unverified.rs`) |
| Insights' rollups reconcile after a purge: newly searchable minus removed equals the torrents stored | `purge_reconciles_promoted_torrents` (same file) |
| The source's queued keys go | `purge_drops_the_sources_queued_keys` (same file) |
| A purge marks the torrents that lost a record-shaping claim, and moves the class generation only for those | `a_purge_marks_the_torrents_that_lost_a_record_shaping_claim`, `a_claims_purge_moves_the_generation_only_for_claims_that_shape_the_record` (same file) |
| Claims are deleted and logged for the index in one transaction | `a_purge_deletes_claims_and_logs_them_together_or_not_at_all` (same file) |
| Adult that only an always-adult source gave is derived again; the stored type itself never changes | `a_purge_rederives_what_only_an_always_adult_source_made_adult`, `a_purge_without_the_adult_mark_marks_nothing`, `a_purge_never_changes_the_stored_type_itself` (same file) |
| The index serves none of a purged service's answers after its next pass | `a_purge_takes_its_answers_out_of_the_index` (`crates/search/tests/enrichment.rs`) |
| An adult-enrichment service's purge removes its enrichment and reconciles the record | `purging_the_source_removes_its_enrichment_and_reconciles_the_record` (`crates/sources-plugins/tests/adult_enrichment_safety.rs`) |
| A write batch racing a purge leaves nothing of the source | `a_batch_racing_a_purge_leaves_nothing_of_the_source` (`crates/store/tests/source_stop.rs`) |
| A source purge covers usenet items; a tier purge removes that tier's items only | `a_source_purge_covers_usenet_items`, `purge_per_tier_removes_usenet_items_only` (`crates/store/tests/unverified_usenet.rs`) |
| No plugin state is left; settings are reset and purged | `a_purge_leaves_no_plugin_state`, `source_settings_set_reset_and_purge` (`crates/store/src/sources.rs`) |
| The purge is a job behind the password: 428 without it, 401 when wrong, 409 while one runs | `purging_a_source_is_a_job` (`crates/api/tests/ops.rs`) |
| The preview changes nothing, needs a session (an API key won't do) and no password | `the_preview_counts_what_the_purge_removes_and_changes_nothing`, `the_preview_needs_a_session_and_no_password` (`crates/api/tests/sources_spec.rs`) |
| A purge stops the source, survives a crash and finishes when run again; on a running server it derives the record again | `a_purge_stops_the_source_survives_a_crash_and_finishes_when_run_again`, `a_purge_on_a_running_server_derives_the_record_again`, `a_purge_of_an_always_adult_source_derives_its_torrents_again` (`crates/pipeline/tests/control.rs`) |

## What the outputs can reach after a purge

| Output | Result | Evidence |
|---|---|---|
| Torznab | serves none of a purged source's torrents | every test in the table above (`/api/v1/torznab/api`) |
| Export | serves none | the same tests (`/api/v1/export?format=json`) |
| Saved-search feed and alerts | serve none; the alert rows cascade | the same tests (`/api/v1/feeds/{id}`, `/api/v1/saved-searches/{id}/alerts`) |
| Notifications (ntfy, Discord, email) | checked and clear: a delivery row holds saved-search and torrent ids only, never a name or hash; a send is built from the store, so it carries nothing once the torrent is gone | code read: the payload is `Payload::Alert { saved_search_id, torrent_ids }` (`crates/lodestar/src/notify_dispatch.rs`; `crates/store/src/notify_log.rs` module doc). |
| Stremio | not on `main`: the add-on (OUT-1) hasn't merged. Re-audit when it lands. | `grep -rli stremio crates/api/src crates/lodestar/src --include=*.rs` lists only `crates/lodestar/src/settings/content.rs` (the unused `stremio_adult` setting). Elsewhere in `crates/` the word is in comments, in `torznab_and_stremio_outputs_are_not_built_yet` (`crates/sources-plugins/tests/safety.rs`), and in `crates/lodestar/tests/cli_settings.rs`, which lists the `content.stremio_adult` setting key. |
| Unverified tier | no route serves unverified items on `main`, so the test checks their purge in the store only. Re-audit when a route serves them. | `a_feed_source_purge_leaves_nothing_of_its_own_on_any_surface`: before the purge, `verified:no` finds nothing for the session or a key; the purge is then checked by the store count |

## Findings

Each finding is held. Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5).

| Id | Severity | Surface | Status |
|---|---|---|---|
| PURGE-H1 | blocking | search index | fixed on main, held |
| PURGE-H2 | important | store file | fixed on main, held |
| PURGE-H3 | polish | attribution | fixed on main, held |
| PURGE-H4 | important | store file | fixed on main, held |
| PURGE-H5 | polish | search index | fixed on main, held |
| PURGE-H6 | important | snapshot | fixed on main, held |
| PURGE-H7 | important | snapshot | fixed on main, held |
| PURGE-H8 | polish | snapshot | fixed on main, held |
| PURGE-H9 | important | store file | held |

Severities use the scale in `docs/security/v1/README.md` §3.

## Part 2: workers, snapshots, quarantine and the byte scans

### How the tests work
- **The same fixture as part 1, with three additions:**
  - two remote workers' torrents, written as the writer commits one (`WriteBatch::prepared_by`), each in the user's collection, alerts and marks, with Insights rows (metrics 17 and 18) for each worker;
  - a quarantined sealed name with an expiry 30 days on, the pipeline's default (`PipelineConfig::default()`, `crates/pipeline/src/lib.rs`);
  - a pre-migration snapshot, taken with `VACUUM INTO` under the name the store gives its own (`lodestar.pre-v<N>.db`).
- **The real worker purge job.** `POST /workers/{id}/purge` runs through the router. The `WorkersApi` fake calls the store's own purge by worker (one torrent a step) and its rollup purge. The binary's refusal, revoke and settle wait around those calls are tested in `crates/lodestar/src/cluster/ops.rs` (`a_purge_revokes_and_its_refusal_outlives_a_restart`, `a_dropped_purge_request_still_revokes_the_worker`).
- **Byte scans** read the store's own files (the database, its WAL, the snapshot) and count a marker's occurrences. Only counts and file kinds are reported.
  - The WAL is kept from checkpointing on its own (`wal_autocheckpoint = 0` on the store's connection) before the purge runs.
  - The source and worker scans each run twice: once with the name in the WAL, and once after `PRAGMA wal_checkpoint(TRUNCATE)` has moved it into the database file. Each run first shows the name in that file, then shows it in neither file after the purge.
  - Each scan first shows its marker present, so absence afterwards is the purge's doing.
- **Time is the store's parameter.** Expiry is driven by the `now` each purge takes (a quarantine's own expiry, and 90 days for snapshots), and a snapshot's age by its file's modification time (`File::set_modified`). No test sleeps for it.
- **Each test can fail.**
  - Each byte scan of the live files has a negative control: with `secure_delete` turned off on the store's connection, it fails.
  - With the fake's worker step aimed at another worker, the worker purge test fails.

### Rows
| Area | What's checked | Test | Result |
|---|---|---|---|
| Worker purge | the purged worker's torrent goes from every session surface (a remote find is never a key's) and from the store, with its alerts, collection entry, mark, `torrent_worker` row and Insights rows; its name leaves the database file and WAL; the other worker's torrent and rows, and the DHT, feed, shared and import torrents, stay | `a_worker_purge_leaves_nothing_of_its_own_on_any_surface` | pass |
| Source purge, byte scan | a torrent's name leaves the database file and WAL after its source's purge | `a_source_purge_leaves_no_name_in_the_database_file` | pass |
| Snapshot purge | a snapshot taken before a source purge loses the torrents the purge deleted, checked by marker and by row | `a_snapshot_loses_what_a_source_purge_deleted` | pass |
| Snapshot expiry | a snapshot is kept a minute short of 90 days and deleted a minute past (§2.21) | `a_snapshot_is_deleted_once_past_ninety_days` | pass |
| Quarantine expiry | a sealed name is kept a second short of its expiry and goes at it from the database file, its WAL and a snapshot taken while it was held; the hash stays refused as a tombstone | `a_sealed_name_goes_when_its_quarantine_ends` | pass |
| `secure_delete` | on for the writer, the user-data connection, the routes' reader and an in-memory store (§2.17); the store's own check of every connection's settings is `is_hardened` (`crates/store/src/open.rs`) | `every_store_connection_kind_has_secure_delete_on` | pass |

### Rows existing tests prove
| Property | Test |
|---|---|
| A worker purge deletes exactly its rows; worker 0 is refused; its rollup purge takes only its rows | `purge_by_worker_removes_exactly_its_rows` (`crates/store/tests/workers.rs`), `purging_worker_zero_is_refused`, `rollup_purge_takes_only_that_workers_rows` (`crates/store/src/workers.rs`) |
| The unattributed remote rows are purged alone, in one complete pass | `unattributed_remote_rows_are_purged_alone` (`crates/store/tests/workers.rs`) |
| A purged worker's torrents leave the snapshots | `a_purged_workers_torrents_leave_the_snapshots` (same file) |
| The worker purge is a job behind the password, cancellable between steps, one at a time; one that can't begin leaves no job | `a_purge_takes_the_password_then_runs_as_a_job`, `a_purge_can_be_cancelled_between_steps_and_runs_one_at_a_time`, `a_purge_that_cannot_begin_leaves_no_job`, `a_purge_request_dropped_while_it_begins_leaves_no_job` (`crates/api/tests/workers_quarantine.rs`) |
| The snapshot pass applies the live purge: deleted torrents, released and expired holds, user data; expiry goes by the window, and a snapshot whose time can't be read is deleted | `a_snapshot_loses_what_the_live_store_purged`, `the_quarantine_purge_matches_the_live_one`, `deleted_and_revoked_user_data_follows_the_live_store`, `expiry_deletes_only_snapshots_past_the_window`, `a_snapshot_with_an_unreadable_time_is_deleted` (`crates/store/src/snapshots.rs`) |
| The deletion journal survives expiry, release, restart and a failed snapshot, and matches the snapshots a deletion affects | `deletion_evidence_survives_expiry_release_restart_and_failed_snapshot`, `a_deletion_matches_only_snapshots_taken_up_to_a_day_after_it` (same file) |
| A rollback's restore copy has the deletion journal applied, and brings back no purged credentials or consent; copies a rollback keeps are purged and expire | `purge_for_restore_applies_the_journal_to_a_copy`, `a_rollback_across_a_purge_brings_back_no_credentials_or_consent`, `copies_kept_by_a_rollback_are_purged_and_expire` (same file) |
| A migration keeps only the newest snapshots | `a_migration_keeps_only_the_newest_snapshots` (`crates/store/src/schema.rs`) |
| Deleted holds leave no trace on disk; an expired quarantine under a tombstone isn't released; kept and floor holds survive the purge | `deleted_holds_leave_no_trace_on_disk`, `an_expired_quarantine_under_a_tombstone_is_not_released`, `kept_holds_survive_the_purge`, `the_purge_keeps_the_floors_tombstone` (`crates/store/src/filter.rs`) |
| A WAL scrub that another connection kept busy is finished by the next purge on any connection; ingest waits it out | `a_purge_on_any_connection_finishes_a_busy_scrub`, `ingest_waits_out_a_busy_scrub_on_another_connection` (same file) |
| Purged names leave the database file | `purged_names_leave_the_database_file` (`crates/store/tests/unverified.rs`) |
