# X-index-watermark-guard decisions

`reindex_log` is pruned behind its readers (`2026-12-18-X-reindex-log-prune.md`). An index whose committed watermark is below the oldest entry left has missed changes it can no longer replay. This slice catches that at start and adds gauges for what holds the log's floor.

## The check (runner's brief)
- **What "missed" means.** The prune only ever deletes a prefix of the log (`seq <= floor`), so every entry above the highest pruned seq is still there. That seq is one below the oldest entry left, or the head when none is left (`Store::reindex_pruned_through`).
  - An index has missed entries when its committed reindex watermark is below that seq and it has documents.
  - An empty index starts following the log at its head, so it never has.
- **Where.** `open_or_rebuild`, straight after the STORE-03 repair, on the index it will serve and on any `.building` folder it would resume. That's before the live indexer starts (the only thing that prunes) and before a build writes its first record, under the index root's lock.
- **What it does.** Each action is logged once at Warn as `search.index_behind_log`, with `index_seq`, `pruned_through` and `action`, and no names or paths.
  - **The served index, when writable: `resync`.** STORE-03's walk re-reads every torrent up to its highest id from the store, in the live indexer's bounded batches, committing as it goes and resuming after a restart. Search keeps serving the existing documents meanwhile.
    - The store's rows carry every change the missing entries named, so the watermark rises to the pruned point in the same commit (`Indexer::resync_through`). The entries still in the log replay on top.
    - A restart mid-walk resumes the walk instead of finding the index behind again and restarting it.
  - **A build this start would resume: `discard_build`.** The folder goes, with the same retries as a build stopped for space, and the build starts afresh from the rows. Its record goes once the folder has.
    - This also catches the double fault left from X-reindex-log-prune's B1: a refused build whose folder couldn't be removed, with no record.
    - A folder that still can't be removed isn't resumed: that start reports the build failed (`RebuildPhase::Failed`), the old index keeps serving, the record stays, and the next start checks again.
  - **A read-only older index** doesn't follow the log, and the build replaces it, so it's left as it is.
- **Why resync rather than a blue/green rebuild.** A rebuild needs room for a second index beside the first. The walk works in place, and search stays up throughout.

## Cost
- **The check:** two primary-key lookups (`min(seq)`, and `sqlite_sequence`). On a 10M-row log with 4M pruned they took 0.005 ms at p50 and 1.4 ms at worst, the cold first read included (a one-off Python `sqlite3` script). A 50M log adds one b-tree level at most. The index's watermark comes from its commit payload, which the STORE-03 check already reads.
- **A resync:** the walk's pace is X-search-key-view's: about 7 min of indexer time per 1M torrents while the crawl is idle, and up to about an hour per 1M while it's busy. That's about 70 min idle at 10M and about 6 h idle at 50M. It only happens after a restore or rollback the log can't cover.
- **A discarded build** costs one normal build, which SEARCH-07's space checks bound.

## Gauges
- `reindex_log_head`, `reindex_log_entries`, `reindex_log_floor` and `reindex_log_pin{by}` (`live`, `rebuild`, `percolator`), documented in `docs/metrics.md`.
- **Read by the live indexer after each prune batch** (`ReindexReaders::status`) into `IndexStats`, and rendered with the other search series.
  - Not the storage sampler, which is file-level by design: no query, no connection.
  - No `count(*)`: the entry count is the head minus the highest pruned seq, so a read costs the same at 40M entries.
- **A floor that stops moving shows** as `reindex_log_entries` climbing under a flat `reindex_log_floor`, with `reindex_log_pin` naming the holder.

## Files outside the brief's list
- `crates/search/src/index.rs`: `Indexer::resync_through` and its unit test.
- The log-event catalogue's web side: `event-names/search.ts`, `messages/en.json` and `messages/zh.json`.

## Tests
- **`crates/store/src/reindex_prune.rs`:**
  - `pruned_through`: 0 for a log that never had an entry, one below the oldest entry left, and the head once all are gone;
  - the status names each pin.
- **`crates/search/src/index.rs`:** `resync_through` starts the walk on both indexes and raises the watermark in one commit, never lowering it.
- **`crates/search/src/rebuild.rs`:** the check leaves an empty index and one the log still covers as they are. It resyncs one the prune passed, only once. It discards a build folder the prune passed and clears its record; when the folder can't be removed (a test hook), it reports that so the start doesn't resume it, and the record stays.
- **`crates/search/tests/reindex_prune.rs`:**
  - an index folder restored from before the prune catches up at start, with every missed change searchable and nothing duplicated;
  - a build folder with no record that the prune passed is discarded, and the build from the rows loses nothing;
  - the live indexer publishes the status after its prune.
  - Both of the first two fail with the check turned off.
- **`crates/lodestar/src/metrics.rs`:** the gauges render, each pin only while it holds, and each family has its row in `docs/metrics.md`.
