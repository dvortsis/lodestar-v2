# X-reindex-log-prune decisions (#1550)

`reindex_log` is pruned at or below every reader's committed watermark. This updates X-import-merge-reindex's "nothing prunes it" known cost (`2026-12-18-X-import-merge-reindex.md`). Before this, nothing deleted from it, and X-import-merge-reindex made it grow by a row per new source bit or public flip on a stored torrent: about 40M rows would have sat inside the 50M gate's bytes per torrent.

## Calls (runner, 2026-12-18: design B)
1. **Each reader records its committed watermark in `settings`,** under `reindex_reader:<name>`: `live` for the live index, `rebuild` for a blue/green build. There's no migration: the existing key-value table holds them.
2. **The floor is the lowest record, and nothing is pruned while `live` is missing.** An index that has never committed holds the floor at zero.
   - **It also stays below the oldest entry the percolator's queue of kept promotions still names** (`percolator.promoted.<seq>` in `settings`). That queue reads each promotion's torrent from its `reindex_log` entry after the index has applied it, so the index's watermark alone would let the prune take it. The full workspace run caught this (`percolator::tests::the_task_alerts_on_a_promotion_with_no_new_torrents`, which lost its alert). `saved::PROMOTED` is now `pub(crate)` for it.
3. **The live indexer prunes, off the hot path.** It records its watermark after each commit. After that commit, once it's caught up with nothing pending, it deletes one batch of 10,000 entries per idle poll until none are left at or below the floor.
4. **A build records its watermark before its first step and after each of its commits.** A new build records 0 until its first commit.
   - **The first record must be written, or the build doesn't start** (runner's condition). It's written in `open_or_rebuild`, before the live indexer starts, so even a resumed build with no record from before (one left by an older release) is covered. It waits up to 10 s for the store's writer. On a failed open or write the start reports the build failed (`RebuildPhase::Failed`), and the old index keeps serving and following the store. Later records are best effort: a failed one leaves an older, lower value.
   - **The hand-over happens only once the new live indexer has started.** If the swap fails after the new index is complete on disk, the build's record is set to the new index's committed watermark instead. The next start serves that index from there, and the restarted old indexer's prune can't take what it still needs. The start's "no build" path then clears the record.
   - **A build that stops for space clears its record** as its folder goes: the next build starts afresh. A build that fails for any other reason keeps its folder and its record, which pins the floor until the next start (the safe side).
   - **At the swap,** the new index's committed watermark becomes `live` and the build's record goes, before the new live indexer starts. So `live` is never above what the new index committed.
   - **A start with no build** clears a record a build left behind, such as one that stopped for space.
5. **`reindex_head()` reads the table's `AUTOINCREMENT` counter too,** so it never goes back once old entries are pruned. `issued()` already did.

## How it writes
- **A write connection of its own.** The live indexer and the build hold read-only store connections, so `ReindexReaders` (`crates/store/src/reindex_prune.rs`) opens one read-write connection beside them. It checks the schema is this build's and runs only those writes: one row per commit, and one bounded delete per prune. They wait behind the store's writer like any other write.
- **Short waits.** Every write but a build's first waits at most 100 ms for the store's writer (`reindex_prune::BUSY`). Skipping a record or a prune batch is always safe, so a long import transaction never holds a live commit back.
- **Best effort for the live index** (runner). If the connection can't be opened or a write fails, it's logged as an indexer step to retry (`search.indexer_retry`, `backoff_ms` 0), and indexing carries on.
  - A failed record leaves an older, lower value behind, which only holds the floor lower.
  - At the swap, the build's record is cleared only after `live` was written.

## The prune's cost
- **One batch is a single bounded DELETE of up to 10,000 entries,** in its own autocommit transaction, so the store's writer waits for at most one of them. On a 10M-row `reindex_log` it took 3.7 ms at p50 and 4.5 ms at worst, over 20 batches. That's SQLite 3.53.1, WAL with `synchronous=NORMAL` (the store's settings), on the cloud sandbox's disk, not testerbox's.
  - **How it was measured:** a one-off Python `sqlite3` script, not kept in the repo. It built the table as `schema.rs` declares it (`seq INTEGER PRIMARY KEY AUTOINCREMENT, torrent_id INTEGER NOT NULL`, `STRICT`) with 10M rows and a `settings` row for `live`. It then timed 20 runs of the floor read and this DELETE, each in one `BEGIN IMMEDIATE … COMMIT`.
- **How fast a backlog drains:** a batch runs after a commit once the indexer is caught up, then one per idle poll. A large backlog, such as the 50M gate's 40M merge entries, takes hours to drain under a steady crawl, and less when idle.

## What can't lose an entry
- **A record is written only straight after its index committed,** so the floor never passes an entry an index still has to apply.
- **A restart resumes from the committed watermarks,** and those are at or above the floor.
- **A wiped index folder builds again from the rows, not the log.** The population walk reads each torrent as it is now, so pruned entries were never needed.
- **An old index kept after a swap is read-only:** it never reads the log again. One exception: an update rolled back without a snapshot could serve an older index folder again, from a watermark the log was already pruned past. The follow-up slice **X-index-watermark-guard** (runner, queued) covers it: at start, it resyncs an index whose watermark is below the oldest log entry left. It also adds a gauge for a floor the percolator's queue pins.
- **The watch folder** (`lodestar/src/watch.rs`) only asks whether the log moved, from its own in-memory position, so pruning can't hurt it.

## Tests
- **`crates/store/src/reindex_prune.rs`:**
  - nothing is pruned before `live` exists;
  - the prune stops at the lowest reader, in bounded batches;
  - a reader at 0 prunes nothing;
  - the head never goes back after a prune;
  - an entry the percolator's queue names stays until the queue lets it go.
- **`crates/search/tests/reindex_prune.rs`:**
  - the live index prunes what it applied, and entries logged while it's stopped stay and are applied after a restart;
  - during a build, nothing above the build's record goes, and the floor is never above it;
  - after the swap the build's record is gone, `live` is at or below the new index's committed watermark, and the new index has every change;
  - a restart on the swapped index loses nothing and follows on;
  - a wiped folder builds again with every source;
  - a build that can't write its first record (the store's write lock held past the wait) fails to start, writes no record, and the old index keeps following the store;
  - a start with no build clears a record a build left, and the prune then proceeds.
- **`crates/search/src/rebuild.rs`, `a_failed_swap_keeps_what_the_new_index_still_needs`:** a swap fails after the new index is complete. The build's record stays at the new index's watermark while the restarted old index applies and prunes, and the next start's new index gets every change made in between. It fails with the old hand-over order.
- **`crates/store/tests/unverified.rs`:** a promotion merged onto a stored row is logged (the runner's polish item from X-import-merge-reindex's review).

## Also
- **The 50M driver reports `reindex_log`'s pages and entries** (`reindex_log`, and `bytes_per_record.reindex_log`), on a line of their own.
