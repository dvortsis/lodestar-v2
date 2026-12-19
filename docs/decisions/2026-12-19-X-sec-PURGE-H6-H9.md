# X-sec-PURGE-H6-H9 decisions

A purge reaches every copy of the store that holds what it purged: the store's snapshots, through the hourly pass, and a rollback's copy before it's put in place. An import writes nothing under a source that's purged or being purged. Calls were made by message with the runner, and are flagged to the owner under §2.19.

Owns:
- `crates/store/src/snapshots.rs` (the pass's due list, `Live`, `purge_for_restore`) and `crates/store/src/snapshots/purges.rs`;
- the purge records in `crates/store/src/unverified.rs` (`Store::purge_network`) and `crates/store/src/workers.rs` (`Store::purge_worker_rollups`);
- `Store::commit_import_batch` and `Store::resume_import_job` in `crates/store/src/import.rs`;
- their tests (`crates/store/tests/snapshot_purges.rs`, `crates/store/tests/import_purged_source.rs`, unit tests in `purges.rs`), and this file.

## Purges in snapshots
- **Every purge is recorded in `settings`, with when it ran:** a source's (`sources.purged.<plugin>`), a network tier's (`networks.purged.<n>`) and a remote worker's Insights rows' (`workers.purged.<id>`). A later run raises the time.
- **A snapshot taken before a purge (less a day's margin) gets it**, matched to the tables and columns its schema holds; a rollback's copy, whose time isn't known, gets every one.
  - **A source:** its unverified items (deleted when only it found them, else kept without it), its claims (their torrents derived again), its torrents (deleted when only it found them, else kept without its bit, naming a remaining first source), its import records by the live purge's rules (a private candidate kept by hash and privacy, its text cleared), its plugin state, its queued keys, its Insights rows by source, and its settings records. Counts in a snapshot aren't moved: they're its history. A torrent an always-adult source made Adult stays stored Adult in the snapshot, which shows less, not more: the live purge's re-derivation of it isn't repeated in snapshots.
  - **A tier:** its unverified items.
  - **A worker:** its Insights rows.
- **The work goes in chunks of 50,000 rows, each its own transaction,** within a time budget of the hourly pass's own, apart from the identify claims' budget; a pass cut short goes on from where it stopped on the next. A source's purge is marked done in the snapshot (`snapshot.source_purged.<plugin>`) only after its last chunk; a snapshot without the marker gets the whole purge.
- **The records go into the snapshot too,** so a store rolled back to it goes on purging the others. The live store keeps its tier and worker records, and a restored store the `snapshot.*` markers it took, on purpose: they're one key per purge, and the worker records set a restored copy's next worker id.
- **A restore keeps a begun source purge going:** a rollback's copy takes the store's source purges under way, so the restored source stays off, without its consent, credentials or settings, and its purge runs again from the start (a purge, once begun, only ends in the source purged).
- **A rollback's copy that holds a next worker id has it raised past every purged worker's,** so a restore to it issues no purged worker's id again. A copy with no cluster set up holds none; what it issues is the cluster's to decide, apart from this slice.
- **No search index rows are written into snapshots:** every restore path (`lodestar rollback`, and the update rollback on every platform) moves the index aside and rebuilds it from the restored store.
- **No schema change and no migration:** these are `settings` keys. A build that predates them ignores them, so a rollback to such a build is tolerated.

## Imports and a source purge
- **A batch of a job whose source is purged, or being purged, writes nothing:** checked inside the batch's own transaction, which cancels the job, and the importer stops as for any job that isn't running. A purge, once begun, can't be abandoned (the source can't be enabled until it ends), so the job never resumes.
- **Such a job can't be resumed;** a paused one stays paused until it's cancelled.
- **Every other path that writes an import's marks** goes through `Store::write`, which already writes nothing under a disabled or purged source.
