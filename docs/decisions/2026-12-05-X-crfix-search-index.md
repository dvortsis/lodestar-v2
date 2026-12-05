# X-crfix-search-index decisions

SEARCH-03, SEARCH-06 and SEARCH-07 (important, search index), from the 2026-11-13 code review. The runner split the slice. SEARCH-04 (NFC before tokenizing) and STORE-03 (the store falling behind the index after a power loss) follow in `X-crfix-search-index-b`. Architecture §7 (the store) and §8 (indexing, blue/green rebuilds) are affected.

## SEARCH-03: an unreadable row never stalls the indexer
- **Row faults are passed by, decided by the error's kind with no retry count.** `lodestar_store::Error::is_row_fault` is true for a value in the one row a read named that this build can't decode: `FileListRefused`, `Codec`, `Compression`, `Corrupt`, and SQLite's conversion errors (`FromSqlConversionFailure`, `IntegralValueOutOfRange`, `InvalidColumnType`, `Utf8Error`). Decoding them is deterministic, so retrying can't help. Busy, I/O errors and SQLite's own `SQLITE_CORRUPT` aren't row faults: they can pass, or they concern the whole file, and they are still retried as before.
- **What each fault costs the torrent:**
  - a file list it refuses: the torrent is indexed without its files, and its name stays searchable;
  - its row: it isn't indexed;
  - its enrichment, served identifications or import record: indexed without that part.

  The watermark then moves past the id, as for a deleted row. This changes the rule from X-sec-S8-29-31 (`2026-11-30-X-sec-S8-29-31.md`), where the index skipped a torrent whose file list was refused; now only its files are lost.
- **One event replaces `search.file_list_refused`:** `search.torrent_unreadable` (warn), with `torrent_id` and `part` (`files`, `row`, `enrichment`, `identifications`, `import`). It fires each time an index reaches the torrent: once live, and once per rebuild. Log only, no metric (runner, Q2). The pipeline's own `pipeline.file_list_refused` is unchanged.
- **Every path is covered**, because they all read through `load` and `torrent_doc`: a first build, the `reindex_log` replay, the population backfill, the live indexer and a rebuild.

## SEARCH-06: a failed step never drops a replayed torrent
- **The replay reads first.** For each `reindex_log` entry, the load, the document read (`torrent_doc`) and the purge queueing all run before either index moves its `reindex_seq` past the entry or queues the old document's delete. A step that fails partway leaves nothing half-applied for a retry on the same writer to skip.
- **A rebuild step that fails reopens the build from its last commit**, as the live indexer does: the writer and its uncommitted work are dropped, then `Rebuild::open` resumes from the committed watermarks after the usual back-off. A failure later in a step (a writer error after a delete, say) can't half-apply either. A commit that fails is now retried the same way, where before it ended the rebuild as `Failed`. A stop during the back-off ends the build with what's committed, and the next start resumes it.

## SEARCH-07: a rebuild checks free disk space
- **Before the first step:** the build needs `1.25 × the serving index's bytes + 1 GiB`, less what its `.building` folder already holds. The quarter covers a new schema's added fields, and `HEADROOM` (1 GiB) leaves room for live commits and the store. With less free (`fs4::available_space`: `statvfs` on Unix, `GetDiskFreeSpaceExW` on Windows), the build doesn't start.
- **While it builds:** after each step it stops if free space is below the floor, `max(1 GiB, 5% of the serving index)`. It also stops on a write the full disk refuses (`StorageFull` through any of tantivy's wrappings), and on any step error once the volume is below the floor, because a full disk can also surface as tantivy's writer dying. It stops the same way if finishing (merges, the marker) runs out of space.
- **Stopping for space removes the `.building` folder**, which gives back what it took, and logs `search.rebuild_no_space` (error) with `need_bytes` and `free_bytes`. The rebuild is `Failed` with the error text: "not enough free disk space to rebuild the search index: it needs about X free and Y is free. Searching keeps working on the current index. Free some space on the disk that holds the index, then restart Lodestar to try again". The old index keeps serving and following the store. The next start checks again before writing anything, so a short disk is never filled over and over.
- **Unknown free space** (a platform that can't tell) means no check, as before.
- **New dependency:** `fs4 = "=0.13.1"` (default features off, `sync`) in `crates/search`. It's already in the lock at that version, through tantivy and `crates/lodestar` (runner, Q1).
- **No new rebuild phase.** `RebuildPhase` is matched exhaustively in `crates/lodestar` (`http.rs`, `system.rs`), so the state stays `Failed` with the text above (runner, Q3).
- **Known gap, a follow-up candidate:** the web UI doesn't show the error text yet. The status pill says "Index rebuild failed", Settings → Overview "The search index rebuild failed.", and About its own failed line. None of them shows the reason the API returns in `rebuild.error`. A distinct "not enough disk space" banner state, or showing `error`, needs an API and web slice.

## Tests
- `tests/index.rs` `an_unreadable_torrent_never_stalls_the_index`: an unknown codec at id 2 and a corrupt row at id 3. A first build, a replay of both, a rebuild and the live indexer all pass them. Ids 2 and 4 are found by name, id 3 isn't, and the live indexer counts no error. It fails on main, where the corrupt row stalls the build.
- `rebuild.rs` `a_rebuild_step_that_fails_mid_replay_keeps_the_torrent`: a test-only fault fails one replayed document read, and the same build steps again. With the old order, 29 of 30 torrents were found after the finish.
- `rebuild.rs` `a_build_on_a_full_disk_stops_and_removes_its_folder` (a test-only full-disk fault in the build's folder) and `tests/rebuild.rs` `a_rebuild_without_the_space_it_needs_never_starts` / `a_rebuild_that_runs_short_of_space_stops_and_gives_it_back` (an injected free-space figure). In each, the folder goes and the old index serves and follows. After the refusal, a start with room builds and swaps.
- `crates/store/tests/store.rs` `a_value_that_does_not_decode_is_a_row_fault`, and unit tests for the space estimate, the floor, the full-disk detection and the byte text.
