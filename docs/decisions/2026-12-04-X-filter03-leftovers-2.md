# X-filter03-leftovers decisions, part 2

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
  - **The merge policy:** both index writers merge a segment by deletes alone once deletes are a tenth of it (`del_docs_ratio_before_merge` 0.1; it was 1.0, so deletes alone never merged).
  - **The purge pass:** the live indexer runs it after a commit, at most once an hour (`PURGE_EVERY`), and at the first commit after a start.
    - It rewrites each committed segment whose deleted documents reach a tenth of it (`PURGE_SHARE`).
    - After a torrent was removed (no longer stored), it rewrites every segment holding deleted documents, so a removal doesn't wait for a share to build up.
    - Each segment is rewritten on its own, so none grows. The old segment's files are deleted once the rewrite commits.
  - **It never blocks:** the rewrite runs on the writer's merge threads. Neither the commit nor search waits for it.
  - **Across a restart:** what to rewrite is read from the segments' own deleted counts, and the first pass after a start treats every segment with deletions as due. A pass a restart cut short is therefore taken up again.
  - **Measurement:** measured on a small index only. The cost on a large index is to be measured after 15:00Z, as a follow-up.
- **The legacy bitmagnet import counts the rows the store holds back** (`Report::held`). `Store::insert` returns them; only a fetch is ever refused.
- **Restoring a snapshot applies the store's deletion journal and holds on every path.** These all scrub the snapshot with `purge_for_restore`: `lodestar rollback`, the update journal's `choose_snapshot` (probation, the API's Roll back and `rollback --update`), and the Windows portable and MSI rollbacks. `apply_source_purges` is called by no restore path, and its doc now says so.

## Tests
- `crates/search/src/rebuild.rs`:
  - the clean-up removes only the moved-aside folders and their trash, leaving look-alike names, a file of that name and the live root;
  - a link of that name is removed, and its target is untouched (Unix).
- `crates/search/src/index.rs`: a removed torrent's segment is rewritten at the next due pass and its old files are deleted, while nothing runs within the interval.
- `crates/store/src/floor_tests.rs`: every hold kind (the floor's hash entries, a floor-marked list, a tombstone, a quarantine row), walked from either side and under either hash form, deletes what's stored under it across batch boundaries, and nothing beside it.
- `crates/sources-importers`: the legacy import counts a held row; an imported torrent's marks carry no `MARKS_KEPT`.
