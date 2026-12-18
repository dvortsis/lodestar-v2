# X-rebuild-scale decisions (the swap's catch-up, #1544)

The first PR of X-rebuild-scale, landed alone on the runner's call (2026-12-18). It amends `2026-12-17-X-rebuild-swap-mem.md`.

## What stalled
- **The swap's last catch-up ran until a step found nothing new** (`swap_catch_up`, `crates/search/src/rebuild.rs`). During it the old index's live indexer is stopped, and torrents keep arriving.
- **Since X-rebuild-swap-mem it commits every `rebuild_commit_docs`.** A tantivy commit is slow on Windows. A store growing faster than the catch-up commits held the swap forever: phase Swapping, `done == total`, no progress. That's the 60 s stall in `crates/search/tests/rebuild.rs`, `no_torrent_visible_before_the_swap_is_missing_after_it`, on PR #1542's Windows run, where a writer adds 5 torrents every 2 ms.
- **In production,** a crawler or an import writing faster than the swap commits could hold a swap the same way.

## Call
- **The swap catches up to a snapshot of the store's head,** `(max_id, reindex_head)`, taken once the old live indexer has stopped and committed (`rebuild.rs`, `let upto = …`). That covers everything readers could find in the old index, so the guarantee that nothing visible before the swap is missing after it holds. The order matters: a snapshot taken before the old live indexer stops could miss what it indexed last. The catch-up stops at the snapshot, or earlier if a step finds nothing (ids can have gaps).

## How writes after the snapshot reach the new index
The swap commits the new index with its watermarks (the highest torrent id it took, and the last `reindex_log` entry it replayed), then starts the new live indexer on it. The new indexer picks up everything after those watermarks, as soon as readers move:
- **Its writer opens at the committed watermarks:** `LiveIndexer::spawn_with_stats` (`live.rs`, `index.writer(…)`), whose `Side::new` reads them from the commit's payload (`index.rs`, `payload_of`, `last_id: p.last_id`).
- **New torrents:** `catch_up_counted` first adds every torrent stored past `last_id` (`index.rs`, `self.catch_up_new`).
- **Deletes, filter flags and other changes** are logged as `reindex_log` entries by the store in the same transaction as the change. For example:
  - a filter's delete or flag: `Store::set_enrichments_at`, `crates/store/src/lib.rs`;
  - the blocklist's deletes: `delete_torrents`, `crates/store/src/filter.rs`.

  Others log the same way, among them `workers.rs`, `pairs.rs`, `list_pending.rs` and `unverified.rs`.

  `catch_up_counted` replays every entry past `reindex_seq` (`index.rs`, `store.reindex_after`):
  - **An entry for an id at or below `last_id`:** if the torrent is no longer stored, it deletes its documents; otherwise it replaces them with the store's current data.
  - **An entry for a later id is skipped:** that torrent's current data is read when it's added.
- **This is the path every write after the swap already took.** Before this PR it covered writes made after the catch-up's last step; now it starts at the snapshot.

## Tests
- `rebuild.rs`, `the_swaps_catch_up_stops_at_the_head_it_found`: a second writer adds 30 torrents for every 10-entry commit of the catch-up. It ends at the snapshot within 5 rounds. Without the bound it fails ("chased the head: 100 rounds").
- `rebuild.rs`, `writes_before_the_swaps_snapshot_are_in_the_index_at_the_switch`: a torrent and a delete written after the old live indexer stops, but before the snapshot, are in the index readers get at the switch. The new live indexer commits only after an hour there, so only the swap's catch-up can have put them in. It fails with the snapshot taken before the old indexer stops.
- `rebuild.rs`, `writes_after_the_swaps_snapshot_reach_the_new_index`: right after the swap's snapshot, a test hook writes a delete, a filter's hold flag and a rename, each logged in `reindex_log` as the store logs them, plus a new torrent. All four reach the new index through its live indexer.
- `tests/rebuild.rs`, unchanged and passing:
  - `no_torrent_visible_before_the_swap_is_missing_after_it` (the stalled test, with torrents arriving throughout);
  - `after_the_swap_new_torrents_go_to_the_new_index_only`;
  - `reindex_entries_logged_during_the_rebuild_are_never_lost`.
