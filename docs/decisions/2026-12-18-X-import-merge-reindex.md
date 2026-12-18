# X-import-merge-reindex decisions

A stored torrent that gains a source bit, or loses `PRIVATE_SOURCE`, is now logged for reindexing in the same transaction as the change. Found by G-import-50M's sandbox rehearsal: after a magnetico import and then a Bitmagnet import of an overlapping set, `source:bitmagnet` found none of the rows the second job merged into the first's.

## Why it was stale
- **The index reads a stored row again only through `reindex_log`** (the live indexer follows new ids above its watermark, then the log; `crates/search/src/index.rs`). `torrent_doc` builds the `source:` terms from `torrents.sources`, and the `flag` terms, `private_source` among them, from `torrents.flags`.
- **`add_sources` and `make_public` (`crates/store/src/lib.rs`) changed those columns without logging,** on five paths:
  1. an import's merge into a stored row (`import.rs`, `merge` and the candidate merge);
  2. the crawler seeing a stored hash again (`Store::write`'s touches);
  3. a fetch of a stored torrent (`commit_one`), logged before only when it upgraded a partial file list;
  4. an unverified item promoted onto a stored row, the same;
  5. an unverified item put onto a stored row.

## Calls (runner, 2026-12-18)
1. **The fix is in the two helpers, so all five paths share it.** Each writes a `reindex_log` entry when its `UPDATE` changed the row, in the caller's transaction. A call that changes nothing logs nothing, so a repeat sighting costs no reindex.
2. **A promotion's new row is logged once:** it sets its source bits with `or_sources`, which doesn't log, because the promotion logs the whole row itself.
3. **No migration and no population generation bump.** No released store carries a stale v8 index: v0.5.1's v5-t1 index is rebuilt from the store on upgrade, and the 50M run starts fresh.

## Tests
`crates/search/tests/merge_reindex.rs`, against a real store and index. Each test fails without the fix.
- **An import's merge:** `source:` finds the merged row after the drain, as one document, and a repeat merge from a source the row already has logs nothing.
- **A crawler touch:** a new source is logged once, a repeat touch logs nothing, and `source:` finds it after the drain.
- **A fetch of a stored torrent:** a new source reaches the index, and a repeat fetch logs nothing.
- **A public sighting:** it clears the `private_source` term after the drain. A private sighting, and a second public one, log nothing.
