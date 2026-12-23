//! The search crate's log events (architecture §12.1). Nothing here carries
//! a query, a title or a path: counts, ids and error types only. An index
//! version is its schema and tokenizer numbers; a path is a `Path`.

use lodestar_log::Error as LogError;

lodestar_log::catalogue! {
    "lodestar-search";
    /// The suggestions' title set was rebuilt from the store.
    SUGGEST_TITLES_REBUILT {
        id: "search.suggest_titles_rebuilt",
        component: Search,
        level: Debug,
        message: "Suggestions: title set rebuilt",
        fields: { titles: Label },
    }
    /// Rebuilding the title set failed; it's tried again after the interval.
    SUGGEST_TITLES_FAILED {
        id: "search.suggest_titles_failed",
        component: Search,
        level: Warn,
        message: "Suggestions: couldn't rebuild the title set; trying again later",
        fields: { error: Error },
    }
    /// A saved search failed in the index during percolation. Its error
    /// isn't recorded: Tantivy's can carry query terms.
    PERCOLATE_SEARCH_FAILED {
        id: "search.percolate_search_failed",
        component: Search,
        level: Warn,
        message: "An alert failed in the index while matching new torrents",
        fields: { saved_search: Label },
    }
    /// A saved search's `/…/` verify ran out of its time budget while
    /// matching new torrents (RX-1, S8-12): the range isn't recorded and
    /// runs again next time. Only its id is logged, never the pattern,
    /// and at most once an hour per search (the percolator). Repeated,
    /// its alerts are held back until the pattern is narrowed (RX-2
    /// shows it in the UI).
    PERCOLATE_REGEX_STOPPED {
        id: "search.percolate_regex_stopped",
        component: Search,
        level: Warn,
        message: "An alert's regex ran out of time; its new matches wait for the next check",
        fields: { saved_search: Label },
    }
    /// Renaming an index folder failed; trying again (`attempt`).
    RENAME_RETRY {
        id: "search.rename_retry",
        component: Search,
        level: Warn,
        message: "Index: renaming a folder failed; trying again",
        fields: { path: Path, attempt: Label, error: Error },
    }
    /// The index is rebuilt for this build's version while the older one
    /// serves searches.
    REBUILD_STARTED {
        id: "search.rebuild_started",
        component: Search,
        level: Info,
        message: "Index: rebuilding while the older index serves",
        fields: { schema: Label, tokenizer: Label, serving_schema: Label, serving_tokenizer: Label },
    }
    /// The rebuild failed; the older index keeps serving.
    REBUILD_FAILED {
        id: "search.rebuild_failed",
        component: Search,
        level: Error,
        message: "Index: rebuilding failed",
        fields: { schema: Label, tokenizer: Label, error: Error },
    }
    /// A step of the rebuild failed; it's tried again.
    REBUILD_RETRY {
        id: "search.rebuild_retry",
        component: Search,
        level: Warn,
        message: "Index rebuild: a step failed; trying again",
        fields: { error: Error },
    }
    /// A rebuild didn't start, or stopped, because the index's volume
    /// lacks the free space it needs (SEARCH-07). Its `.building` folder
    /// was removed; the current index keeps serving, and the next start
    /// checks again.
    REBUILD_NO_SPACE {
        id: "search.rebuild_no_space",
        component: Search,
        level: Error,
        message: "Index rebuild: not enough free disk space; the current index keeps serving",
        fields: { need_bytes: Label, free_bytes: Label },
    }
    /// The search index was ahead of the store at start (STORE-03): a
    /// power loss or a restored backup rolled back the store's newest
    /// commits after the index took them. The store's id and
    /// `reindex_log` sequences were raised past the index, so no id is
    /// issued twice, and the documents of torrents the store lost were
    /// deleted. Logged once per repair.
    STORE_BEHIND_INDEX {
        id: "search.store_behind_index",
        component: Search,
        level: Warn,
        message: "Search index was ahead of the database; repaired",
        fields: { index_id: Size, store_id: Size, index_seq: Size, store_seq: Size },
    }
    /// X-index-watermark-guard: at start, an index's `reindex_log`
    /// watermark was below what the log's prune may have taken, so it had
    /// missed changes. `action`: `resync` (the served index re-reads every
    /// torrent from the store, serving meanwhile) or `discard_build` (a
    /// build's folder goes and the build starts afresh).
    INDEX_BEHIND_LOG {
        id: "search.index_behind_log",
        component: Search,
        level: Warn,
        message: "Search index had missed changes; catching up from the database",
        fields: { index_seq: Size, pruned_through: Size, action: Label },
    }
    /// The rebuilt index was swapped in.
    SWAPPED {
        id: "search.swapped",
        component: Search,
        level: Info,
        message: "Index: swapped to the rebuilt index",
        fields: { disk_high_water_bytes: Label },
    }
    /// Stopping the index (or the old indexer at a swap) failed.
    STOP_FAILED {
        id: "search.stop_failed",
        component: Search,
        level: Warn,
        message: "Index: stopping failed",
        fields: { what: Label, error: Error },
    }
    /// The old indexer couldn't be started again after a failed swap.
    OLD_INDEXER_RESTART_FAILED {
        id: "search.old_indexer_restart_failed",
        component: Search,
        level: Error,
        message: "Index: restarting the old indexer failed",
        fields: { error: Error },
    }
    /// An index version folder isn't served: `reason` `empty` (it holds
    /// no index) or `incompatible` (it lacks fields every search needs).
    VERSION_SKIPPED {
        id: "search.version_skipped",
        component: Search,
        level: Warn,
        message: "Index: a version folder isn't served",
        fields: { schema: Label, tokenizer: Label, reason: Label },
    }
    /// Opening an index version failed; trying again (`attempt`).
    OPEN_RETRY {
        id: "search.open_retry",
        component: Search,
        level: Warn,
        message: "Index: opening failed; trying again",
        fields: { schema: Label, tokenizer: Label, attempt: Label, error: Error },
    }
    /// The retired index was still open at the limit; it's deleted anyway.
    RETIRED_STILL_OPEN {
        id: "search.retired_still_open",
        component: Search,
        level: Warn,
        message: "Index: the retired index is still open; deleting it anyway",
        fields: {},
    }
    /// A cleanup pass over old index folders failed; it's tried again.
    CLEANUP_RETRY {
        id: "search.cleanup_retry",
        component: Search,
        level: Debug,
        message: "Index cleanup: a pass failed; trying again",
        fields: { error: Error },
    }
    /// Old index folders remain; they're deleted at the next start.
    CLEANUP_LEFT {
        id: "search.cleanup_left",
        component: Search,
        level: Warn,
        message: "Index: some old index folders remain; deleting them at the next start",
        fields: {},
    }
    /// The live indexer failed; it tries again after `backoff_ms`.
    INDEXER_RETRY {
        id: "search.indexer_retry",
        component: Search,
        level: Warn,
        message: "Indexer: a step failed; trying again",
        fields: { backoff_ms: Size, error: Error },
    }
    /// Collecting the files no commit refers to failed when an index
    /// writer opened (X-index-enospc-recover). It's tried again after
    /// the next commit; until then the files take space but no commit
    /// reuses their names.
    INDEX_COLLECT_FAILED {
        id: "search.index_collect_failed",
        component: Search,
        level: Debug,
        message: "Index: clearing unused files failed; trying again after the next commit",
        fields: { error: Error },
    }
    /// Counting the newly indexed torrents for Insights failed.
    INDEXER_COUNT_FAILED {
        id: "search.indexer_count_failed",
        component: Search,
        level: Warn,
        message: "Indexer: counting newly indexed torrents failed",
        fields: { error: Error },
    }
    /// The file index's part of a search failed; the search goes on
    /// without file matches.
    FILE_SEARCH_FAILED {
        id: "search.file_search_failed",
        component: Search,
        level: Error,
        message: "The file index's part of a search failed",
        fields: { error: Error },
    }
    /// A torrent's stored enrichment can't be decoded; it's indexed
    /// without it. A line per document: a rebuild over a store of bad
    /// records would write one each, so it's `Trace`.
    ENRICHMENT_UNREADABLE {
        id: "search.enrichment_unreadable",
        component: Search,
        level: Trace,
        default_on: false,
        message: "A torrent's enrichment is unreadable; indexed without it",
        fields: { torrent_id: Size },
    }
    /// Part of a stored torrent can't be read by this build: a value in
    /// that one row that doesn't decode (SEARCH-03). `part` says which:
    /// `files` (its file list: indexed without its files), `row` (the
    /// torrent row itself: not indexed), or `enrichment`,
    /// `identifications` or `import` (indexed without that part). The
    /// indexer moves past it instead of reading it again, so this is
    /// logged once each time an index reaches the torrent: once live,
    /// and once per rebuild. Named by its id only.
    TORRENT_UNREADABLE {
        id: "search.torrent_unreadable",
        component: Search,
        level: Warn,
        message: "Part of a stored torrent is unreadable; it was indexed without it, or skipped",
        fields: { torrent_id: Size, part: Label },
    }
    /// Saved searches and alerts stored with `verified:yes,no` (made with
    /// "Show unverified" before imports had their own value) now take
    /// `verified:yes,imported,no`, so they keep finding imports
    /// (X-saved-verified-rewrite). Once per database, at start. A search
    /// whose stored query can't be read, or would pass the size limit
    /// rewritten, is kept as it is and counted.
    SAVED_VERIFIED_REWRITTEN {
        id: "search.saved_verified_rewritten",
        component: Search,
        level: Info,
        message: "Alerts made with Show unverified now include imports",
        fields: { rewritten: Size, unparseable: Size, too_long: Size },
    }
    /// The start's warm-up of the serving index ended (X-cold-search-503):
    /// `bytes` of fast-field columns read into the page cache in
    /// `elapsed_ms`, `columns` the ones read whole (`none`, or a prefix of
    /// `files.size,torrents.id,files.torrent`), `capped` if it stopped at
    /// its byte cap, `stopped` if the handle stopped or a swap retired the
    /// index first. Once per start.
    INDEX_WARMED {
        id: "search.index_warmed",
        component: Search,
        level: Info,
        message: "Index: read-ahead of the first searches' columns ended",
        fields: { bytes: Label, columns: Label, capped: Label, stopped: Label, elapsed_ms: Label },
    }
    /// A step of the start's warm-up failed, so it ended there
    /// (X-cold-search-503): `step` `open` or `read` (of `column`) or
    /// `start` (its thread didn't start; `column` `none`). Searches read
    /// what it didn't from disk themselves, as without it.
    INDEX_WARM_FAILED {
        id: "search.index_warm_failed",
        component: Search,
        level: Warn,
        message: "Index: read-ahead stopped early; the first searches read from disk",
        fields: { step: Label, column: Label, error: Error },
    }
}

/// The search crate's error by its kind: Tantivy's text can carry query
/// terms, and the lock errors name the index's folder.
pub fn error(e: &crate::Error) -> LogError<'static> {
    use crate::Error as E;
    match e {
        E::Tantivy(_) => LogError::kind("tantivy"),
        E::Store(e) => store_error(e),
        E::Io(e) | E::Unfinished(e) => LogError::io(e),
        E::Corrupt(_) => LogError::kind("corrupt"),
        E::Locked(_) => LogError::kind("locked"),
        E::LockFailed { error, .. } => LogError::io(error),
        E::ReadOnly => LogError::kind("read_only"),
        E::Cancelled => LogError::kind("cancelled"),
        E::OutOfTime => LogError::kind("out_of_time"),
        E::LeaseExpired => LogError::kind("lease_expired"),
        E::NoSpace { .. } => LogError::kind("no_space"),
        E::RegexOff => LogError::kind("regex_off"),
        E::NoHashes => LogError::kind("no_hashes"),
    }
}

/// A store error by its kind (X-indexer-start-retry): `store:busy` for
/// another connection's lock, SQLite's other failures by their result
/// code, the rest by the store's own variant. Never the message, which
/// can name a path.
pub fn store_error(e: &lodestar_store::Error) -> LogError<'static> {
    use lodestar_store::Error as S;
    use lodestar_store::rusqlite::ErrorCode as C;
    LogError::kind(match e {
        S::Sqlite(_) if e.is_busy() => "store:busy",
        // A value in one row that doesn't convert (as `is_row_fault`).
        S::Sqlite(_) | S::Codec(_) | S::FileListRefused if e.is_row_fault() => "store:row",
        S::Sqlite(s) => match s.sqlite_error_code() {
            Some(C::OutOfMemory) => "store:no_memory",
            Some(C::ReadOnly) => "store:read_only",
            Some(C::OperationInterrupted) => "store:interrupted",
            Some(C::SystemIoFailure) => "store:io",
            Some(C::DatabaseCorrupt | C::NotADatabase) => "store:damaged",
            Some(C::DiskFull) => "store:disk_full",
            Some(C::CannotOpen) => "store:cant_open",
            // Another SQLite code, or none (rusqlite's own: no row, say).
            _ => "store:sqlite",
        },
        S::Compression(_) => "store:io",
        S::SchemaTooNew { .. } | S::SchemaMismatch(_) => "store:schema",
        S::Corrupt(_) => "store:corrupt",
        S::WalUnavailable => "store:wal",
        _ => "store",
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids_are_unique() {
        lodestar_log::check_ids(&[&super::CATALOGUE]).unwrap();
    }

    /// A busy store says so (X-indexer-start-retry): a plain `store`
    /// hid what the 50M gate's start-up lines were.
    #[test]
    fn a_store_error_logs_its_kind() {
        use lodestar_store::Error as S;
        use lodestar_store::rusqlite::{Error as R, ffi};
        let sqlite = |code: i32| S::Sqlite(R::SqliteFailure(ffi::Error::new(code), None));
        let kind = |e: S| super::error(&crate::Error::Store(e)).to_string();
        assert_eq!(kind(sqlite(5)), "store:busy");
        assert_eq!(kind(sqlite(6)), "store:busy", "locked");
        assert_eq!(kind(sqlite(5 | (2 << 8))), "store:busy", "an extended code");
        assert_eq!(kind(sqlite(10 | (3 << 8))), "store:io");
        assert_eq!(kind(sqlite(13)), "store:disk_full");
        assert_eq!(kind(sqlite(11)), "store:damaged");
        assert_eq!(kind(sqlite(1)), "store:sqlite");
        assert_eq!(kind(S::Sqlite(R::QueryReturnedNoRows)), "store:sqlite");
        assert_eq!(
            kind(S::Sqlite(R::IntegralValueOutOfRange(0, 1 << 40))),
            "store:row"
        );
        assert_eq!(kind(S::Corrupt("x")), "store:corrupt");
        assert_eq!(kind(S::FileListRefused), "store:row");
        assert_eq!(kind(S::Invalid("x")), "store");
    }
}
