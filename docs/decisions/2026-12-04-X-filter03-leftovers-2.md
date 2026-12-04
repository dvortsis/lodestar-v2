# X-filter03-leftovers decisions, part 2 (#1269)

What's removed from the store also leaves the search index's files and the folders a rollback sets aside. Calls were made by message with the runner.

## Scope
- The runner granted `crates/sources-importers/src/bitmagnet.rs` beside the slice's owns. Its test file and the driver's tests changed with it.

## Calls
- **The search index's clean-up at every start removes the folders `lodestar rollback` moved the index aside to.**
  - What it removes: entries beside the index root named exactly `<root>.before-rollback-<YYYYMMDD>-<HHMMSS>`, plus the trash an interrupted removal leaves under that name.
  - A link of that name (a symlink, or a junction on Windows) is removed itself, never followed.
  - It never touches the live root, a folder whose name only resembles one, or a file of that name.
  - Why it's safe: nothing reads these folders again. The index is rebuilt from the store, and the store's `.before-rollback-*.db` copy is what undoes a rollback.
  - A failure is retried and logged as the rest of the clean-up is, and start goes on.
  - `lodestar rollback` now says the next start deletes the folder.
- **Deleted documents leave the search index's files.**
  - **The merge policy:** both index writers use tantivy's log merge policy with a deletes ratio of 0.1 (`MERGE_DELETED_RATIO`). Once a segment of up to 10M documents (`POLICY_MAX_DOCS`) is more than a tenth deleted, the policy merges that segment's size level, besides its size-tiered merges.
  - **Removals:** a torrent no longer stored is a removal. When one is applied, the live indexer looks up which committed segments hold its documents (one term lookup on each index) and queues them for the purge pass.
  - **The purge pass:** it runs at most once an hour (`PURGE_EVERY`): after a commit, or while the indexer is idle with nothing pending, so a queued removal doesn't wait for crawl traffic. The first chance after a start runs it.
    - It asks the writer's merge threads to rewrite each queued segment on its own, most deleted first, so none grows.
    - It stops at 1M documents a pass on each index (`PURGE_DOCS`), though one larger segment is still taken. The rest waits for the next pass.
    - A segment the policy merges anyway is left to it.
    - A segment stays queued until it's gone, so a rewrite that didn't happen is asked for again.
    - The old segment's files are deleted once the rewrite commits.
  - **It never blocks:** the rewrites run on the writer's merge threads. Neither the commit nor search waits for them.
  - **Across a restart:** the queue isn't stored. A writer that opens queues every committed segment holding deleted documents, read from the segments' own counts, and the budget bounds what that costs. The commit payload's format is unchanged, so an older build still reads the index.
  - **Limits:**
    - A torrent added and removed before the next commit (about 2 s) has no committed segment to queue; the policy's deletes merge takes it in time.
    - A segment the policy is merging in a size-tiered merge when the pass asks for it may be rewritten twice. The result is the same either way; only the work is repeated.
  - **Measurement:** measured on a small index only. The cost on a large index is to be measured after 15:00Z, as a follow-up.
- **The legacy bitmagnet import counts the rows the store holds back** (`Report::held`). `Store::insert` returns them; only a fetch is ever refused.
- **Restoring a snapshot applies the store's deletion journal and holds on every path.** These all scrub the snapshot with `purge_for_restore`: `lodestar rollback`, the update journal's `choose_snapshot` (probation, the API's Roll back and `rollback --update`), and the Windows portable and MSI rollbacks. `apply_source_purges` is called by no restore path, and its doc now says so.

## Tests
- `crates/search/src/rebuild.rs`:
  - the clean-up removes only the moved-aside folders and their trash, leaving look-alike names, a file of that name and the live root;
  - a link of that name is removed, and its target is untouched (a symlink on Unix, a junction on Windows).
- `crates/search/src/index.rs`:
  - only a removed torrent's segment is queued, and the pass rewrites it when due, leaving a re-indexed torrent's segment to the policy; nothing runs within the interval;
  - a writer opened over an index with deleted documents queues every segment holding them, and a pass takes no more than its budget, leaving the rest queued for the next.
- `crates/store/src/floor_tests.rs`: every hold kind (the floor's hash entries, a floor-marked list, a tombstone, a quarantine row), walked from either side and under either hash form, deletes what's stored under it across batch boundaries, and nothing beside it.
- `crates/sources-importers`: the legacy import counts a held row; an imported torrent's marks carry no `MARKS_KEPT`.
