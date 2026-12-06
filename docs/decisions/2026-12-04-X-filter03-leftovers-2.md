# X-filter03-leftovers decisions, part 2 (#1269)

What's removed from the store also leaves the search index's files and the folders a rollback sets aside. Calls were made by message with the runner.

## Scope

- The runner granted `crates/sources-importers/src/bitmagnet.rs` beside the slice's owns. Its test file and the driver's tests changed with it.

## Calls

- **Opening the search index removes the folders `lodestar rollback` moved the index aside to.**
  - When: once at every open, on a thread of its own, before the index opens or any version rebuild starts.
  - What it removes: entries beside the index root named exactly `<root>.before-rollback-<YYYYMMDD>-<HHMMSS>`, and the trash an interrupted removal leaves under that name.
  - A link of that name (a symlink, or a junction on Windows) is removed itself, never followed. A file in the way of a folder's trash name is removed with the folder.
  - It never touches the live root, a folder whose name only resembles one, or a file of that name on its own.
  - Why it's safe: nothing reads these folders again. The index is rebuilt from the store, and the store's `.before-rollback-*.db` copy is what undoes a rollback.
  - A failure is logged, the rest of the start goes on, and the next open tries again.
  - `lodestar rollback` now says the next start deletes the folder.
- **Deleted documents leave the search index's files.**
  - **The merge policy:** both index writers use tantivy's log merge policy with a deletes ratio of 0.1 (`MERGE_DELETED_RATIO`). Once a segment of up to 10M documents (`POLICY_MAX_DOCS`) is more than a tenth deleted, the policy merges that segment's size level, besides its size-tiered merges.
  - **Removals:** a torrent no longer stored is a removal. When one is applied, the live indexer looks up, through its readers, which committed segments hold its documents (one term lookup on each index), and queues them for the purge pass. It doesn't reload the readers first: a lookup that finds a segment a merge has since replaced queues that segment, and the rule for a gone segment below takes the one that replaced it.
  - **The purge pass:**
    - It runs at most once an hour (`PURGE_EVERY`): after a commit, or while the indexer is idle with nothing pending. Its first run is 5 minutes after the writer opens (`FIRST_PURGE_AFTER`).
    - It asks the writer's merge threads to rewrite each queued segment on its own, most deleted first, so none grows.
    - It asks for up to 1M documents a pass on each index (`PURGE_DOCS`), and at least one segment, whatever its size. The rest stays queued for the next pass.
    - A segment the policy merges anyway (by its share of deleted documents) is left to it.
    - A queued segment stays queued until it's gone.
    - Each entry records how it was queued: for a removal (or at open), for a segment that replaced one, or as asked for by a pass, and in that last case whether it was queued for a removal.
    - When an entry queued for a removal is gone, whether or not a pass had asked for its rewrite, every segment that appeared since the last pass and holds deleted documents is queued in its place. So a merge, the policy's or the pass's own, that carried a removal's delete into a new segment has that segment rewritten.
    - The entries that rule adds don't set it off again when they go, so a removal costs at most one more round after its segments' rewrite, and then passes stop.
    - The old segment's files are deleted once the rewrite commits.
  - **It never blocks:** the rewrites run on the writer's merge threads. Neither the commit nor search waits for them.
  - **Across a restart:** the queue isn't stored. A writer that opens queues every committed segment holding deleted documents, read from the segments' own counts, and rewrites them at the same budget from its first pass, 5 minutes after opening. The commit payload's format is unchanged, so an older build still reads the index.
  - **At stop:** the writer is dropped without waiting for a rewrite under way. The rewrite is abandoned uncommitted, and the next writer's garbage collection at open deletes its files. A retired index folder a rewrite still holds on Windows is deleted by the clean-up's retries, or at the next start.
  - **Measurement:** measured on a small index only. The cost on a large index, including a single segment over `PURGE_DOCS`, is to be measured after 15:00Z, as a follow-up.
- **The legacy bitmagnet import counts the rows the store holds back** (`Report::held`). `Store::insert` returns them; only a fetch is ever refused.
- **Restoring a snapshot applies the store's deletion journal and holds on every path.** These all scrub the snapshot with `purge_for_restore`: `lodestar rollback`, the update journal's `choose_snapshot` (probation, the API's Roll back and `rollback --update`), and the Windows portable and MSI rollbacks. `apply_source_purges` is called by no restore path, and its doc now says so.

## Tests

- `crates/search/src/rebuild.rs`:
  - the clean-up removes only the moved-aside folders and their trash, leaving look-alike names, a file of that name and the live root;
  - a link of that name is removed, and its target is untouched (a symlink on Unix, a junction on Windows).
- `crates/search/src/index.rs`:
  - only a removed torrent's segment is queued, and the pass rewrites it when due, leaving a re-indexed torrent's segment to the policy; nothing runs within the interval;
  - a writer opened over an index with deleted documents queues every segment holding them, and a pass takes no more than its budget, leaving the rest queued for the next;
  - a removal after a merge queues the merged segment, and a queued segment merged away queues the new ones with deletes;
  - after one removal, with updates going on, passes stop asking after at most one more round;
  - a removal's segment taken by another merge before the pass's own rewrite has what replaced it queued and rewritten;
  - a segment the policy merges is left to it, and the writers' deletes ratio is set.
- `crates/search/src/live.rs`: a commit runs a due purge pass, and so does an idle indexer.
- `crates/store/src/floor_tests.rs`: every hold kind (the floor's hash entries, a floor-marked list, a tombstone, a quarantine row), walked from either side and under either hash form, deletes what's stored under it across batch boundaries, and nothing beside it.
- `crates/sources-importers`: the legacy import counts a held row; an imported torrent's marks carry no `MARKS_KEPT`.
