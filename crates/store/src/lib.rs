//! The canonical store: SQLite is the source of truth (architecture §7).
//! Search indexes and hot columns are derived from it and can always be
//! rebuilt.
//!
//! Scope so far: schema and migrations, connection setup, the file-tree
//! blob codec with zstd dictionaries, batched writes and reads, source
//! provenance and the shared id sequence (§18.5), Insights counters (§7),
//! the persisted fetch queue (§5), and swarm health: scrape results,
//! per-tracker detail, history and the tracker list (§7, M4), and M5's
//! user data, API keys and reporting tables (saved searches and alerts,
//! user items, collections, searchable time per hour, the opt-in query
//! log), and durable import jobs with their batch commit ([`import`]).
//! A single [`Store`] owns the one writer connection; the pipeline's
//! writer task drives it.

mod api_keys;
mod blob_check;
pub mod claim_sigs;
pub mod claims;
mod collections;
mod compress;
pub mod filetree;
mod filter;
mod floor;
#[cfg(test)]
mod floor_tests;
pub mod history;
pub mod hold_sig;
pub mod hot;
pub mod identify_sweep;
pub mod import;
mod insights;
mod insights_days;
mod list_pending;
#[cfg(test)]
mod list_pending_tests;
pub mod memstats;
pub mod notify_log;
pub mod open;
mod pack_scan;
pub mod pair_key;
#[cfg(test)]
mod pair_tests;
pub mod pair_use;
#[cfg(test)]
mod pair_use_tests;
mod pairs;
mod queue_log;
pub mod reindex_prune;
mod reporting;
mod rules;
mod saved;
mod schema;
mod schema_check;
mod settings;
mod settings_class;
pub mod size_drops;
pub mod snapshots;
mod sources;
pub mod space;
mod subscriptions;
mod swarm;
pub mod unverified;
mod user_data;
mod user_items;
pub mod wanted;
pub mod workers;
#[cfg(test)]
mod write_lock_tests;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use lodestar_metainfo::{
    File, FileAttrs, Info, InfoHash, InfoHashV2, MetaVersion, Text, TextEncoding, archive_forms,
    archive_info, archive_safe, info_without_pieces, reads_within,
};
use rusqlite::{Connection, OptionalExtension, params};

pub use api_keys::{ApiKey, KeyCheck, KeyKind, NewApiKey};
pub use blob_check::BLOB_CHECK_KEY;
pub use collections::{Collection, CollectionItem};
pub use compress::{BOUNDED_CONTEXT, BOUNDED_FROM, BlobCodec, Codec, Compressed, KEPT_CONTEXT};
pub use filetree::{CodecError, FileTree};
pub use filter::{
    ASIDE_PIN_PREFIX, CORE_AFTER_KEY, CORE_EPOCH_KEY, CORE_FOUND_KEY, CORE_GATE_AFTER_KEY,
    CORE_GATE_CLAIMS_FAILED_KEY, CORE_GATE_CLAIMS_FAILED_SINCE_KEY, CORE_GATE_CLAIMS_KEY,
    CORE_GATE_FAILED_KEY, CORE_GATE_FAILED_SINCE_KEY, CORE_GATE_KEY, CORE_GATE_SQL,
    CORE_GATE_STALL_AFTER, CORE_HELD_KEY, CORE_JUDGED_KEY, CORE_PASS_KEY, CORE_PHASE_KEY,
    CORE_SEEN_KEY, CORE_START_KEY, CORE_UNREADABLE_KEY, CoreGate, CorePass, FLOOR_RULES,
    FilesBound, FilterHit, FilterState, Filtered, Floored, GATE_DONE, Held, HoldRow, KEPT_RULES,
    LATEST_HITS_CHUNK, LISTED, Quarantined, Refiled, SHADOW, SigAside, Tombstone,
    WORKER_FLOOR_PREFIX, held_rule, hold_rank, is_floor_hold, is_kept_hold,
};
pub use floor::{FloorSource, LISTS_GEN_KEY, PendingFloor, Settled};
pub use history::{History, trend};
pub use hot::{Col, HotColumns, NEVER, SwarmHot};
pub use insights::{
    CohortCount, Counter, Event, FUNNEL_EVENTS, HARVESTED_STAGE, RollupBy, Searchable,
    SearchableCodes, UNCLASSIFIED, log_bucket, log_bucket_bounds,
};
pub use insights_days::{
    Aggregation, CompactOptions, Compacted, InsightsState, RepairCodes, RepairOptions, Repaired,
    repair_rollups,
};
pub use list_pending::{LISTS_EPOCH_KEY, LISTS_THROUGH_KEY};
pub use pack_scan::{
    PACK_SCAN_COVERED_KEY, PACK_SCAN_DUE_KEY, PACK_SCAN_GEN_KEY, PACK_SCAN_RULES_KEY,
    PACK_SCAN_TARGET_KEY, PACK_SCAN_THROUGH_KEY, PACK_SCAN_TOP_KEY, PackScan,
};
pub use queue_log::{EPOCH_FLOOR_SETTING, QUEUE_COUNTED_SETTING};
pub use reporting::{QueryCount, QueryLogEntry, QueryLogging, Resolved};
pub use rules::{
    ClassCorrection, ClockDates, ClockDue, DatesDone, ExceptionRow, FILTER_CLOCK_DATES_KEY,
    FILTER_CLOCK_DATES_THROUGH_KEY, FILTER_CLOCK_KEY, MARK_CHUNK, MAX_ASIDE, OverrideRow,
    PACKS_APPLIED_KEYS, PACKS_SEEDED_KEY, PackSeed, PackVersionRows, RuleRow, RuleSet, ShadowEnded,
    StoredText,
};
pub use rusqlite;
pub use saved::{
    Alert, PromotedDue, SavedSearch, SavedSearchInput, SavedSearchSummary, SearchHits,
};
pub use schema::{PACKS_DEFAULTS_KEY, PACKS_FRESH_KEY, SNAPSHOT_MARGIN, latest_schema_version};
pub use settings::RawSetting;
pub use sources::{
    MAX_SOURCES, QueueDelta, QueueHolder, QueuedKey, SourceId, SourceRow, SourceSetting,
    SourceState, SourceWrites,
};
pub use subscriptions::{ListCounts, NewSubscription, Refresh, Subscription};
pub use swarm::{
    SwarmRow, SwarmUpdate, TrackerCounts, TrackerRow, TrackerSample, swarm_flags, tracker_state,
};
pub use user_items::{MAX_LABEL_CHARS, MAX_LABELS, UserItem, UserItemUpdate};

/// Bits of the `torrents.flags` column. Values are persisted: append only.
pub mod flags {
    pub const PRIVATE: i64 = 1 << 0;
    /// Has a v2 info hash (pure v2 or hybrid).
    pub const V2: i64 = 1 << 1;
    pub const HYBRID: i64 = 1 << 2;
    pub const PADDING: i64 = 1 << 3;
    pub const SYMLINKS: i64 = 1 << 4;
    /// Came from a `.torrent` import rather than the DHT.
    pub const IMPORTED: i64 = 1 << 5;
    /// First seen during crawler warm-up: `discovered_at` only means "when
    /// we first saw it" (architecture §6, `age_confidence`).
    pub const BACKFILL: i64 = 1 << 6;
    /// The file list is incomplete (bitmagnet import above its threshold).
    pub const FILES_PARTIAL: i64 = 1 << 7;
    pub const SINGLE_FILE: i64 = 1 << 8;
    /// Metainfo parsing reported warnings.
    pub const WARNINGS: i64 = 1 << 9;
    /// Only private sources (a private tracker's feed, §18.7) have reported
    /// it: never sent to public DHT lookups, trackers or scrapes. A public
    /// sighting clears it; nothing sets it on a stored public torrent.
    pub const PRIVATE_SOURCE: i64 = 1 << 10;
    /// A filter rule hides it from search (§20.3).
    pub const HIDDEN: i64 = 1 << 11;
    /// A filter rule demotes it in ranking.
    pub const DEMOTED: i64 = 1 << 12;
    /// A filter rule flagged it for review.
    pub const FLAGGED: i64 = 1 << 13;
    /// Its info-derived columns came from a remote worker and haven't been
    /// re-verified (WK-9): `PRIVATE` (the dict's BEP 27 bit) is the
    /// worker's word, so every privacy gate treats the row as private.
    /// Nothing clears it until WK-13's re-verification does (a complete
    /// row is never rewritten by a later commit), which errs closed.
    pub const REMOTE_UNVERIFIED: i64 = 1 << 14;
    /// Waiting to be judged by today's filter (a `list_pending` row): it's
    /// under a hash a dropping list added, or was written by an engine
    /// older than the store's lists. Nothing serves it
    /// ([`crate::Store::serves`]) until the judgment clears the bit or
    /// holds the torrent.
    pub const LIST_PENDING: i64 = 1 << 15;
    /// Its filter marks came from a rule judged only at commit (SP-3's
    /// rate, SP-4's original), or from before V18, so the re-judge of
    /// stored torrents ([`crate::Store::set_rejudged_at`]) keeps them,
    /// adding what today's rules give, and never clears one.
    pub const MARKS_KEPT: i64 = 1 << 16;
    /// What the info dict alone says ([`crate::Prepared::flags`]): a check
    /// of a remote row ([`crate::Store::settle_remote`]) compares these.
    pub const FROM_DICT: i64 = PRIVATE | V2 | HYBRID | PADDING | SYMLINKS | SINGLE_FILE | WARNINGS;
    /// What this server sets on a row, whatever its dict says: never a
    /// difference in such a check.
    pub const SET_HERE: i64 = IMPORTED
        | BACKFILL
        | FILES_PARTIAL
        | PRIVATE_SOURCE
        | HIDDEN
        | DEMOTED
        | FLAGGED
        | REMOTE_UNVERIFIED
        | LIST_PENDING
        | MARKS_KEPT;
    /// What no reader serves ([`crate::Store::serves`]): a row with any of
    /// these bits isn't shown, sent or indexed.
    pub const UNSERVED: i64 = LIST_PENDING;
    /// What every §18.7 privacy gate (scrapes, cache lookups, ENR-1, Send
    /// to client) refuses: a BEP 27 private torrent, a private source's
    /// find, or a remote row whose `PRIVATE` isn't verified yet.
    pub const PRIVACY: i64 = PRIVATE | PRIVATE_SOURCE | REMOTE_UNVERIFIED;
}

#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    Sqlite(rusqlite::Error),
    Codec(CodecError),
    Compression(io::Error),
    SchemaTooNew {
        found: i64,
        supported: i64,
    },
    Corrupt(&'static str),
    /// All 64 source ids are taken.
    TooManySources,
    /// A value the store refuses (empty name, malformed label, out-of-range
    /// hit); says which rule.
    Invalid(&'static str),
    /// A row the call names doesn't exist (say, adding an unknown torrent
    /// to a collection).
    NotFound(&'static str),
    /// Adding would pass a cap the store keeps (say, the number of
    /// collections, or a collection's entries); says which. Nothing was
    /// written.
    Full(&'static str),
    /// An import batch for a job that isn't running (paused, blocked,
    /// finished, or not reading): nothing was written, and the batch is
    /// sent again after the job resumes. Unlike a sequence gap, it isn't
    /// a fault.
    ImportNotRunning,
    /// Your corrections or classification rules changed since a batch that
    /// holds a stored torrent read them ([`WriteBatch::holds_gen`]):
    /// that write wrote nothing, and the caller judges it again.
    CorrectionsMoved,
    /// A usenet item met a promote or verify path: nothing verifies one
    /// (UN-0, `unverified::Network::Usenet`).
    NeverVerified,
    /// SQLite kept another journal mode when asked for WAL: its VFS has no
    /// shared memory (X-store-wal-nits). The store refuses to open rather
    /// than run without it.
    WalUnavailable,
    /// A stored file list this build won't decode: over metainfo's limits
    /// (files, depth, a path's bytes, or its totals over every file path
    /// and symlink target), over the decompression cap, or unreadable.
    /// Only that row's file list is refused: a reader walking many rows
    /// skips it, and a request that needs it answers with an error.
    FileListRefused,
    /// The database holds a table, index, trigger or view that this
    /// build's migrations don't define for its schema version, or lacks
    /// one they do; says which kind. The store refuses to open it.
    SchemaMismatch(&'static str),
    /// A migration's snapshot wouldn't fit: `needed` bytes (the snapshot
    /// and [`SNAPSHOT_MARGIN`]) on the disk that holds `dir`, which has
    /// `free`. The store refuses to open, with nothing written, rather
    /// than fill the disk.
    NoSpaceForSnapshot {
        dir: std::path::PathBuf,
        needed: u64,
        free: u64,
    },
    /// The call panicked (a bug), and whoever made it caught that: nothing
    /// it had open was committed.
    Panicked,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Sqlite(e) if self.is_busy() => write!(
                f,
                "the store is busy ({e}): another connection or program is using it. Nothing is \
                 wrong with the store; try again shortly. If this keeps happening, check that \
                 the data folder isn't on a network share or under /mnt/user."
            ),
            Error::Sqlite(e) => write!(f, "sqlite: {e}"),
            Error::Codec(e) => e.fmt(f),
            Error::Compression(e) => write!(f, "compression: {e}"),
            Error::SchemaTooNew { found, supported } => write!(
                f,
                "database schema v{found} is newer than this build supports (v{supported})"
            ),
            Error::Corrupt(what) => write!(f, "corrupt store: {what}"),
            Error::TooManySources => write!(f, "all {MAX_SOURCES} source ids are in use"),
            Error::Invalid(what) => write!(f, "invalid: {what}"),
            Error::NotFound(what) => write!(f, "not found: {what}"),
            Error::Full(what) => write!(f, "over a limit: {what}"),
            Error::ImportNotRunning => write!(f, "the import job isn't taking batches"),
            Error::CorrectionsMoved => write!(f, "a correction changed since it was read"),
            Error::NeverVerified => write!(f, "a usenet item is never verified"),
            Error::WalUnavailable => write!(
                f,
                "the data folder can't use SQLite's WAL journal: keep it on a local disk, not a network share"
            ),
            Error::FileListRefused => {
                write!(f, "a stored file list is over its limits or unreadable")
            }
            Error::SchemaMismatch(kind) => write!(
                f,
                "the database's schema isn't this build's (an unexpected or missing {kind}); \
                 it was not opened"
            ),
            Error::NoSpaceForSnapshot { dir, needed, free } => write!(
                f,
                "this version migrates the store, and keeps a copy of it first so the update \
                 can be rolled back: that needs {} MiB free on the disk that holds {}, which \
                 has {} MiB. Nothing was changed. Free up space on that disk, then start \
                 Lodestar again",
                needed.div_ceil(1 << 20),
                dir.display(),
                free >> 20
            ),
            Error::Panicked => write!(f, "an internal error stopped this step"),
        }
    }
}

impl Error {
    /// Whether another connection's lock refused this call (SQLite busy or
    /// locked): nothing is wrong with the store, and the same call can be
    /// tried again once that connection lets go.
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Error::Sqlite(e) if matches!(
                e.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
            )
        )
    }

    /// Whether this is a fault in the one row a read named, not in the
    /// store: a value that doesn't decode (a file list this build refuses,
    /// a blob or column this build can't read, an out-of-range code). The
    /// same read fails the same way every time, so a reader walking many
    /// rows passes that row by instead of retrying it (SEARCH-03). Busy,
    /// I/O (`Compression` included) and SQLite's own corruption errors
    /// aren't row faults: they can pass, or concern the whole file.
    pub fn is_row_fault(&self) -> bool {
        match self {
            // Not `Compression`: the store turns any I/O error into it, and
            // a decompression failure is already `FileListRefused`.
            Error::Codec(_) | Error::Corrupt(_) | Error::FileListRefused => true,
            Error::Sqlite(e) => matches!(
                e,
                rusqlite::Error::FromSqlConversionFailure(..)
                    | rusqlite::Error::IntegralValueOutOfRange(..)
                    | rusqlite::Error::InvalidColumnType(..)
                    | rusqlite::Error::Utf8Error(..)
            ),
            _ => false,
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Sqlite(e) => Some(e),
            Error::Codec(e) => Some(e),
            Error::Compression(e) => Some(e),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Sqlite(e)
    }
}

impl From<CodecError> for Error {
    fn from(e: CodecError) -> Self {
        Error::Codec(e)
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Compression(e)
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What [`Store::issued`] reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Issued {
    /// The highest torrent id ever issued (`id_seq`, or the rowid
    /// sequence if that's higher).
    pub id: i64,
    /// The highest `reindex_log` seq ever issued.
    pub reindex_seq: i64,
    /// The highest torrent id stored now.
    pub stored: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreConfig {
    /// SQLite `mmap_size`; size it to available RAM.
    pub mmap_size: u64,
    /// zstd level for blobs. Writes are tens per second, so a high level
    /// costs little and buys size.
    pub compression_level: i32,
    /// Keep the info dictionary minus `pieces` (off by default, §3).
    pub archive_raw: bool,
    /// The key of this store's pair records ([`pair_key`]): `None` takes
    /// the one the process installed ([`pair_key::install`]).
    pub pair_key: Option<pair_key::PairKey>,
}

impl Default for StoreConfig {
    fn default() -> Self {
        StoreConfig {
            mmap_size: 256 << 20,
            compression_level: 19,
            archive_raw: false,
            pair_key: None,
        }
    }
}

/// A torrent to insert from its parsed info dict. [`Store::write`]
/// prepares it in the transaction; the pipeline prepares ahead with a
/// [`Preparer`] and commits a [`PreparedTorrent`] instead.
#[derive(Debug, Clone, Copy)]
pub struct NewTorrent<'a> {
    pub info: &'a Info,
    /// The raw info dictionary, needed only when `archive_raw` is on.
    pub raw_info: Option<&'a [u8]>,
    pub discovered_at: i64,
    pub metadata_at: i64,
    /// Provenance flags the metainfo can't know ([`flags::IMPORTED`],
    /// [`flags::BACKFILL`], [`flags::FILES_PARTIAL`]).
    pub extra_flags: i64,
    /// The source that found it. An existing torrent gains this source's
    /// bit in `sources`.
    pub source: SourceId,
}

/// Everything a torrent's rows hold that comes from its info dict: the
/// derived columns, the compressed file-tree blob and (when archiving)
/// the dict minus `pieces`. `extra` is always `None` from a local
/// prepare, and a commit doesn't write it. Built off the writer by a
/// [`Preparer`] ("prepare", §19.4) and owned, so it can cross a thread or
/// a network; `pieces` is never in it (§3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    /// The v1 hash, or the truncated v2 hash for a pure v2 torrent.
    pub info_hash: InfoHash,
    pub info_hash_v2: Option<InfoHashV2>,
    pub name: String,
    /// Raw name bytes and their encoding id, when the name isn't plain
    /// UTF-8.
    pub name_raw: Option<(Vec<u8>, u8)>,
    /// The torrent's legacy encoding id ([`Info::legacy_encoding`]), UTF-8
    /// included, where it was read from the info dict; `None` otherwise
    /// (an import with no dict).
    pub legacy_enc: Option<u8>,
    pub size: u64,
    pub piece_len: u64,
    pub piece_count: u64,
    /// Files excluding padding.
    pub file_count: u64,
    pub info_size: u64,
    /// Flags derived from the info dict alone.
    pub flags: i64,
    pub files: Compressed,
    pub extra: Option<Vec<u8>>,
    pub raw: Option<Vec<u8>>,
    /// What enrichment derived, when the preparer ran it.
    pub enrichment: Option<Enriched>,
}

/// What enrichment derived for a torrent (§6 "Parsed release",
/// "Classification"): the hot columns plus an opaque record whose format
/// belongs to the enrichment code (`torrent_parsed`). `version` says which
/// code wrote it (`torrent_parsed.parser_ver`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enriched {
    pub version: i64,
    pub content_type: u8,
    pub junk_score: u8,
    /// The packed composition (`torrents.comp`).
    pub comp: Vec<u8>,
    pub data: Vec<u8>,
}

impl Prepared {
    /// The torrent's legacy encoding: [`Prepared::legacy_enc`] where it
    /// holds one, else its raw name's ([`legacy_of`]). `None` where neither
    /// gives one. Its file tree is compressed here, so its encoding isn't
    /// read: [`Store::legacy_encoding`] reads it for a stored row, and a
    /// commit records the legacy encoding a prepared row carries.
    pub fn legacy_encoding(&self) -> Option<TextEncoding> {
        legacy_of(
            self.legacy_enc.map(i64::from),
            self.name_raw.as_ref().map(|(_, e)| i64::from(*e)),
            TextEncoding::UTF8,
        )
    }

    /// Every 20-byte hash the swarm announces under: the primary hash,
    /// plus the truncated v2 hash of a hybrid.
    pub fn swarm_hashes(&self) -> impl Iterator<Item = InfoHash> + '_ {
        let v2 = self
            .info_hash_v2
            .map(|h| h.truncated())
            .filter(|t| *t != self.info_hash);
        std::iter::once(self.info_hash).chain(v2)
    }
}

/// [`Preparer::measure_files`]'s refusal of a tree within metainfo's limits
/// but over the caller's components or path-byte budget, including one
/// whose directories alone are more than the components left
/// ([`filetree::MORE_DIRS`] inside `shape`).
pub const OVER_BUDGET: &str = "file tree over its budget";

/// Builds [`Prepared`] records with the store's blob dictionaries, away
/// from the writer connection.
#[derive(Debug)]
pub struct Preparer {
    codec: BlobCodec,
    archive_raw: bool,
}

impl Preparer {
    /// A preparer from one file-tree dictionary's id and bytes, wherever
    /// they came from: the store on the coordinator, or the snapshot a
    /// remote worker was sent (§19.4, WK-8). New blobs are compressed with
    /// it and name its id; `None` compresses without a dictionary. With
    /// the store's active dictionary, its level and its `archive_raw`, it
    /// prepares exactly what [`Store::preparer`] does, but for a file list
    /// over [`BOUNDED_FROM`]: away from the store, compressing one
    /// is always bounded ([`BOUNDED_CONTEXT`]) and uses no
    /// dictionary.
    pub fn from_dict(dict: Option<(i64, Vec<u8>)>, level: i32, archive_raw: bool) -> Preparer {
        let mut codec = BlobCodec::new(level);
        let active = dict.map(|(id, bytes)| {
            codec.add_dict(id, bytes);
            id
        });
        codec.set_active(active);
        Preparer {
            codec: codec.bounded(),
            archive_raw,
        }
    }

    /// A new preparer with this one's dictionaries and level, and nothing of
    /// what it was doing.
    pub fn renewed(&self) -> Preparer {
        Preparer {
            codec: self.codec.fork(),
            archive_raw: self.archive_raw,
        }
    }

    /// The dictionary new blobs name, if any.
    pub fn dict_id(&self) -> Option<i64> {
        self.codec.active()
    }

    /// Whether a blob naming dictionary `id` can be read (and stored:
    /// [`Store::write`] refuses a blob naming one it doesn't know).
    pub fn has_dict(&self, id: i64) -> bool {
        self.codec.has_dict(id)
    }

    /// Decodes a file-tree blob prepared elsewhere (a remote worker's,
    /// WK-9), refusing one that decompresses to more than `max` bytes, or
    /// whose [`filetree::shape`] (read before any path is built) is over
    /// metainfo's limits (depth, files, a path's bytes, which bounds each
    /// name's too) or over
    /// the caller's budgets: `max_components` path components and
    /// `max_path_bytes` bytes of paths in all, which is what decoding
    /// copies. Also returns how many bytes it decompressed to, and the
    /// shape.
    pub fn decode_files(
        &self,
        blob: &Compressed,
        max: usize,
        max_components: u64,
        max_path_bytes: u64,
    ) -> Result<(FileTree, usize, filetree::Shape)> {
        let (raw, shape) = self.measure_files(blob, max, max_components, max_path_bytes)?;
        Ok((filetree::decode(&raw)?, raw.len(), shape))
    }

    /// The first half of [`decode_files`](Self::decode_files): the blob
    /// decompressed and its shape checked, with no path built. A caller
    /// that budgets decoding charges the shape here, then decodes
    /// (`filetree::decode`), so a blob that passes its shape and then fails
    /// to decode still costs what decoding it built. It reads only the
    /// shape ([`filetree::shape`]) and builds no path, refusals included.
    pub fn measure_files(
        &self,
        blob: &Compressed,
        max: usize,
        max_components: u64,
        max_path_bytes: u64,
    ) -> Result<(Vec<u8>, filetree::Shape)> {
        let raw = self
            .codec
            .decompress_capped(blob.codec, blob.dict_id, &blob.data, max)?;
        let limits = lodestar_metainfo::Limits::DEFAULT;
        // Each directory is at least one component: more than the budget
        // is refused before the shape reserves anything for them.
        let max_dirs = usize::try_from(max_components).unwrap_or(usize::MAX);
        // More directories than components left is the caller's budget
        // running out, not a limit: say so (WK-9b).
        let shape = match filetree::shape(&raw, max_dirs, limits.max_files) {
            Err(CodecError::Corrupt(filetree::MORE_DIRS)) => {
                return Err(Error::Corrupt(OVER_BUDGET));
            }
            other => other?,
        };
        within_path_limits(&shape)?;
        if shape.components > max_components || shape.path_bytes > max_path_bytes {
            return Err(Error::Corrupt(OVER_BUDGET));
        }
        // A blob a local prepare couldn't have written: one with link
        // targets, or a tree tagged UTF-8 with a name that isn't. Both are
        // read by the shape pass, which builds no path.
        if shape.link_depth > 0 || shape.invalid_utf8 {
            return Err(Error::Corrupt("file tree not as prepared"));
        }
        Ok((raw, shape))
    }

    /// Whether raw info dicts are kept (`archive_raw`).
    pub fn archive_raw(&self) -> bool {
        self.archive_raw
    }

    /// `raw_info` is the info dict as fetched; it's kept (minus `pieces`)
    /// only when archiving is on.
    pub fn prepare(&mut self, info: &Info, raw_info: Option<&[u8]>) -> Result<Prepared> {
        prepare(&mut self.codec, self.archive_raw, info, raw_info)
    }
}

/// Refuses a file tree with a path deeper or longer than metainfo allows,
/// which no writer stores: checked before anything decodes it.
pub(crate) fn within_path_limits(shape: &filetree::Shape) -> Result<()> {
    let limits = lodestar_metainfo::Limits::DEFAULT;
    if shape.depth > limits.max_path_depth || shape.longest_path > limits.max_path_bytes as u64 {
        return Err(Error::Corrupt("file tree over its limits"));
    }
    Ok(())
}

/// Decodes a stored file-tree blob read from this store: decompressed
/// within [`compress::MAX_DECOMPRESSED`], its [`filetree::Shape`] read
/// before any path is built and held to the limits metainfo puts on every
/// list it parses (file count, path depth and length, and its totals over
/// every file path and symlink target). Any refusal is
/// [`Error::FileListRefused`], for that row alone.
pub(crate) fn local_files(
    codec: &mut BlobCodec,
    codec_id: i64,
    dict_id: Option<i64>,
    data: &[u8],
) -> Result<FileTree> {
    let codec_id = Codec::from_id(codec_id).ok_or(Error::FileListRefused)?;
    let raw = codec
        .decompress(codec_id, dict_id, data)
        .map_err(|_| Error::FileListRefused)?;
    let limits = lodestar_metainfo::Limits::DEFAULT;
    // Every directory lies on some file's path, so there are no more of
    // them than the paths' components.
    let shape = filetree::shape(&raw, limits.max_total_path_segments, limits.max_files)
        .map_err(|_| Error::FileListRefused)?;
    if within_path_limits(&shape).is_err()
        || shape.link_depth > limits.max_path_depth
        || shape.link_longest > limits.max_path_bytes as u64
        || shape.listed_components > limits.max_total_path_segments as u64
        || shape.listed_bytes > limits.max_total_path_bytes as u64
    {
        return Err(Error::FileListRefused);
    }
    let mut tree = filetree::decode(&raw).map_err(|_| Error::FileListRefused)?;
    // As `prepare` stores them, whatever the row holds.
    for f in &mut tree.files {
        f.symlink_target = None;
    }
    Ok(tree)
}

/// Held hashes or stored torrents [`Store::sweep_held_stored`] reads per
/// transaction.
pub const SWEEP_BATCH: usize = 2_000;

/// How many stored torrents the start-up sweep's walk by torrent reads in
/// the time its walk by held hash takes over one held hash (its deletes'
/// seeks, its partners, and the unverified items and candidates under it):
/// what [`Store::sweep_held_stored`] weighs the two sides by.
pub(crate) const HELD_WEIGHT: u64 = 16;

/// The hold tables [`Store::sweep_held_stored`] walks, besides the
/// floor-marked lists.
const SWEPT_TABLES: [&str; 3] = ["cs_hashes", "tombstones", "quarantine"];

/// Whether a hash is in one of [`SWEPT_TABLES`]. The walks by row check
/// the floor-marked lists, and the hashes paired with a held one, from the
/// sets they're given.
const SWEPT_HELD: &str = "SELECT EXISTS (SELECT 1 FROM tombstones WHERE hash = ?1)
         OR EXISTS (SELECT 1 FROM quarantine WHERE hash = ?1)
         OR EXISTS (SELECT 1 FROM cs_hashes WHERE hash = ?1)";

/// What [`Store::sweep_held_stored`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Swept {
    /// The unverified items and import candidates it deleted.
    pub unstored: usize,
    /// The stored torrents it deleted.
    pub deleted: Vec<i64>,
    /// It walked the stored torrents (there were fewer of them than held
    /// hashes), not the held hashes.
    pub by_torrent: bool,
}

/// A prepared torrent to commit, with its provenance.
#[derive(Debug, Clone, Copy)]
pub struct PreparedTorrent<'a> {
    pub torrent: &'a Prepared,
    pub discovered_at: i64,
    pub metadata_at: i64,
    /// Provenance flags; see [`NewTorrent::extra_flags`].
    pub extra_flags: i64,
    pub source: SourceId,
    /// The info dict was fetched and verified, so it can replace the file
    /// list of a `FILES_PARTIAL` import.
    pub verified: bool,
}

/// Everything one writer transaction commits (§7 write path): torrents
/// plus the Insights counters accumulated since the last flush.
#[derive(Debug, Clone, Copy, Default)]
pub struct WriteBatch<'a> {
    pub torrents: &'a [NewTorrent<'a>],
    /// Torrents prepared ahead, inserted after `torrents`.
    pub prepared: &'a [PreparedTorrent<'a>],
    /// Rediscoveries of stored torrents, applied after the inserts.
    pub touches: &'a [Touch],
    pub counters: &'a [Counter],
    pub cohorts: &'a [CohortCount],
    /// The saved fetch queue's rows whose keys `cohorts` counts as found or
    /// ended: written with them, so a crash leaves both at one moment.
    pub queue: QueueDelta<'a>,
    pub events: &'a [Event],
    /// Torrents a filter rule acted on (§20.3), recorded with the batch.
    pub filtered: &'a [Filtered<'a>],
    /// Scrape results, applied after the touches.
    pub swarm: &'a [SwarmUpdate],
    /// The worker that prepared each of `prepared`, in order (WK-12,
    /// §19.4): the authenticated session's id, 0 for the built-in worker.
    /// May be empty when every one is the built-in worker's; otherwise as
    /// long as `prepared`, or the write is refused with nothing written. A remote
    /// worker's new row, or the partial import its record upgrades, is
    /// recorded in `torrent_worker` in this transaction
    /// ([`workers`](crate::workers)).
    pub prepared_by: &'a [u32],
    /// The classification-rules generation the batch's enrichment was
    /// made under (§20.9). If it has changed since, the torrents are
    /// written but marked for enriching again ([`Written::stale_class`]).
    pub class_gen: Option<i64>,
    /// The classification generation your corrections were read at, when
    /// `filtered` holds a torrent already stored: if it has changed since,
    /// nothing is written ([`Error::CorrectionsMoved`]) and the caller
    /// reads them again. `None` skips the check.
    pub holds_gen: Option<i64>,
    /// The lists epoch ([`list_pending::LISTS_EPOCH_KEY`]) of the engine
    /// that judged the batch's torrents, read before it judged them; `None`
    /// counts as an engine that saw no list change. When the store's lists
    /// moved past it, what the batch stores is put aside until today's
    /// filter judges it ([`flags::LIST_PENDING`]).
    pub lists_epoch: Option<i64>,
    /// The core epoch ([`CORE_EPOCH_KEY`]: a change to your rules, the
    /// packs or the core switches moves it) of the engine that judged the
    /// batch's torrents, read before it judged them. When the store's has
    /// moved past it, what the batch stores is put aside until today's
    /// filter judges it ([`flags::LIST_PENDING`]). `None` skips the check.
    pub core_epoch: Option<i64>,
    /// The payload signature of torrents `filtered` quarantines, by any of
    /// their swarm hashes ([`hold_sig::of_files`]): the hold keeps it until
    /// its name is purged. Only the writer's own judgement of a file list
    /// this node verified gives one; a hold written without one keeps the
    /// signature its row already has, and takes none from what's stored.
    pub hold_sigs: &'a [([u8; 20], hold_sig::Payload)],
}

/// A stored torrent seen again: its swarm hash, the sources (a bitset)
/// that saw it, when, and whether any of them is public.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Touch {
    pub hash: InfoHash,
    pub sources: u64,
    /// Unix seconds; moves `last_seen_at` forward, at most hourly.
    pub at: i64,
    /// A public sighting clears [`flags::PRIVATE_SOURCE`].
    pub public: bool,
}

/// `last_seen_at` is written through to SQLite at most this often per
/// torrent; the hot column has the exact value (§16, M4).
pub const LAST_SEEN_WRITE_EVERY: i64 = 3600;

/// What [`Store::write`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    /// One per torrent, in order.
    pub torrents: Vec<Inserted>,
    /// One per prepared torrent, in order.
    pub prepared: Vec<Inserted>,
    /// One per touch: the torrent's id, or `None` if it isn't stored.
    pub touched: Vec<Option<i64>>,
    /// One per swarm update: `false` when the torrent was deleted.
    pub swarm: Vec<bool>,
    /// The classification rules changed since the batch was enriched: its
    /// torrents are marked for background enrichment.
    pub stale_class: bool,
    /// Stored torrents a held decision in `filtered` covers, deleted with
    /// the hold. Ids are never reused, so hot-column slots left behind are
    /// never read again.
    pub deleted: Vec<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inserted {
    New(i64),
    /// Already stored under one of its swarm hashes.
    Existing(i64),
    /// Not written: every source that found it is disabled or purged
    /// (SRC-14b). A fetch that was on its way when its source stopped
    /// mustn't put back what a purge removes. Nothing about it is
    /// stored, so a live source finding it later stores it as new (once
    /// the fetch pool's memory of recent fetches has let it go).
    ///
    /// Only [`WriteBatch::prepared`], the pipeline's fetches, is checked
    /// this way; [`Store::insert`] and `WriteBatch::torrents` (imports)
    /// never return it.
    Refused,
    /// Not written: one of its swarm hashes is held (a tombstone, a
    /// quarantine row or the floor), read in the write's own transaction,
    /// so a hold written since the batch was judged still keeps it out.
    /// Both [`WriteBatch::prepared`] and `WriteBatch::torrents` (and so
    /// [`Store::insert`]) return it.
    Held,
}

impl Inserted {
    /// The torrent's id.
    ///
    /// # Panics
    /// On [`Inserted::Refused`] or [`Inserted::Held`]: read a write that
    /// can meet either with [`stored`](Self::stored).
    pub fn id(self) -> i64 {
        self.stored()
            .expect("refused or held; read it with stored()")
    }

    /// The torrent's id; `None` when it was [`Refused`](Inserted::Refused)
    /// or [`Held`](Inserted::Held).
    pub fn stored(self) -> Option<i64> {
        match self {
            Inserted::New(id) | Inserted::Existing(id) => Some(id),
            Inserted::Refused | Inserted::Held => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentRow {
    pub id: i64,
    pub info_hash: InfoHash,
    pub info_hash_v2: Option<InfoHashV2>,
    pub name: String,
    /// Raw name bytes when they aren't plain UTF-8.
    pub name_raw: Option<Text>,
    pub size: u64,
    pub piece_len: u64,
    pub piece_count: u64,
    /// Files excluding padding.
    pub file_count: u64,
    pub info_size: u64,
    pub flags: i64,
    pub discovered_at: i64,
    pub metadata_at: i64,
    pub last_seen_at: i64,
    /// Bitset over [`SourceId`]s; 0 for torrents stored before provenance.
    pub sources: u64,
    pub first_source: Option<SourceId>,
}

const FILE_DICT_SETTING: &str = "file_dict";

/// The writer connection plus blob codec.
#[derive(Debug)]
pub struct Store {
    conn: Connection,
    codec: BlobCodec,
    config: StoreConfig,
    /// A WAL scrub after a delete couldn't finish (a reader held an old
    /// snapshot): the next delete or purge tries again. When another
    /// connection's purge finishes the scrub (they share the WAL), this
    /// stays true until this store's next delete. That's harmless: it
    /// costs one extra checkpoint.
    scrub_pending: bool,
    /// The database file, for its migration snapshots ([`snapshots`]);
    /// `None` in memory and on read-only connections.
    path: Option<PathBuf>,
    /// How far each snapshot was checked by [`Store::purge_snapshots`].
    snapshot_marks: snapshots::Marks,
    /// Archive copies this connection's open dropped ([`blob_check`]).
    copies_dropped: u64,
    /// The always-adult sources whose finds a write marks for the
    /// backfill ([`Store::set_adult_mark`]).
    adult_mark: AdultMark,
}

/// The sources whose every find is classified adult (X-source-adult), and
/// the content-type code that class is stored as. The store knows neither
/// on its own: the pipeline sets them ([`Store::set_adult_mark`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AdultMark {
    /// A bitset over [`SourceId`]s. Empty: nothing is marked.
    pub sources: u64,
    pub content_type: u8,
}

impl Store {
    /// The database file and the config this store was opened with, to
    /// open another connection to it; `None` in memory.
    pub fn reopen_args(&self) -> Option<(PathBuf, StoreConfig)> {
        self.path.clone().map(|p| (p, self.config.clone()))
    }

    pub fn open(path: impl AsRef<Path>, config: StoreConfig) -> Result<Store> {
        let path = path.as_ref();
        let conn = Connection::open(path)?;
        Store::init(conn, Some(path), config)
    }

    /// A private in-memory database, for tests.
    pub fn open_in_memory(config: StoreConfig) -> Result<Store> {
        Store::init(Connection::open_in_memory()?, None, config)
    }

    /// A read-only connection beside the writer, for status and query
    /// handlers (WAL lets readers run alongside it). It can't migrate, so
    /// the schema must already be this build's.
    pub fn open_reader(path: impl AsRef<Path>, config: StoreConfig) -> Result<Store> {
        let conn = open::open_file(path.as_ref(), open::Access::ReadOnly, schema::BUSY_TIMEOUT)?;
        conn.pragma_update(None, "mmap_size", config.mmap_size as i64)?;
        schema::check_current(&conn)?;
        if let Some(key) = &config.pair_key {
            pair_key::register(&conn, Some(key.clone()))?;
            pair_key::verify(&conn, open::Access::ReadOnly, Some(key))?;
        }
        Store::load(conn, config)
    }

    /// The store's settings and a check of its schema
    /// ([`open::checked`]) come before anything else reads or writes the
    /// file; the schema is checked again once migrated.
    fn init(conn: Connection, path: Option<&Path>, config: StoreConfig) -> Result<Store> {
        conn.busy_timeout(schema::BUSY_TIMEOUT)?;
        let mut conn = open::checked(conn, open::Access::ReadWrite)?;
        let key = pair_key::resolve(config.pair_key.as_ref(), path);
        pair_key::register(&conn, key.clone())?;
        // No key: refused before a migration could write anything.
        if key.is_none() {
            pair_key::verify(&conn, open::Access::ReadWrite, None)?;
        }
        schema::configure(&conn, config.mmap_size)?;
        schema::migrate(&mut conn, path)?;
        schema_check::check(&conn)?;
        pair_key::verify(&conn, open::Access::ReadWrite, key.as_ref())?;
        #[cfg(debug_assertions)]
        settings_class::check_writes(&conn)?;
        let mut store = Store::load(conn, config)?;
        store.copies_dropped = blob_check::run(&mut store.conn, &mut store.codec)?;
        store.path = path.map(Path::to_path_buf);
        Ok(store)
    }

    fn load(conn: Connection, config: StoreConfig) -> Result<Store> {
        let mut codec = BlobCodec::new(config.compression_level);
        {
            let mut stmt = conn.prepare("SELECT id, data FROM zstd_dicts")?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)))?;
            for row in rows {
                let (id, data) = row?;
                codec.add_dict(id, data);
            }
        }
        let active: Option<i64> = conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [FILE_DICT_SETTING],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = active {
            active_dict_present(&conn, id)?;
        }
        codec.set_active(active);
        Ok(Store {
            conn,
            codec,
            config,
            scrub_pending: false,
            path: None,
            snapshot_marks: Default::default(),
            copies_dropped: 0,
            adult_mark: AdultMark::default(),
        })
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    pub fn active_file_dict(&self) -> Option<i64> {
        self.codec.active()
    }

    /// Inserts torrents in one transaction; see [`Store::write`].
    pub fn insert(&mut self, batch: &[NewTorrent<'_>]) -> Result<Vec<Inserted>> {
        Ok(self
            .write(&WriteBatch {
                torrents: batch,
                ..WriteBatch::default()
            })?
            .torrents)
    }

    /// Which sources are always adult, for this connection's writes. Each
    /// [`Store::write`] and [`Store::promote`] then marks for background
    /// enrichment (`parser_ver = 0`), in its own transaction, every row it
    /// stores or touches that one of them has found and that isn't stored
    /// as `content_type` yet. The pipeline classifies those rows as adult
    /// in a second transaction; if that never commits (a crash, an error),
    /// the backfill finds the mark and does the same.
    pub fn set_adult_mark(&mut self, mark: AdultMark) {
        self.adult_mark = mark;
    }

    /// A [`Preparer`] using this store's blob dictionaries.
    pub fn preparer(&self) -> Preparer {
        Preparer {
            codec: self.codec.fork(),
            archive_raw: self.config.archive_raw,
        }
    }

    /// Commits a batch in one transaction. Torrents already stored under any
    /// of their swarm hashes (v1 or truncated v2) keep their data and only
    /// gain the new source's bit. New torrents take their ids from the
    /// shared sequence. Touches add source bits to stored torrents. Counters
    /// are added to what's stored.
    ///
    /// `Error::Invalid`, with nothing written, for a `REMOTE_UNVERIFIED`
    /// row without its remote worker: an import row carrying the bit, or a
    /// prepared row carrying it whose `prepared_by` entry is 0 or missing
    /// (WK-12's rail).
    pub fn write(&mut self, batch: &WriteBatch<'_>) -> Result<Written> {
        let Store {
            conn,
            codec,
            config,
            scrub_pending: _,
            path: _,
            snapshot_marks: _,
            copies_dropped: _,
            adult_mark,
        } = self;
        let adult_mark = *adult_mark;
        let own: Vec<Prepared> = batch
            .torrents
            .iter()
            .map(|t| prepare(codec, config.archive_raw, t.info, t.raw_info))
            .collect::<Result<_>>()?;
        if !batch.prepared_by.is_empty() && batch.prepared_by.len() != batch.prepared.len() {
            return Err(Error::Invalid("prepared_by must match prepared"));
        }
        // A remote worker's row always records its worker (WK-12), so
        // purge-by-worker reaches every one and the unattributed purge's
        // single pass stays complete. Checked on every path before
        // anything is written: an import never carries the bit, and a
        // prepared row carrying it needs its worker in `prepared_by`.
        for (t, p) in batch.torrents.iter().zip(&own) {
            workers::check_import(p, t.extra_flags)?;
        }
        for (i, pt) in batch.prepared.iter().enumerate() {
            workers::check_attributed(pt, batch.prepared_by.get(i).copied().unwrap_or(0))?;
        }
        let tx = begin_write(conn)?;
        if let Some(g) = batch.holds_gen
            && rules::class_gen(&tx)? != g
        {
            return Err(Error::CorrectionsMoved);
        }
        let max_before = blob_check::max_id(&tx)?;
        // What the floor-marked lists hold now, for `is_held`: a list
        // version applied after this batch was judged keeps it out.
        floor::sync_lists(&tx)?;
        // Disabled and purged sources' bits are never written (SRC-14b):
        // read once, in the write's transaction, so a purge (which
        // disables first) and this batch can't interleave.
        let stopped = sources::stopped_mask(&tx)?;
        let finders = finders_in(batch.touches, stopped);
        let mut out = Vec::with_capacity(batch.torrents.len());
        for (t, p) in batch.torrents.iter().zip(&own) {
            let pt = PreparedTorrent {
                torrent: p,
                discovered_at: t.discovered_at,
                metadata_at: t.metadata_at,
                extra_flags: t.extra_flags,
                source: t.source,
                verified: t.raw_info.is_some(),
            };
            if locally_verified(&pt) {
                let hs: Vec<[u8; 20]> = pt.torrent.swarm_hashes().map(|h| h.0).collect();
                pairs::record(&tx, &hs)?;
            }
            // Under a held hash, nothing is stored: as for a prepared
            // torrent below.
            if is_held(&tx, pt.torrent.swarm_hashes())? {
                if locally_verified(&pt) {
                    let hs: Vec<[u8; 20]> = pt.torrent.swarm_hashes().map(|h| h.0).collect();
                    // Nothing stays stored under a hash the hold now covers.
                    let extended = floor::hold_pair(&tx, &hs)?;
                    delete_stored_under(&tx, &extended)?;
                }
                out.push(Inserted::Held);
                continue;
            }
            out.push(commit_one(&tx, codec, &pt)?.0);
        }
        let mut prepared = Vec::with_capacity(batch.prepared.len());
        for (i, pt) in batch.prepared.iter().enumerate() {
            let (inserted, theirs) = commit_live(&tx, codec, pt, stopped, &finders)?;
            if theirs && let Some(&worker) = batch.prepared_by.get(i) {
                workers::record(&tx, inserted.stored(), worker)?;
            }
            prepared.push(inserted);
        }
        let mut touched = Vec::with_capacity(batch.touches.len());
        for t in batch.touches {
            let id = find_any(&tx, std::iter::once(t.hash))?;
            // Only stopped sources saw it: it's still stored, but they
            // add nothing to it.
            if let Some(id) = id.filter(|_| t.sources & !stopped != 0) {
                add_sources(&tx, id, t.sources & !stopped)?;
                tx.prepare_cached(
                    "UPDATE torrents SET last_seen_at = ?2 WHERE id = ?1 AND last_seen_at <= ?3",
                )?
                .execute(params![id, t.at, t.at - LAST_SEEN_WRITE_EVERY])?;
                // A sighting that a stopped source's is merged into can't
                // make it public: which finder was public isn't known.
                if t.public && t.sources & stopped == 0 {
                    make_public(&tx, id)?;
                }
            }
            touched.push(id);
        }
        // Rows an always-adult source has found that aren't stored adult
        // yet: marked here, so the reclassification that follows this
        // transaction is retried by the backfill if it never commits.
        if adult_mark.sources != 0 {
            let ids = out.iter().chain(&prepared).filter_map(|i| i.stored());
            for id in ids.chain(touched.iter().flatten().copied()) {
                mark_adult_found(&tx, adult_mark, id)?;
            }
        }
        // Judged by an engine older than the store's lists: put aside
        // until today's filter judges it.
        let stored: Vec<i64> = out
            .iter()
            .chain(&prepared)
            .filter_map(|i| i.stored())
            .collect();
        list_pending::note_written(&tx, batch.lists_epoch.unwrap_or(0), &stored)?;
        if let Some(judged) = batch.core_epoch {
            note_core_written(&tx, judged, &stored)?;
        }
        let swarm = batch
            .swarm
            .iter()
            .map(|u| swarm::apply(&tx, u))
            .collect::<Result<_>>()?;
        insights::write_live(&tx, batch.counters, batch.cohorts, batch.events)?;
        queue_log::append(&tx, &batch.queue)?;
        // Nothing stays stored under a hash this batch holds back.
        let deleted = write_holds(&tx, batch.filtered, batch.hold_sigs)?;
        let stale_class = match batch.class_gen {
            Some(g) if rules::class_gen(&tx)? != g => {
                let mut stmt = tx.prepare_cached(
                    "UPDATE torrent_parsed SET parser_ver = 0 WHERE torrent_id = ?1",
                )?;
                // Only what was stored: a refused or held item has no row.
                for id in out.iter().chain(&prepared).filter_map(|i| i.stored()) {
                    stmt.execute([id])?;
                }
                true
            }
            _ => false,
        };
        blob_check::advance(&tx, max_before)?;
        tx.commit()?;
        if !batch.queue.is_empty() {
            queue_log::fold_large(&mut self.conn);
        }
        if !deleted.is_empty() {
            self.scrub_wal();
        }
        Ok(Written {
            torrents: out,
            prepared,
            touched,
            swarm,
            stale_class,
            deleted,
        })
    }

    /// The content type a torrent is stored with: `None` when it isn't
    /// stored or was never classified.
    pub fn content_type(&self, id: i64) -> Result<Option<u8>> {
        Ok(self
            .conn
            .prepare_cached("SELECT content_type FROM torrents WHERE id = ?1")?
            .query_row([id], |r| r.get::<_, Option<u8>>(0))
            .optional()?
            .flatten())
    }

    /// A torrent's enrichment, if it has any.
    pub fn enrichment(&self, id: i64) -> Result<Option<Enriched>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT p.parser_ver, t.content_type, t.junk_score, t.comp, p.data
                 FROM torrent_parsed p JOIN torrents t ON t.id = p.torrent_id
                 WHERE p.torrent_id = ?1",
            )?
            .query_row([id], |r| {
                Ok(Enriched {
                    version: r.get(0)?,
                    content_type: r.get::<_, Option<u8>>(1)?.unwrap_or_default(),
                    junk_score: r.get::<_, Option<u8>>(2)?.unwrap_or_default(),
                    comp: r.get::<_, Option<Vec<u8>>>(3)?.unwrap_or_default(),
                    data: r.get(4)?,
                })
            })
            .optional()?)
    }

    /// Up to `limit` torrents after `after` (by id) whose enrichment is
    /// missing or wasn't written by `version`: imports, torrents stored
    /// before enrichment existed, and ones a newer parser should redo.
    pub fn unenriched(&self, after: i64, version: i64, limit: usize) -> Result<Vec<i64>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT t.id FROM torrents t LEFT JOIN torrent_parsed p ON p.torrent_id = t.id
             WHERE t.id > ?1 AND (p.parser_ver IS NULL OR p.parser_ver != ?2)
             ORDER BY t.id LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![after, version, limit as i64], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Sets the enrichment of stored torrents in one transaction and
    /// queues them for re-indexing. Ids no longer stored are skipped.
    pub fn set_enrichments(&mut self, batch: &[(i64, Enriched)]) -> Result<usize> {
        let tx = begin_write(&mut self.conn)?;
        let done = enrich_rows(&tx, batch)?;
        tx.commit()?;
        Ok(done)
    }

    /// [`Store::set_enrichments`], only if the classification rules are
    /// still at `generation` (§20.9). The check and the write are one
    /// transaction, so a rule change can't slip between them. `None` when
    /// the generation has moved on and nothing was written.
    ///
    /// `refiled` are stored torrents filtering judged again because they
    /// were relabelled adult (§20.9), as ingest would record them: one
    /// that's held back (dropped or quarantined) is deleted, its hashes
    /// tombstoned or quarantined; any other decision sets its `flags`
    /// marks. Either way the decision is a filter hit, except a mark the
    /// torrent already has: that's the same verdict again, so nothing is
    /// written for it.
    ///
    /// `Error::Invalid`, with nothing written, when a refiled torrent's
    /// `flags` carry anything but the filter marks ([`flags::HIDDEN`],
    /// [`flags::DEMOTED`], [`flags::FLAGGED`]).
    pub fn set_enrichments_at(
        &mut self,
        generation: i64,
        batch: &[(i64, Enriched)],
        refiled: &[Refiled<'_>],
    ) -> Result<Option<usize>> {
        // A refile sets filter marks only. Any other bit (a privacy bit
        // above all: WK-12's rail) is refused before the transaction.
        const MARKS: i64 = flags::HIDDEN | flags::DEMOTED | flags::FLAGGED;
        if refiled.iter().any(|r| r.flags & !MARKS != 0) {
            return Err(Error::Invalid(
                "a refiled torrent's flags may only be filter marks",
            ));
        }
        let tx = begin_write(&mut self.conn)?;
        if rules::class_gen(&tx)? != generation {
            return Ok(None);
        }
        let done = enrich_rows(&tx, batch)?;
        let mut filtered: Vec<Filtered<'_>> = Vec::with_capacity(refiled.len());
        let mut deleted = false;
        let mut sigs = Vec::new();
        for r in refiled {
            if r.filtered.held.is_some() {
                filter::refiled_sig(&tx, &self.codec, r, &mut sigs)?;
                filtered.push(filter::refiled_hold(&tx, r)?);
                deleted |= !delete_stored_ids(&tx, &[r.id])?.is_empty();
                continue;
            } else if r.flags != 0 {
                let marked = tx.execute(
                    "UPDATE torrents SET flags = flags | ?2 WHERE id = ?1 AND flags & ?2 != ?2",
                    params![r.id, r.flags],
                )?;
                if marked == 0 {
                    continue;
                }
                tx.execute("INSERT INTO reindex_log (torrent_id) VALUES (?1)", [r.id])?;
            }
            filtered.push(r.filtered);
        }
        deleted |= !write_holds(&tx, &filtered, &sigs)?.is_empty();
        tx.commit()?;
        if deleted {
            self.scrub_wal();
        }
        Ok(Some(done))
    }

    /// Writes a re-judge batch (§20.3) in one transaction, only if the
    /// classification rules are still at `generation` (`None`, with nothing
    /// written, when they moved). A refiled torrent that's held back is
    /// deleted, its hashes tombstoned or quarantined, as in
    /// [`Store::set_enrichments_at`]. Every other torrent in `judged` gets
    /// exactly the filter marks its refiling carries (none without one), so
    /// a mark no rule gives any more is cleared, unless its marks are kept
    /// ([`flags::MARKS_KEPT`]: then they're only added to); a mark it newly gets is a
    /// filter hit. When `lists_epoch` (the judging engine's) has reached
    /// the store's, each also leaves the torrents waiting to be judged
    /// ([`flags::LIST_PENDING`]); otherwise it keeps waiting.
    ///
    /// `Error::Invalid`, with nothing written, when a refiled torrent's
    /// `flags` carry anything but the filter marks.
    pub fn set_rejudged_at(
        &mut self,
        generation: i64,
        lists_epoch: i64,
        refiled: &[Refiled<'_>],
        judged: &[i64],
    ) -> Result<Option<usize>> {
        self.set_rejudged_by(generation, lists_epoch, i64::MAX, refiled, judged)
    }

    /// [`Store::set_rejudged_at`] by an engine loaded at core epoch
    /// `core_epoch` ([`CORE_EPOCH_KEY`]: a change to your rules, the packs
    /// or the core switches moves it): while that's behind the store's,
    /// the torrents keep waiting to be judged, as for `lists_epoch`.
    pub fn set_rejudged_by(
        &mut self,
        generation: i64,
        lists_epoch: i64,
        core_epoch: i64,
        refiled: &[Refiled<'_>],
        judged: &[i64],
    ) -> Result<Option<usize>> {
        self.write_rejudged(generation, Some((lists_epoch, core_epoch)), refiled, judged)
    }

    /// [`Store::set_rejudged_at`] for torrents judged by their own details
    /// alone: one that waits to be judged keeps waiting, with these marks,
    /// as its claims are to be judged too.
    pub fn set_marks_rejudged(
        &mut self,
        generation: i64,
        refiled: &[Refiled<'_>],
        judged: &[i64],
    ) -> Result<Option<usize>> {
        self.write_rejudged(generation, None, refiled, judged)
    }

    /// `serves`: the judging engine's lists and core epochs, when what it
    /// judged is no longer to wait.
    fn write_rejudged(
        &mut self,
        generation: i64,
        serves: Option<(i64, i64)>,
        refiled: &[Refiled<'_>],
        judged: &[i64],
    ) -> Result<Option<usize>> {
        const MARKS: i64 = flags::HIDDEN | flags::DEMOTED | flags::FLAGGED;
        if refiled.iter().any(|r| r.flags & !MARKS != 0) {
            return Err(Error::Invalid(
                "a refiled torrent's flags may only be filter marks",
            ));
        }
        let tx = begin_write(&mut self.conn)?;
        if rules::class_gen(&tx)? != generation {
            return Ok(None);
        }
        let core_now: i64 = tx
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [CORE_EPOCH_KEY],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        let lists_now = list_pending::epoch(&tx)?;
        let current = serves.is_some_and(|(lists, core)| lists >= lists_now && core >= core_now);
        let mut filtered: Vec<Filtered<'_>> = Vec::with_capacity(refiled.len());
        let mut deleted = false;
        let mut marks: HashMap<i64, &Refiled<'_>> = HashMap::new();
        let mut sigs = Vec::new();
        for r in refiled {
            if r.filtered.held.is_some() {
                filter::refiled_sig(&tx, &self.codec, r, &mut sigs)?;
                filtered.push(filter::refiled_hold(&tx, r)?);
                deleted |= !delete_stored_ids(&tx, &[r.id])?.is_empty();
            } else {
                marks.insert(r.id, r);
            }
        }
        let mut written = 0;
        for &id in judged {
            let Some(was) = tx
                .prepare_cached("SELECT flags FROM torrents WHERE id = ?1")?
                .query_row([id], |r| r.get::<_, i64>(0))
                .optional()?
            else {
                continue;
            };
            let refiling = marks.get(&id);
            let want = refiling.map_or(0, |r| r.flags);
            // Marks it can't judge again are kept (`MARKS_KEPT`).
            let mut now = if was & flags::MARKS_KEPT != 0 {
                was | want
            } else {
                (was & !MARKS) | want
            };
            if current {
                now &= !flags::LIST_PENDING;
                tx.prepare_cached("DELETE FROM list_pending WHERE id = ?1")?
                    .execute([id])?;
            }
            if now != was {
                tx.prepare_cached("UPDATE torrents SET flags = ?2 WHERE id = ?1")?
                    .execute(params![id, now])?;
                tx.prepare_cached("INSERT INTO reindex_log (torrent_id) VALUES (?1)")?
                    .execute([id])?;
                written += 1;
            }
            if let Some(r) = refiling
                && want & !was != 0
            {
                filtered.push(r.filtered);
            }
        }
        deleted |= !write_holds(&tx, &filtered, &sigs)?.is_empty();
        tx.commit()?;
        if deleted {
            self.scrub_wal();
        }
        Ok(Some(written))
    }

    /// Calls `f` with every 20-byte swarm hash stored: the primary hash of
    /// each torrent, plus the truncated v2 hash of hybrids.
    pub fn for_each_swarm_hash(&self, mut f: impl FnMut(InfoHash)) -> Result<()> {
        let mut stmt = self
            .conn
            .prepare("SELECT info_hash, substr(info_hash_v2, 1, 20) FROM torrents")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            for col in 0..2 {
                let h = r
                    .get_ref(col)?
                    .as_blob_or_null()
                    .map_err(|_| Error::Corrupt("hash type"))?;
                if let Some(h) = h {
                    let h: [u8; 20] = h.try_into().map_err(|_| Error::Corrupt("hash length"))?;
                    f(InfoHash(h));
                }
            }
        }
        Ok(())
    }

    pub fn setting_i64(&self, key: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn set_setting_i64(&mut self, key: &str, value: i64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Looks a torrent up by any 20-byte swarm hash.
    pub fn find(&self, hash: &InfoHash) -> Result<Option<i64>> {
        find_any(&self.conn, std::iter::once(*hash))
    }

    /// Stored torrent `id`, as everything that serves a torrent reads it:
    /// `None` when it isn't stored, or isn't served ([`Store::serves`]).
    /// The pipeline's own work (judging, enrichment, privacy and adult
    /// checks) reads [`Store::torrent_any`].
    pub fn torrent(&self, id: i64) -> Result<Option<TorrentRow>> {
        let Some(row) = self.torrent_any(id)? else {
            return Ok(None);
        };
        Ok(self.serves(&row)?.then_some(row))
    }

    /// Whether a stored torrent may be served (search, its page, export,
    /// Torznab, feeds, alerts, sending to a client, the index): not while
    /// it waits to be judged by today's filter ([`flags::LIST_PENDING`]),
    /// and, while a change that makes the core hold more is judged
    /// ([`CORE_GATE_KEY`]), once the core re-judge has judged it. SQL that
    /// reads `torrents` itself to serve rows uses [`flags::UNSERVED`] and
    /// [`CORE_GATE_SQL`].
    pub fn serves(&self, row: &TorrentRow) -> Result<bool> {
        if row.flags & flags::UNSERVED != 0 {
            return Ok(false);
        }
        Ok(self
            .conn
            .prepare_cached(&format!(
                "SELECT {CORE_GATE_SQL} FROM (SELECT ?1 AS id) AS t"
            ))?
            .query_row([row.id], |r| r.get(0))?)
    }

    /// Stored torrent `id` for the search index: as [`Store::torrent`],
    /// but whatever [`CORE_GATE_KEY`] says. The index keeps every torrent
    /// the store may serve once the core re-judge has judged it, and
    /// search serves its results through [`Store::serves`].
    pub fn torrent_indexable(&self, id: i64) -> Result<Option<TorrentRow>> {
        Ok(self
            .torrent_any(id)?
            .filter(|r| r.flags & flags::UNSERVED == 0))
    }

    /// Stored torrent `id`, whether or not it's served.
    pub fn torrent_any(&self, id: i64) -> Result<Option<TorrentRow>> {
        let row = self
            .conn
            .prepare_cached(
                "SELECT id, info_hash, info_hash_v2, name, name_raw, name_enc, size, piece_len,
                        piece_count, file_count, info_size, flags, discovered_at, metadata_at,
                        last_seen_at, sources, first_source
                 FROM torrents WHERE id = ?1",
            )?
            .query_row([id], |r| {
                Ok((
                    TorrentRow {
                        id: r.get(0)?,
                        info_hash: InfoHash([0; 20]),
                        info_hash_v2: None,
                        name: r.get(3)?,
                        name_raw: None,
                        size: get_u64(r, 6)?,
                        piece_len: get_u64(r, 7)?,
                        piece_count: get_u64(r, 8)?,
                        file_count: get_u64(r, 9)?,
                        info_size: get_u64(r, 10)?,
                        flags: r.get(11)?,
                        discovered_at: r.get(12)?,
                        metadata_at: r.get(13)?,
                        last_seen_at: r.get(14)?,
                        sources: r.get::<_, i64>(15)? as u64,
                        first_source: None,
                    },
                    r.get::<_, Vec<u8>>(1)?,
                    r.get::<_, Option<Vec<u8>>>(2)?,
                    r.get::<_, Option<Vec<u8>>>(4)?,
                    r.get::<_, Option<u8>>(5)?,
                    r.get::<_, Option<i64>>(16)?,
                ))
            })
            .optional()?;
        let Some((mut row, hash, hash_v2, name_raw, name_enc, first_source)) = row else {
            return Ok(None);
        };
        row.first_source = first_source.map(SourceId::from_sql).transpose()?;
        row.info_hash = InfoHash(
            hash.try_into()
                .map_err(|_| Error::Corrupt("info_hash length"))?,
        );
        row.info_hash_v2 = hash_v2
            .map(|h| h.try_into().map(InfoHashV2))
            .transpose()
            .map_err(|_| Error::Corrupt("info_hash_v2 length"))?;
        row.name_raw = match (name_raw, name_enc) {
            (Some(raw), Some(enc)) => Some(Text {
                raw,
                encoding: TextEncoding::from_id(enc).ok_or(Error::Corrupt("name_enc"))?,
            }),
            (None, None) => None,
            _ => return Err(Error::Corrupt("name_raw without name_enc")),
        };
        Ok(Some(row))
    }

    /// Stored torrent `id`'s file list, read as [`local_files`] reads every
    /// stored list; a list it refuses is [`Error::FileListRefused`].
    pub fn files(&mut self, id: i64) -> Result<Option<FileTree>> {
        // Its type and size first, so a blob past the cap is never read.
        let size: Option<(bool, i64)> = self
            .conn
            .prepare_cached(
                "SELECT typeof(data) = 'blob', length(data) FROM torrent_files
                 WHERE torrent_id = ?1",
            )?
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((blob, size)) = size else {
            return Ok(None);
        };
        if !blob || usize::try_from(size).map_or(true, |n| n > compress::MAX_STORED) {
            return Err(Error::FileListRefused);
        }
        let row = self
            .conn
            .prepare_cached("SELECT codec, dict_id, data FROM torrent_files WHERE torrent_id = ?1")?
            .query_row([id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                ))
            })
            .optional()?;
        let Some((codec, dict_id, data)) = row else {
            return Ok(None);
        };
        Ok(Some(local_files(&mut self.codec, codec, dict_id, &data)?))
    }

    /// Unknown info keys, as a canonical bencode dictionary.
    pub fn extra(&self, id: i64) -> Result<Option<Vec<u8>>> {
        self.blob("SELECT data FROM torrent_extra WHERE torrent_id = ?1", id)
    }

    /// How many archive copies opening this store dropped: those a commit
    /// wouldn't write beside their row ([`raw_fits_row`]).
    pub fn archive_copies_dropped(&self) -> u64 {
        self.copies_dropped
    }

    /// Torrent `id`'s legacy encoding ([`legacy_of`]), its file tree being
    /// in `tree`; `None` when it isn't stored or none is recorded or read.
    pub fn legacy_encoding(&self, id: i64, tree: TextEncoding) -> Result<Option<TextEncoding>> {
        Ok(self
            .conn
            .prepare_cached("SELECT legacy_enc, name_enc FROM torrents WHERE id = ?1")?
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?
            .and_then(|(legacy, name)| legacy_of(legacy, name, tree)))
    }

    /// The archived info dictionary minus `pieces`, if archiving was on
    /// and the copy passes the check a commit makes ([`raw_fits_row`]).
    pub fn raw_info(&self, id: i64) -> Result<Option<Vec<u8>>> {
        type Row = (
            Vec<u8>,
            String,
            Option<Vec<u8>>,
            Option<i64>,
            i64,
            Option<i64>,
            Vec<u8>,
            Option<i64>,
        );
        let row: Option<Row> = self
            .conn
            .prepare_cached(
                "SELECT r.data, t.name, t.name_raw, t.name_enc, f.codec, f.dict_id, f.data,
                        t.legacy_enc
                 FROM torrent_raw r
                 JOIN torrents t ON t.id = r.torrent_id
                 JOIN torrent_files f ON f.torrent_id = r.torrent_id
                 WHERE r.torrent_id = ?1",
            )?
            .query_row([id], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            })
            .optional()?;
        let Some((raw, name, name_raw, name_enc, codec_id, dict_id, files, legacy)) = row else {
            return Ok(None);
        };
        let name_raw = match (&name_raw, name_enc) {
            (None, _) => Some(None),
            (Some(bytes), Some(enc)) => u8::try_from(enc).ok().map(|e| Some((bytes.as_slice(), e))),
            (Some(_), None) => None,
        };
        let fits = match (name_raw, Codec::from_id(codec_id)) {
            (Some(name_raw), Some(c)) => raw_fits_row(
                &self.codec,
                &raw,
                &name,
                name_raw,
                legacy,
                c,
                dict_id,
                &files,
            ),
            _ => false,
        };
        Ok(fits.then_some(raw))
    }

    fn blob(&self, sql: &str, id: i64) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn
            .prepare_cached(sql)?
            .query_row([id], |r| r.get(0))
            .optional()?)
    }

    /// Swarm hashes of torrents whose file list is incomplete (imports past
    /// bitmagnet's file threshold), oldest first, for re-fetching through
    /// public peer finding.
    ///
    /// Never a key any [`flags::PRIVACY`] bit is set on: a BEP 27 private
    /// torrent, a private source's find or a remote row whose `PRIVATE`
    /// isn't verified is never sent to the DHT or PEX (§18.7, BEP 27). Nor
    /// one with an unverified item a private source reported under either
    /// swarm hash: that keeps the key private even beside a public import,
    /// as `Gate::check` and the writer's `stored_private` hold. They are
    /// left out here, not after, so `limit` counts only keys that can be
    /// refetched (`docs/decisions/2026-11-07-X-refetch-private.md`). Nor
    /// one held under either swarm hash (a tombstone or a quarantine row):
    /// nothing is stored under it, so it's never fetched again.
    pub fn partial_hashes(&self, limit: usize) -> Result<Vec<InfoHash>> {
        let mut stmt = self.conn.prepare(
            "SELECT t.info_hash FROM torrents t \
             WHERE t.flags & ?1 != 0 AND t.flags & ?2 = 0 \
             AND NOT EXISTS (SELECT 1 FROM unverified_items u \
                 WHERE u.network = ?3 AND u.flags & ?4 != 0 \
                 AND u.key IN (t.info_hash, substr(t.info_hash_v2, 1, 20))) \
             AND NOT EXISTS (SELECT 1 FROM tombstones h \
                 WHERE h.hash IN (t.info_hash, substr(t.info_hash_v2, 1, 20))) \
             AND NOT EXISTS (SELECT 1 FROM quarantine h \
                 WHERE h.hash IN (t.info_hash, substr(t.info_hash_v2, 1, 20))) \
             ORDER BY t.id LIMIT ?5",
        )?;
        let rows = stmt.query_map(
            params![
                flags::FILES_PARTIAL,
                flags::PRIVACY,
                unverified::Network::Bt as i64,
                unverified::PRIVATE,
                limit as i64
            ],
            |r| r.get::<_, Vec<u8>>(0),
        )?;
        rows.map(|r| {
            let h = r?;
            Ok(InfoHash(
                h.try_into()
                    .map_err(|_| Error::Corrupt("info_hash length"))?,
            ))
        })
        .collect()
    }

    /// Deletes every stored torrent under a hash that's held, as each
    /// hold's own write does, and logs them for the search indexer: the
    /// floor's hashes (`cs_hashes`, and what the floor-marked lists that
    /// are on hold, pending removals included), tombstones and quarantine,
    /// and under a hash paired with one of those ([`pairs`]).
    /// It runs on every start, before anything is served: each call walks
    /// again and deletes whatever it finds stored under a held hash, which
    /// is nothing the call before deleted, and keeps no marker.
    ///
    /// It walks whichever side costs less: the held hashes in key order,
    /// or the stored torrents in id order (by [`Store::torrent_bound`]), a
    /// held hash counting as [`HELD_WEIGHT`] stored torrents;
    /// and, for the unverified items and import candidates under a held
    /// hash, the held hashes or those rows, chosen on their own. Each walk
    /// goes in batches of [`SWEEP_BATCH`], one short transaction each.
    /// Returns the deleted torrents' ids, how many items and candidates
    /// went, and which side it walked for the torrents.
    pub fn sweep_held_stored(&mut self) -> Result<Swept> {
        let lists = floor::list_hashes(&self.conn)?;
        let mut held = lists.len() as u64;
        for table in SWEPT_TABLES {
            let n: i64 =
                self.conn
                    .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?;
            held = held.saturating_add(n as u64);
        }
        let by_torrent = self.torrent_bound()? < held.saturating_mul(HELD_WEIGHT);
        // The unverified items and import candidates are swept from the
        // smaller side as well, on their own.
        let rows: i64 = self.conn.query_row(
            "SELECT (SELECT count(*) FROM unverified_items WHERE network = 0)
                  + (SELECT count(*) FROM import_candidates)",
            [],
            |r| r.get(0),
        )?;
        let unstored_by_row = (rows as u64) < held;
        self.sweep_held_stored_by(by_torrent, unstored_by_row, &lists)
    }

    /// Per hash, whether a hold [`Store::sweep_held_stored`] sweeps covers
    /// it: the floor's hashes, the floor-marked lists, the tombstones and
    /// quarantine, or a hash paired with one of those. Read in one
    /// transaction (the caller's, when one is open).
    pub fn held_any(&self, hashes: &[[u8; 20]]) -> Result<Vec<bool>> {
        let tx = self
            .conn
            .is_autocommit()
            .then(|| self.conn.unchecked_transaction())
            .transpose()?;
        let lists = floor::list_hashes(&self.conn)?;
        let mut out = Vec::with_capacity(hashes.len());
        {
            let mut own = self.conn.prepare_cached(SWEPT_HELD)?;
            let mut held = |h: &[u8; 20]| -> Result<bool> {
                Ok(lists.contains(h) || own.query_row([&h[..]], |r| r.get::<_, bool>(0))?)
            };
            for h in hashes {
                let mut is = held(h)?;
                if !is {
                    for p in crate::pairs::partners(&self.conn, h)? {
                        if held(&p)? {
                            is = true;
                            break;
                        }
                    }
                }
                out.push(is);
            }
        }
        if let Some(tx) = tx {
            tx.commit()?;
        }
        Ok(out)
    }

    /// [`Store::sweep_held_stored`] walking the sides it names: the stored
    /// torrents (`by_torrent`) or the held hashes, and the unverified items
    /// and import candidates (`unstored_by_row`) or the held hashes. One
    /// walk of the held hashes serves both when neither is walked by row.
    pub(crate) fn sweep_held_stored_by(
        &mut self,
        by_torrent: bool,
        unstored_by_row: bool,
        lists: &BTreeSet<[u8; 20]>,
    ) -> Result<Swept> {
        let (deleted, unstored) = match (by_torrent, unstored_by_row) {
            (false, false) => self.sweep_by_hash(lists, true)?,
            (by_torrent, by_row) => {
                // A walk by row reads, besides the holds, the hashes
                // paired with a held one, taken once as the walk starts. A
                // hold added while it walks deletes under its own partners
                // in its own transaction, so that set is enough.
                let paired: HashSet<[u8; 20]> = self.held_partners()?.into_iter().collect();
                let deleted = if by_torrent {
                    self.sweep_by_torrent(lists, &paired)?
                } else {
                    self.sweep_by_hash(lists, false)?.0
                };
                let unstored = if by_row {
                    self.sweep_unstored_by_row(lists, &paired)?
                } else {
                    self.sweep_by_hash_unstored(lists)?
                };
                (deleted, unstored)
            }
        };
        if !deleted.is_empty() || unstored > 0 {
            self.scrub_wal();
        }
        Ok(Swept {
            unstored,
            deleted,
            by_torrent,
        })
    }

    /// Held hashes in key order: what's stored under them, and the
    /// unverified items and import candidates under them, go.
    /// With `unstored_too`, the unverified items and import candidates
    /// under them go too.
    fn sweep_by_hash(
        &mut self,
        lists: &BTreeSet<[u8; 20]>,
        unstored_too: bool,
    ) -> Result<(Vec<i64>, usize)> {
        self.walk_held(lists, |tx, hashes, ids, unstored| {
            ids.extend(delete_stored_under(tx, hashes)?);
            if unstored_too {
                *unstored += floor::clear_unstored_under(tx, hashes)?;
            }
            Ok(())
        })
    }

    /// The held hashes in key order: only the unverified items and import
    /// candidates under them go.
    fn sweep_by_hash_unstored(&mut self, lists: &BTreeSet<[u8; 20]>) -> Result<usize> {
        Ok(self
            .walk_held(lists, |tx, hashes, _, unstored| {
                *unstored += floor::clear_unstored_under(tx, hashes)?;
                Ok(())
            })?
            .1)
    }

    /// Calls `each` with every batch of held hashes (each hold table in
    /// key order, then the floor-marked lists), in a short transaction of
    /// its own.
    fn walk_held(
        &mut self,
        lists: &BTreeSet<[u8; 20]>,
        mut each: impl FnMut(&Connection, &[[u8; 20]], &mut Vec<i64>, &mut usize) -> Result<()>,
    ) -> Result<(Vec<i64>, usize)> {
        let mut ids = Vec::new();
        let mut unstored = 0;
        for table in SWEPT_TABLES {
            let mut after: Vec<u8> = Vec::new();
            loop {
                let tx = begin_write(&mut self.conn)?;
                let held: Vec<Vec<u8>> = tx
                    .prepare_cached(&format!(
                        "SELECT hash FROM {table} WHERE hash > ?1 ORDER BY hash LIMIT ?2"
                    ))?
                    .query_map(params![after, SWEEP_BATCH as i64], |r| r.get(0))?
                    .collect::<std::result::Result<_, _>>()?;
                let hashes: Vec<[u8; 20]> = held
                    .iter()
                    .filter_map(|h| <[u8; 20]>::try_from(&h[..]).ok())
                    .collect();
                each(&tx, &hashes, &mut ids, &mut unstored)?;
                tx.commit()?;
                match held.last() {
                    Some(h) if held.len() == SWEEP_BATCH => after.clone_from(h),
                    _ => break,
                }
            }
        }
        let lists: Vec<[u8; 20]> = lists.iter().copied().collect();
        for chunk in lists.chunks(SWEEP_BATCH) {
            let tx = begin_write(&mut self.conn)?;
            each(&tx, chunk, &mut ids, &mut unstored)?;
            tx.commit()?;
        }
        Ok((ids, unstored))
    }

    /// The unverified items (BitTorrent's) and import candidates in id
    /// order, for the walk by torrent: each under a held hash goes, as
    /// [`floor::clear_unstored_under`] deletes them. Returns how many.
    fn sweep_unstored_by_row(
        &mut self,
        lists: &BTreeSet<[u8; 20]>,
        paired: &HashSet<[u8; 20]>,
    ) -> Result<usize> {
        let mut n = 0;
        for sql in [
            "SELECT id, key, NULL FROM unverified_items
             WHERE network = 0 AND id > ?1 ORDER BY id LIMIT ?2",
            "SELECT id, hash, substr(hash_v2, 1, 20) FROM import_candidates
             WHERE id > ?1 ORDER BY id LIMIT ?2",
        ] {
            let mut after = i64::MIN;
            loop {
                let tx = begin_write(&mut self.conn)?;
                let rows: Vec<(i64, Vec<u8>, Option<Vec<u8>>)> = tx
                    .prepare_cached(sql)?
                    .query_map(params![after, SWEEP_BATCH as i64], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                    })?
                    .collect::<std::result::Result<_, _>>()?;
                let mut hit = Vec::new();
                {
                    let mut held = tx.prepare_cached(SWEPT_HELD)?;
                    for (_, a, b) in &rows {
                        for h in std::iter::once(a).chain(b) {
                            let Ok(h) = <[u8; 20]>::try_from(&h[..]) else {
                                continue;
                            };
                            if lists.contains(&h)
                                || paired.contains(&h)
                                || held.query_row([&h[..]], |r| r.get(0))?
                            {
                                hit.push(h);
                            }
                        }
                    }
                }
                n += floor::clear_unstored_under(&tx, &hit)?;
                tx.commit()?;
                match rows.last() {
                    Some((id, ..)) if rows.len() == SWEEP_BATCH => after = *id,
                    _ => break,
                }
            }
        }
        Ok(n)
    }

    fn sweep_by_torrent(
        &mut self,
        lists: &BTreeSet<[u8; 20]>,
        paired: &HashSet<[u8; 20]>,
    ) -> Result<Vec<i64>> {
        let mut ids = Vec::new();
        let mut after = i64::MIN;
        loop {
            let tx = begin_write(&mut self.conn)?;
            let rows: Vec<(i64, Vec<u8>, Option<Vec<u8>>)> = tx
                .prepare_cached(
                    "SELECT id, info_hash, substr(info_hash_v2, 1, 20) FROM torrents
                     WHERE id > ?1 ORDER BY id LIMIT ?2",
                )?
                .query_map(params![after, SWEEP_BATCH as i64], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<std::result::Result<_, _>>()?;
            {
                let mut held = tx.prepare_cached(SWEPT_HELD)?;
                // Cached: the delete carries Insights' trigger.
                let mut delete = tx.prepare_cached("DELETE FROM torrents WHERE id = ?1")?;
                let mut log =
                    tx.prepare_cached("INSERT INTO reindex_log (torrent_id) VALUES (?1)")?;
                for (id, v1, v2) in &rows {
                    let mut hit = false;
                    for h in std::iter::once(v1).chain(v2) {
                        hit = hit
                            || <[u8; 20]>::try_from(&h[..])
                                .is_ok_and(|h| lists.contains(&h) || paired.contains(&h))
                            || held.query_row([&h[..]], |r| r.get::<_, bool>(0))?;
                    }
                    if hit && delete.execute([id])? > 0 {
                        log.execute([id])?;
                        ids.push(*id);
                    }
                }
            }
            tx.commit()?;
            match rows.last() {
                Some((id, ..)) if rows.len() == SWEEP_BATCH => after = *id,
                _ => break,
            }
        }
        Ok(ids)
    }

    /// Torrents changed since `after` (a `reindex_log` sequence number):
    /// `(seq, torrent id)`, ascending.
    pub fn reindex_after(&self, after: i64, limit: usize) -> Result<Vec<(i64, i64)>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT seq, torrent_id FROM reindex_log WHERE seq > ?1 ORDER BY seq LIMIT ?2",
            )?
            .query_map(params![after, limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// The newest `reindex_log` entry issued, 0 when there has been none.
    /// An index built from scratch starts following the log here:
    /// everything it indexes is read after the changes logged so far. It's
    /// read from the table's `AUTOINCREMENT` counter too, so it never goes
    /// back when old entries are pruned (X-reindex-log-prune).
    pub fn reindex_head(&self) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT max(coalesce((SELECT seq FROM sqlite_sequence WHERE name = 'reindex_log'), 0),
                        coalesce((SELECT max(seq) FROM reindex_log), 0))",
            [],
            |r| r.get(0),
        )?)
    }

    /// The highest torrent id and `reindex_log` seq this store has ever
    /// issued, and its highest stored torrent id (STORE-03). A search
    /// index's watermarks never pass the first two unless a power loss
    /// rolled back the store's newest commits (WAL with
    /// `synchronous=NORMAL` is consistent but not durable).
    pub fn issued(&self) -> Result<Issued> {
        Ok(self.conn.query_row(
            "SELECT max(coalesce((SELECT next - 1 FROM id_seq), 0),
                        coalesce((SELECT seq FROM sqlite_sequence WHERE name = 'torrents'), 0),
                        coalesce((SELECT max(id) FROM torrents), 0)),
                    max(coalesce((SELECT seq FROM sqlite_sequence WHERE name = 'reindex_log'), 0),
                        coalesce((SELECT max(seq) FROM reindex_log), 0)),
                    coalesce((SELECT max(id) FROM torrents), 0)",
            [],
            |r| {
                Ok(Issued {
                    id: r.get(0)?,
                    reindex_seq: r.get(1)?,
                    stored: r.get(2)?,
                })
            },
        )?)
    }

    /// Raises the issued torrent id to at least `id` and the issued
    /// `reindex_log` seq to at least `reindex_seq`, so neither is issued
    /// again (STORE-03). Never lowers either. Returns whether anything
    /// changed.
    pub fn raise_issued(&mut self, id: i64, reindex_seq: i64) -> Result<bool> {
        let tx = begin_write(&mut self.conn)?;
        let mut changed =
            tx.execute("UPDATE id_seq SET next = ?1 + 1 WHERE next < ?1 + 1", [id])? > 0;
        for (name, to) in [("torrents", id), ("reindex_log", reindex_seq)] {
            let n = tx.execute(
                "UPDATE sqlite_sequence SET seq = ?2 WHERE name = ?1 AND seq < ?2",
                params![name, to],
            )?;
            changed |= n > 0;
            let missing: bool = tx.query_row(
                "SELECT NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = ?1)",
                [name],
                |r| r.get(0),
            )?;
            if missing && to > 0 {
                tx.execute(
                    "INSERT INTO sqlite_sequence (name, seq) VALUES (?1, ?2)",
                    params![name, to],
                )?;
                changed = true;
            }
        }
        tx.commit()?;
        Ok(changed)
    }

    /// Up to `limit` torrent ids greater than `after`, ascending: the
    /// search indexer follows the store this way (§8).
    pub fn ids_after(&self, after: i64, limit: usize) -> Result<Vec<i64>> {
        Ok(self
            .conn
            .prepare_cached("SELECT id FROM torrents WHERE id > ?1 ORDER BY id LIMIT ?2")?
            .query_map(params![after, limit as i64], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// The most recently stored torrents, newest first.
    pub fn latest(&self, limit: usize) -> Result<Vec<TorrentRow>> {
        let ids: Vec<i64> = self
            .conn
            .prepare_cached("SELECT id FROM torrents ORDER BY id DESC LIMIT ?1")?
            .query_map([limit as i64], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        ids.into_iter()
            .filter_map(|id| self.torrent(id).transpose())
            .collect()
    }

    /// An upper bound on the number of torrents, without a scan
    /// (X-healthz-cold-start): `max(id) - min(id) + 1`, two seeks of the
    /// rowid b-tree (as two subqueries: SQLite only answers a `min` or
    /// `max` with a seek when it's the query's one aggregate). Row ids are
    /// distinct integers, so however many rows there are, they fit in
    /// that range. Ids come from the shared `id_seq`, and deleted rows
    /// leave gaps, so it can be well above the count. 0 for an empty table.
    pub fn torrent_bound(&self) -> Result<u64> {
        let (lo, hi): (Option<i64>, Option<i64>) = self.conn.query_row(
            "SELECT (SELECT min(id) FROM torrents), (SELECT max(id) FROM torrents)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok(match (lo, hi) {
            (Some(lo), Some(hi)) => (i128::from(hi) - i128::from(lo) + 1)
                .try_into()
                .unwrap_or(u64::MAX),
            _ => 0,
        })
    }

    /// Counts every row: a full scan, so not for hot paths.
    pub fn count(&self) -> Result<u64> {
        Ok(self
            .conn
            .query_row("SELECT count(*) FROM torrents", [], |r| get_u64(r, 0))?)
    }

    /// Trains a file-tree dictionary from up to `max_samples` stored blobs
    /// spread evenly over the table, and makes it the active one. Returns
    /// `None` when there are too few torrents to train on.
    pub fn train_file_dict(&mut self, max_samples: usize, dict_size: usize) -> Result<Option<i64>> {
        const MIN_SAMPLES: usize = 256;
        let total = self.count()? as usize;
        if total < MIN_SAMPLES {
            return Ok(None);
        }
        let step = (total / max_samples.max(1)).max(1) as i64;
        let rows: Vec<(i64, Option<i64>, Vec<u8>)> = self
            .conn
            .prepare(
                "SELECT codec, dict_id, data FROM torrent_files
                 WHERE torrent_id % ?1 = 0 LIMIT ?2",
            )?
            .query_map(params![step, max_samples as i64], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<Result<_, _>>()?;
        let mut samples = Vec::with_capacity(rows.len());
        // A blob this build won't read (unknown codec, over the cap) is no
        // sample.
        for (codec, dict_id, data) in rows {
            let Some(codec) = Codec::from_id(codec) else {
                continue;
            };
            if let Ok(raw) = self.codec.decompress(codec, dict_id, &data) {
                samples.push(raw);
            }
        }
        if samples.len() < MIN_SAMPLES {
            return Ok(None);
        }
        let dict = compress::train(&samples, dict_size)?;
        let tx = begin_write(&mut self.conn)?;
        let id: i64 = tx.query_row(
            "INSERT INTO zstd_dicts (kind, created_at, samples, data)
             VALUES ('file_tree', unixepoch(), ?1, ?2) RETURNING id",
            params![samples.len() as i64, &dict],
            |r| r.get(0),
        )?;
        tx.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![FILE_DICT_SETTING, id],
        )?;
        tx.commit()?;
        self.codec.add_dict(id, dict);
        self.codec.set_active(Some(id));
        Ok(Some(id))
    }

    /// Rewrites blobs not yet compressed with the active dictionary, in
    /// batches of `batch` rows per transaction. Returns how many changed.
    pub fn recompress_files(&mut self, batch: usize) -> Result<u64> {
        let active = self.codec.active();
        let mut last_id = 0i64;
        let mut changed = 0u64;
        loop {
            let rows: Vec<(i64, i64, Option<i64>, Vec<u8>)> = self
                .conn
                .prepare_cached(
                    "SELECT torrent_id, codec, dict_id, data FROM torrent_files
                     WHERE torrent_id > ?1 AND (codec != 1 OR dict_id IS NOT ?2)
                     ORDER BY torrent_id LIMIT ?3",
                )?
                .query_map(params![last_id, active, batch as i64], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })?
                .collect::<Result<_, _>>()?;
            let Some(&(last, ..)) = rows.last() else {
                return Ok(changed);
            };
            last_id = last;
            let tx = begin_write(&mut self.conn)?;
            for (id, codec, dict_id, data) in rows {
                // A blob this build won't read is left as it is: its reads
                // refuse it ([`Error::FileListRefused`]).
                let Some(codec) = Codec::from_id(codec) else {
                    continue;
                };
                let Ok(raw) = self.codec.decompress(codec, dict_id, &data) else {
                    continue;
                };
                let z = self.codec.compress(&raw)?;
                if z.codec != codec || z.dict_id != dict_id {
                    tx.prepare_cached(
                        "UPDATE torrent_files SET codec = ?2, dict_id = ?3, data = ?4
                         WHERE torrent_id = ?1",
                    )?
                    .execute(params![id, z.codec as u8, z.dict_id, z.data])?;
                    changed += 1;
                }
            }
            tx.commit()?;
        }
    }

    /// Folds the WAL back into the main file.
    pub fn checkpoint(&self) -> Result<()> {
        self.conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        Ok(())
    }

    /// [`checkpoint`](Store::checkpoint), waiting at most `wait` for other
    /// connections instead of the store's busy timeout. Whether the WAL is
    /// empty now: a reader still on it, or a writer, leaves it as it is.
    /// While another connection is checkpointing, SQLite says busy at once,
    /// without waiting.
    pub fn checkpoint_within(&self, wait: std::time::Duration) -> Result<bool> {
        self.conn.busy_timeout(wait)?;
        let busy = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                r.get::<_, i64>(0)
            });
        self.conn.busy_timeout(schema::BUSY_TIMEOUT)?;
        Ok(busy? == 0)
    }

    /// Tunes this connection for a long run of large write transactions
    /// (an offline import, X-import-rate-1m) with a page cache of
    /// `Some(cache_mib)`, or back to SQLite's defaults with `None`. Only
    /// this connection changes; nothing is written to the file.
    ///
    /// - **Page cache:** `cache_mib`, at most [`BULK_CACHE_MIB`] and at
    ///   least SQLite's 2 MiB, instead of SQLite's 2 MiB. The caller sizes
    ///   it to the memory it may use (the CLI: `store.mmap_mib`). A
    ///   batch's dirty pages then stay in memory until it commits instead
    ///   of spilling into the WAL mid-transaction (and being rewritten
    ///   there), and the hash and id b-trees' inner pages stay cached
    ///   between batches, so each lookup and insert doesn't read them
    ///   again once the file outgrows `mmap_size`.
    /// - **WAL auto-checkpoint:** every [`BULK_CHECKPOINT_PAGES`] pages
    ///   (256 MiB at the store's 16 KiB pages) instead of SQLite's 1,000
    ///   (16 MiB): one checkpoint, with its `fsync`, every few dozen
    ///   batches instead of one every batch. The WAL stays bounded by it.
    /// - **Prepared-statement cache:** [`BULK_STATEMENTS`] statements
    ///   instead of rusqlite's 16. An import batch's commit runs more
    ///   distinct statements than 16 for each record, so with the default
    ///   they evicted each other and were compiled again record by record.
    pub fn set_bulk_writes(&self, cache_mib: Option<u64>) -> Result<()> {
        let (cache_kib, checkpoint, statements) = match cache_mib {
            Some(mib) => (
                (mib.min(BULK_CACHE_MIB) as i64 * 1024).max(DEFAULT_CACHE_KIB),
                BULK_CHECKPOINT_PAGES,
                BULK_STATEMENTS,
            ),
            None => (
                DEFAULT_CACHE_KIB,
                DEFAULT_CHECKPOINT_PAGES,
                DEFAULT_STATEMENTS,
            ),
        };
        self.conn.set_prepared_statement_cache_capacity(statements);
        self.conn.pragma_update(None, "cache_size", -cache_kib)?;
        self.conn.query_row(
            &format!("PRAGMA wal_autocheckpoint = {checkpoint}"),
            [],
            |_| Ok(()),
        )?;
        Ok(())
    }
}

/// [`Store::set_bulk_writes`]'s largest page cache. An offline import runs
/// with the server stopped, so this is memory the server would otherwise
/// hold; the CLI takes less when `store.mmap_mib` is smaller.
pub const BULK_CACHE_MIB: u64 = 256;
/// [`Store::set_bulk_writes`]'s WAL auto-checkpoint, in pages.
pub const BULK_CHECKPOINT_PAGES: i64 = 16_384;
/// The most the WAL grows under [`Store::set_bulk_writes`] before a
/// checkpoint: [`BULK_CHECKPOINT_PAGES`] of the store's 16 KiB pages
/// (`schema::configure` sets the page size), plus one batch's
/// transaction on top, which the auto-checkpoint waits for. Free space
/// for an import counts it.
pub const BULK_WAL_BYTES: u64 = BULK_CHECKPOINT_PAGES as u64 * 16_384 + (32 << 20);
/// [`Store::set_bulk_writes`]'s prepared-statement cache.
pub const BULK_STATEMENTS: usize = 128;
/// rusqlite's default prepared-statement cache.
const DEFAULT_STATEMENTS: usize = 16;
/// SQLite's default page cache (`-2000`: 2,000 KiB).
const DEFAULT_CACHE_KIB: i64 = 2000;
/// SQLite's default WAL auto-checkpoint, in pages.
const DEFAULT_CHECKPOINT_PAGES: i64 = 1000;

/// Derives a torrent's rows from its info dict (the prepare step).
fn prepare(
    codec: &mut BlobCodec,
    archive_raw: bool,
    info: &Info,
    raw_info: Option<&[u8]>,
) -> Result<Prepared> {
    let files = codec.compress(&filetree::encode_stored(&info.files, info.path_encoding)?)?;
    let name = info.name.decode();
    let plain_name = info.name.encoding == TextEncoding::UTF8 && name.as_bytes() == info.name.raw;
    let raw = match raw_info.filter(|_| archive_raw) {
        Some(raw) => {
            Some(info_without_pieces(raw).map_err(|_| Error::Corrupt("raw info does not parse"))?)
                .filter(|r| archive_safe(r))
        }
        None => None,
    };
    Ok(Prepared {
        info_hash: info.primary_hash(),
        info_hash_v2: info.v2,
        name_raw: (!plain_name).then(|| (info.name.raw.clone(), info.name.encoding.id())),
        // Known only from an info dict read here: an import's rows (no
        // dict, `info_size` 0) record none.
        legacy_enc: (info.info_size > 0).then(|| info.legacy_encoding.id()),
        name: name.into_owned(),
        size: info.total_size,
        piece_len: info.piece_length,
        piece_count: info.piece_count,
        file_count: info.files.iter().filter(|f| !f.is_padding()).count() as u64,
        info_size: info.info_size as u64,
        flags: derive_flags(info),
        files,
        extra: None,
        raw,
        enrichment: None,
    })
}

/// The live sources each touched hash was reported by in a batch: the
/// other finders of a torrent fetched in it ([`Store::write`]). Empty
/// when no source is stopped, which is the usual case.
fn finders_in(touches: &[Touch], stopped: u64) -> HashMap<InfoHash, u64> {
    let mut finders = HashMap::new();
    if stopped != 0 {
        for t in touches {
            *finders.entry(t.hash).or_insert(0) |= t.sources & !stopped;
        }
    }
    finders
}

/// Whether any of `hashes`, or a hash paired with one of them
/// ([`pairs`]), is held: a tombstone or a quarantine row, or the floor's
/// own hashes (`cs_hashes`, and what floor-marked lists hold, as
/// [`floor::sync_lists`] copied them in this transaction).
fn is_held(tx: &Connection, hashes: impl Iterator<Item = InfoHash>) -> Result<bool> {
    let hashes: Vec<[u8; 20]> = hashes.map(|h| h.0).collect();
    Ok(pairs::held_hashes(tx, &hashes)?.is_some())
}

/// Writes `filtered` with `sigs` ([`filter::write_with_sigs`]), and deletes
/// the stored torrents under any hash a held decision among them covers,
/// or a hash paired with it, each logged so the search indexer drops its
/// document: every write that records a hold goes through here, so nothing
/// stays stored under one. Returns the deleted ids.
pub(crate) fn write_holds(
    tx: &rusqlite::Transaction<'_>,
    filtered: &[Filtered<'_>],
    sigs: &[([u8; 20], hold_sig::Payload)],
) -> Result<Vec<i64>> {
    filter::write_with_sigs(tx, filtered, sigs)?;
    let mut ids = Vec::new();
    for f in filtered.iter().filter(|f| f.held.is_some()) {
        ids.extend(delete_stored_under(tx, f.hashes)?);
    }
    Ok(ids)
}

/// Whether `t`'s info dict was verified by this node: its swarm hashes
/// then come from bytes hashed here, not a remote worker's word
/// (`REMOTE_UNVERIFIED`).
pub(crate) fn locally_verified(t: &PreparedTorrent<'_>) -> bool {
    t.verified && (t.torrent.flags | t.extra_flags) & flags::REMOTE_UNVERIFIED == 0
}

/// [`commit_one`] under a live source: `t`'s own when it's running, else
/// the lowest live one that also found it in this batch. With none left,
/// nothing is written ([`Inserted::Refused`]). As [`commit_one`], with
/// whether the row's info-derived columns are `t`'s.
fn commit_live(
    tx: &Connection,
    codec: &BlobCodec,
    t: &PreparedTorrent<'_>,
    stopped: u64,
    finders: &HashMap<InfoHash, u64>,
) -> Result<(Inserted, bool)> {
    // A dict verified here proves its swarm hashes are one swarm's.
    if locally_verified(t) {
        let hs: Vec<[u8; 20]> = t.torrent.swarm_hashes().map(|h| h.0).collect();
        pairs::record(tx, &hs)?;
    }
    // Held since it was judged: nothing is stored under a held hash.
    if is_held(tx, t.torrent.swarm_hashes())? {
        // A dict verified here proves its swarm hashes are one torrent's:
        // the hold covers them all. A remote worker's isn't proof (its
        // other hash is the worker's word).
        if locally_verified(t) {
            let hs: Vec<[u8; 20]> = t.torrent.swarm_hashes().map(|h| h.0).collect();
            // Nothing stays stored under a hash the hold now covers.
            let extended = floor::hold_pair(tx, &hs)?;
            delete_stored_under(tx, &extended)?;
        }
        return Ok((Inserted::Held, false));
    }
    if stopped & t.source.bit() as u64 == 0 {
        return commit_one(tx, codec, t);
    }
    let live = t
        .torrent
        .swarm_hashes()
        .filter_map(|h| finders.get(&h))
        .fold(0u64, |a, b| a | b);
    if live == 0 {
        // Nothing is stored for the pair recorded above.
        let hs: Vec<[u8; 20]> = t.torrent.swarm_hashes().map(|h| h.0).collect();
        pair_use::forget(tx, &hs)?;
        return Ok((Inserted::Refused, false));
    }
    let source = SourceId::new(live.trailing_zeros() as u8).expect("bit under 64");
    // Stored private: whether it's public came from every finder's
    // sightings, the stopped one's included, and which of the live ones
    // were private isn't known here. A live public sighting makes it
    // public again (`make_public`), as for any private-source torrent.
    let extra_flags = t.extra_flags | flags::PRIVATE_SOURCE;
    commit_one(
        tx,
        codec,
        &PreparedTorrent {
            source,
            extra_flags,
            ..*t
        },
    )
}

/// Inserts one prepared torrent, or adds its source to the stored one.
/// Also says whether the row's info-derived columns are now `t`'s: a new
/// row, or an import it upgraded (WK-12's provenance follows them).
fn commit_one(
    tx: &Connection,
    codec: &BlobCodec,
    t: &PreparedTorrent<'_>,
) -> Result<(Inserted, bool)> {
    let p = t.torrent;
    // A blob compressed elsewhere must name a dictionary we can read back.
    if p.files.dict_id.is_some_and(|id| !codec.has_dict(id)) {
        return Err(Error::Corrupt("prepared blob names an unknown dictionary"));
    }
    let bit = t.source.bit();
    if let Some(id) = find_any(tx, p.swarm_hashes())? {
        // Reached only through a v2 hash the row claims and nothing here
        // has vouched for (a remote worker's word, or an import's): a dict
        // verified here that doesn't hash to the row's own key is another
        // torrent's, so the claim is dropped and the dict is committed as
        // what it is.
        if locally_verified(t)
            && t.extra_flags & flags::FILES_PARTIAL == 0
            && drop_v2_claim(tx, id, p)?
        {
            return commit_one(tx, codec, t);
        }
        add_sources(tx, id, bit as u64)?;
        if t.extra_flags & flags::PRIVATE_SOURCE == 0 {
            make_public(tx, id)?;
        }
        // An import gets the real metadata when a verified info dict
        // arrives: a partial one its file list, a complete but unverified
        // one its verified name, files and quality (IMP-01).
        let upgraded = t.extra_flags & flags::FILES_PARTIAL == 0
            && t.verified
            && upgrade_unverified(tx, codec, id, t)?;
        return Ok((Inserted::Existing(id), upgraded));
    }
    let id = insert_new(
        tx,
        codec,
        p,
        p.flags | t.extra_flags,
        t.discovered_at,
        t.metadata_at,
        t.source,
    )?;
    Ok((Inserted::New(id), true))
}

/// The row's own hash and its stored v2 hash (all 32 bytes), and its flags.
fn row_hashes(conn: &Connection, id: i64) -> Result<(Vec<u8>, Option<Vec<u8>>, i64)> {
    Ok(conn
        .prepare_cached("SELECT info_hash, info_hash_v2, flags FROM torrents WHERE id = ?1")?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?)
}

/// Whether row `id`'s v2 hash is its own word: a remote worker's record
/// (`REMOTE_UNVERIFIED`) or an import whose metadata isn't verified here.
/// A row this node fetched, or an import a dict verified here, hashed it.
fn v2_unvouched(conn: &Connection, id: i64, row_flags: i64) -> Result<bool> {
    if row_flags & flags::REMOTE_UNVERIFIED != 0 {
        return Ok(true);
    }
    if row_flags & flags::IMPORTED == 0 {
        return Ok(false);
    }
    Ok(import::quality(conn, id)?.is_none_or(|q| q.verification != import::Verification::Verified))
}

/// A dict verified here, `p`, found stored row `id` by a swarm hash that
/// isn't the row's own key: the row's v2 hash. When nothing here vouched
/// for that v2 ([`v2_unvouched`]), it was another torrent's, and `p` proves
/// it: the claim is cleared (with the v2 marks it came with), logged
/// for reindexing, and `true` says to commit `p` again. Otherwise
/// nothing changes and `false`.
fn drop_v2_claim(conn: &Connection, id: i64, p: &Prepared) -> Result<bool> {
    let (primary, v2, row_flags) = row_hashes(conn, id)?;
    if p.swarm_hashes().any(|h| h.0[..] == primary[..]) || v2.is_none() {
        return Ok(false);
    }
    if !v2_unvouched(conn, id, row_flags)? {
        return Ok(false);
    }
    conn.prepare_cached(
        "UPDATE torrents SET info_hash_v2 = NULL, flags = flags & ~?2 WHERE id = ?1",
    )?
    .execute(params![id, flags::V2 | flags::HYBRID])?;
    log_reindex(conn, id)?;
    Ok(true)
}

/// Inserts a new torrent's rows (`torrents`, files, extra, raw and
/// enrichment) under the next shared id; `last_seen_at` starts at
/// `discovered_at`.
fn insert_new(
    tx: &Connection,
    codec: &BlobCodec,
    p: &Prepared,
    flags: i64,
    discovered_at: i64,
    metadata_at: i64,
    source: SourceId,
) -> Result<i64> {
    let id = sources::next_id(tx)?;
    tx.prepare_cached(
        "INSERT INTO torrents (id, info_hash, info_hash_v2, name, name_raw, name_enc,
             size, piece_len, piece_count, file_count, info_size, flags,
             discovered_at, metadata_at, last_seen_at, sources, first_source, legacy_enc)
         VALUES (?14, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?12,
             ?15, ?16, ?17)",
    )?
    .execute(params![
        &p.info_hash.0[..],
        p.info_hash_v2.as_ref().map(|h| &h.0[..]),
        p.name,
        stored_name_raw(p).map(|(raw, _)| raw),
        stored_name_raw(p).map(|(_, enc)| enc),
        to_i64(p.size)?,
        to_i64(p.piece_len)?,
        to_i64(p.piece_count)?,
        to_i64(p.file_count)?,
        to_i64(p.info_size)?,
        flags,
        discovered_at,
        metadata_at,
        id,
        source.bit(),
        source.get(),
        stored_legacy(p),
    ])?;
    tx.prepare_cached(
        "INSERT INTO torrent_files (torrent_id, codec, dict_id, data) VALUES (?1, ?2, ?3, ?4)",
    )?
    .execute(params![
        id,
        p.files.codec as u8,
        p.files.dict_id,
        p.files.data
    ])?;
    if let Some(raw) = kept_raw(codec, p) {
        tx.prepare_cached("INSERT INTO torrent_raw (torrent_id, data) VALUES (?1, ?2)")?
            .execute(params![id, raw])?;
    }
    if let Some(e) = &p.enrichment {
        write_enrichment(tx, id, e)?;
    }
    Ok(id)
}

/// Writes enrichments of stored torrents and logs them for re-indexing;
/// ids no longer stored are skipped.
fn enrich_rows(tx: &Connection, batch: &[(i64, Enriched)]) -> Result<usize> {
    let mut done = 0;
    for (id, e) in batch {
        let exists = tx
            .prepare_cached("SELECT 1 FROM torrents WHERE id = ?1")?
            .query_row([id], |_| Ok(()))
            .optional()?
            .is_some();
        if !exists {
            continue;
        }
        write_enrichment(tx, *id, e)?;
        tx.prepare_cached("INSERT INTO reindex_log (torrent_id) VALUES (?1)")?
            .execute([id])?;
        done += 1;
    }
    Ok(done)
}

/// Sets a torrent's enrichment columns and record.
fn write_enrichment(conn: &Connection, id: i64, e: &Enriched) -> Result<()> {
    conn.prepare_cached(
        "UPDATE torrents SET content_type = ?2, junk_score = ?3, comp = ?4 WHERE id = ?1",
    )?
    .execute(params![id, e.content_type, e.junk_score, e.comp])?;
    conn.prepare_cached(
        "INSERT INTO torrent_parsed (torrent_id, parser_ver, data) VALUES (?1, ?2, ?3)
         ON CONFLICT (torrent_id) DO UPDATE SET parser_ver = excluded.parser_ver,
             data = excluded.data",
    )?
    .execute(params![id, e.version, e.data])?;
    Ok(())
}

/// Replaces an import's file list and info-derived columns with those of a
/// verified info dict: a `FILES_PARTIAL` row's, or, for a dict verified
/// here (not a remote worker's: WK-9), an `IMPORTED` row's whose quality
/// isn't verified (unknown, unverified or conflicting: IMP-01). Does
/// nothing to a row already verified. Returns whether it
/// replaced them.
///
/// Only an imported row costs a second read (its quality): a network
/// row is verified by [`import::quality`]'s rule, so the crawler's
/// commit of a stored row reads only its flags, as before.
///
/// It rewrites an existing id, which inserts nothing above the open pass's
/// mark ([`blob_check::advance`] has nothing to move). What it writes is
/// checked here (`kept_raw`, `stored_files`), and reads apply the same
/// check.
fn upgrade_unverified(
    conn: &Connection,
    codec: &BlobCodec,
    id: i64,
    t: &PreparedTorrent<'_>,
) -> Result<bool> {
    let p = t.torrent;
    let (primary, stored_v2, flags_now) = row_hashes(conn, id)?;
    // An upgrade requires the dict's hashes to include the row's own: a
    // row reached through another hash it carries isn't this dict's.
    if !p.swarm_hashes().any(|h| h.0[..] == primary[..]) {
        return Ok(false);
    }
    // A remote worker's partial upgrade left the import with its word
    // (`REMOTE_UNVERIFIED`) and a quality that reads verified: a dict
    // verified here replaces that too (X-import-verify-refetch).
    let remote = flags_now & (flags::IMPORTED | flags::REMOTE_UNVERIFIED)
        == flags::IMPORTED | flags::REMOTE_UNVERIFIED;
    let upgrade = flags_now & flags::FILES_PARTIAL != 0
        // A remote worker's record never rewrites a complete row (WK-9):
        // only a dict verified here upgrades a complete import.
        || (locally_verified(t)
            && flags_now & flags::IMPORTED != 0
            && (remote
                || import::quality(conn, id)?
                    .is_some_and(|q| q.verification != import::Verification::Verified)));
    if !upgrade {
        return Ok(false);
    }
    let remote = remote && locally_verified(t);
    // A stored v2 hash that isn't the dict's: the row's own word (a remote
    // worker's, or an import's not verified here) gives way to a dict
    // verified here, which disproves it; a v2 this node vouched for is
    // kept, and the row isn't upgraded.
    let dict_v2 = p.info_hash_v2.as_ref().map(|h| h.0.to_vec());
    if stored_v2.is_some()
        && stored_v2 != dict_v2
        && !(locally_verified(t) && v2_unvouched(conn, id, flags_now)?)
    {
        return Ok(false);
    }
    // The dict's v2 hash is written unless another row holds it (the
    // unique `torrents_v2` index): then the row keeps no v2 and loses the
    // v2 marks, as its swarm hash is that row's. A pure v2 dict has no
    // other hash to stand on, so its row isn't upgraded.
    let v2_taken = match &p.info_hash_v2 {
        Some(h) if stored_v2.as_deref() != Some(&h.0[..]) => conn
            .prepare_cached(V2_TAKEN)?
            .exists(params![&h.truncated().0[..], id])?,
        _ => false,
    };
    if v2_taken && p.flags & flags::HYBRID == 0 {
        return Ok(false);
    }
    let (new_v2, v2_marks) = if v2_taken {
        (None, flags::V2 | flags::HYBRID)
    } else {
        (p.info_hash_v2.as_ref().map(|h| &h.0[..]), 0)
    };
    // An import's private restriction is sticky (IMP-1): the fetched info
    // dict can't clear it. Over a remote row, so is every privacy bit but
    // `REMOTE_UNVERIFIED`, which this node's own dict settles.
    let kept_privacy = if remote {
        flags_now & flags::PRIVACY & !flags::REMOTE_UNVERIFIED
    } else {
        0
    };
    let private = import::sticky_private(conn, id)? || kept_privacy & flags::PRIVATE != 0;
    // An import's mark stays, except on a row a source purge left behind
    // (`import::repair::LEFT_BEHIND`): a dict verified here makes that a
    // plain network row, and Insights' imported total takes it off, as a
    // delete does. A remote worker's record leaves the row marked.
    let marked = conn
        .prepare_cached("SELECT 1 FROM import_quality WHERE torrent_id = ?1 AND repair & ?2 != 0")?
        .exists(params![id, import::repair::LEFT_BEHIND])?;
    let held = !(marked && locally_verified(t));
    let keep = if held {
        flags::IMPORTED | flags::BACKFILL
    } else {
        flags::BACKFILL
    };
    if !held && flags_now & flags::IMPORTED != 0 {
        conn.prepare_cached(
            "UPDATE insights_state SET value = value - 1 WHERE key = 'imported'
             AND ?1 <= (SELECT coalesce(max(last_id), 0) FROM index_watermark_hour)",
        )?
        .execute([id])?;
        // And it's newly stored at this fetch, under its first source, as
        // a repair counts a network row.
        let first: Option<u8> = conn
            .prepare_cached("SELECT first_source FROM torrents WHERE id = ?1")?
            .query_row([id], |r| r.get(0))?;
        if let Some(first) = first {
            unverified::count_stored(
                conn,
                t.metadata_at.div_euclid(3600),
                insights_days::state(conn)?.compacted_before_day,
                first,
            )?;
        }
    }
    conn.prepare_cached(
        "UPDATE torrents SET size = ?2, piece_len = ?3, piece_count = ?4, file_count = ?5,
             info_size = ?6, flags = ?7, metadata_at = ?8,
             info_hash_v2 = ?9,
             name = ?10, name_raw = ?11, name_enc = ?12, legacy_enc = ?13
         WHERE id = ?1",
    )?
    .execute(params![
        id,
        to_i64(p.size)?,
        to_i64(p.piece_len)?,
        to_i64(p.piece_count)?,
        to_i64(p.file_count)?,
        to_i64(p.info_size)?,
        // Private-source only if both the stored row and this commit are:
        // an upgrade never makes a public torrent private.
        (p.flags & !v2_marks)
            | (t.extra_flags & !flags::PRIVATE_SOURCE)
            | (flags_now & keep)
            | (flags_now & t.extra_flags & flags::PRIVATE_SOURCE)
            | kept_privacy
            | if private { flags::PRIVATE } else { 0 },
        t.metadata_at,
        new_v2,
        p.name,
        stored_name_raw(p).map(|(raw, _)| raw),
        stored_name_raw(p).map(|(_, enc)| enc),
        stored_legacy(p),
    ])?;
    conn.prepare_cached(
        "INSERT INTO torrent_files (torrent_id, codec, dict_id, data) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (torrent_id) DO UPDATE SET codec = excluded.codec, dict_id = excluded.dict_id,
             data = excluded.data",
    )?
    .execute(params![
        id,
        p.files.codec as u8,
        p.files.dict_id,
        p.files.data
    ])?;
    if let Some(raw) = kept_raw(codec, p) {
        conn.prepare_cached(
            "INSERT INTO torrent_raw (torrent_id, data) VALUES (?1, ?2)
             ON CONFLICT (torrent_id) DO UPDATE SET data = excluded.data",
        )?
        .execute(params![id, raw])?;
    }
    if let Some(e) = &p.enrichment {
        write_enrichment(conn, id, e)?;
        // Classified without your correction: the next background
        // enrichment classifies it again with it.
        conn.prepare_cached(
            "UPDATE torrent_parsed SET parser_ver = 0
             WHERE torrent_id = ?1
               AND EXISTS (SELECT 1 FROM class_corrections WHERE torrent_id = ?1)",
        )?
        .execute([id])?;
    }
    import::verified_upgrade(conn, id, private || p.flags & flags::PRIVATE != 0)?;
    if marked && held {
        conn.prepare_cached(
            "UPDATE import_quality SET repair = repair | ?2 WHERE torrent_id = ?1",
        )?
        .execute(params![id, import::repair::LEFT_BEHIND])?;
    }
    // The info-derived columns are this node's now, not the worker's
    // whose record wrote them (WK-12's attribution follows the columns):
    // purging that worker no longer reaches the row.
    if remote {
        conn.prepare_cached("DELETE FROM torrent_worker WHERE torrent_id = ?1")?
            .execute([id])?;
    }
    conn.prepare_cached("INSERT INTO reindex_log (torrent_id) VALUES (?1)")?
        .execute([id])?;
    Ok(true)
}

/// Clears [`flags::PRIVATE_SOURCE`], writing only when it's set. The
/// index carries the flag (`flag:private_source`) and reads a stored row
/// again only through `reindex_log`, so a real flip is logged in the same
/// transaction; one that changes nothing logs nothing
/// (X-import-merge-reindex).
fn make_public(conn: &Connection, id: i64) -> Result<()> {
    let changed = conn
        .prepare_cached(
            "UPDATE torrents SET flags = flags & ~?2 WHERE id = ?1 AND flags & ?2 != 0",
        )?
        .execute(params![id, flags::PRIVATE_SOURCE])?;
    if changed > 0 {
        log_reindex(conn, id)?;
    }
    Ok(())
}

/// Queues a stored row for the index to read again.
fn log_reindex(conn: &Connection, id: i64) -> Result<()> {
    conn.prepare_cached("INSERT INTO reindex_log (torrent_id) VALUES (?1)")?
        .execute([id])?;
    Ok(())
}

/// Marks torrent `id` for background enrichment when one of `mark`'s
/// sources has found it, it isn't stored as adult, and your own
/// correction doesn't say Not adult (which the pipeline's adult step
/// leaves alone, so nothing would ever clear the mark).
pub(crate) fn mark_adult_found(conn: &Connection, mark: AdultMark, id: i64) -> Result<()> {
    if mark.sources == 0 {
        return Ok(());
    }
    conn.prepare_cached(
        "UPDATE torrent_parsed SET parser_ver = 0
         WHERE torrent_id = ?1 AND parser_ver != 0 AND EXISTS (
             SELECT 1 FROM torrents WHERE id = ?1 AND sources & ?2 != 0
                 AND content_type IS NOT ?3)
             AND NOT EXISTS (
                 SELECT 1 FROM class_corrections WHERE torrent_id = ?1 AND adult = 0)",
    )?
    .execute(params![id, mark.sources as i64, mark.content_type])?;
    Ok(())
}

/// Sets source bits, writing only when one is new. The index's `source:`
/// terms come from these bits, and a stored row is read again only through
/// `reindex_log`, so a new bit is logged in the same transaction: an
/// import's merge, the crawler's sighting or a fetch of a stored torrent
/// would otherwise leave the index on the old sources. A call that adds
/// nothing logs nothing (X-import-merge-reindex).
fn add_sources(conn: &Connection, id: i64, bits: u64) -> Result<()> {
    if or_sources(conn, id, bits)? {
        log_reindex(conn, id)?;
    }
    Ok(())
}

/// [`add_sources`] without the log, for a row this transaction inserted
/// and logs itself (a promotion). Says whether a bit was new.
fn or_sources(conn: &Connection, id: i64, bits: u64) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "UPDATE torrents SET sources = sources | ?2 WHERE id = ?1 AND sources & ?2 != ?2",
        )?
        .execute(params![id, bits as i64])?
        > 0)
}

/// The active file dictionary `id` is stored: `Corrupt` only when the read
/// answered and it isn't there. A read that fails (a busy or locked store
/// above all) stays its own error, so a store that's only busy is never
/// reported as corrupt.
fn active_dict_present(conn: &Connection, id: i64) -> Result<()> {
    if codec_has(conn, id)? {
        Ok(())
    } else {
        Err(Error::Corrupt("active file dictionary is missing"))
    }
}

fn codec_has(conn: &Connection, id: i64) -> rusqlite::Result<bool> {
    conn.query_row("SELECT 1 FROM zstd_dicts WHERE id = ?1", [id], |_| Ok(()))
        .optional()
        .map(|r| r.is_some())
}

/// Two indexed lookups. Written with `OR`, SQLite scans the whole table.
const FIND_BY_HASH: &str = "SELECT id FROM torrents WHERE info_hash = ?1
     UNION ALL
     SELECT id FROM torrents
     WHERE info_hash_v2 IS NOT NULL AND substr(info_hash_v2, 1, 20) = ?1
     LIMIT 1";

/// Whether another row than `?2` holds the truncated v2 hash `?1`, read
/// through the partial `torrents_v2` index.
const V2_TAKEN: &str = "SELECT 1 FROM torrents
     WHERE info_hash_v2 IS NOT NULL AND substr(info_hash_v2, 1, 20) = ?1 AND id != ?2";

/// Every stored torrent under a swarm hash, as either of its own: what a
/// hold on it deletes.
const ALL_BY_HASH: &str = "SELECT id FROM torrents WHERE info_hash = ?1
     UNION
     SELECT id FROM torrents
     WHERE info_hash_v2 IS NOT NULL AND substr(info_hash_v2, 1, 20) = ?1";

/// Deletes, in `tx`'s transaction, every stored torrent under any of
/// `hashes` or a hash paired with one of them ([`pairs`]), as its own v1
/// hash or its truncated v2 hash, and logs each for the search indexer.
/// Returns the deleted ids, each once.
pub(crate) fn delete_stored_under(tx: &Connection, hashes: &[[u8; 20]]) -> Result<Vec<i64>> {
    if hashes.is_empty() {
        return Ok(Vec::new());
    }
    delete_stored_exact(tx, &pairs::with_partners(tx, hashes)?)
}

/// [`delete_stored_under`] for `hashes` as given, their partners already
/// among them.
pub(crate) fn delete_stored_exact(tx: &Connection, hashes: &[[u8; 20]]) -> Result<Vec<i64>> {
    let mut ids = Vec::new();
    if hashes.is_empty() {
        return Ok(ids);
    }
    // As [`ALL_BY_HASH`], one index seek each: a `UNION` would build a
    // temporary b-tree per hash, which costs more than the seeks.
    let mut v1 = tx.prepare_cached("SELECT id FROM torrents WHERE info_hash = ?1")?;
    let mut v2 = tx.prepare_cached(
        "SELECT id FROM torrents
         WHERE info_hash_v2 IS NOT NULL AND substr(info_hash_v2, 1, 20) = ?1",
    )?;
    // Cached: the delete carries Insights' trigger.
    let mut delete = tx.prepare_cached("DELETE FROM torrents WHERE id = ?1")?;
    let mut log = tx.prepare_cached("INSERT INTO reindex_log (torrent_id) VALUES (?1)")?;
    let mut found = Vec::new();
    for h in hashes {
        found.clear();
        for stmt in [&mut v1, &mut v2] {
            let mut rows = stmt.query([&h[..]])?;
            while let Some(r) = rows.next()? {
                found.push(r.get::<_, i64>(0)?);
            }
        }
        for &id in &found {
            // Gone already when another hash found it.
            if delete.execute([id])? > 0 {
                log.execute([id])?;
                ids.push(id);
            }
        }
    }
    #[cfg(test)]
    if !ids.is_empty() && FAIL_AFTER_DELETE.with(std::cell::Cell::get) {
        return Err(Error::Invalid("fail point"));
    }
    Ok(ids)
}

/// Deletes stored torrents `ids`, in `tx`'s transaction, and logs each for
/// the search indexer. Returns the ids that were stored.
pub(crate) fn delete_stored_ids(tx: &Connection, ids: &[i64]) -> Result<Vec<i64>> {
    // Cached: the delete carries Insights' trigger.
    let mut delete = tx.prepare_cached("DELETE FROM torrents WHERE id = ?1")?;
    let mut log = tx.prepare_cached("INSERT INTO reindex_log (torrent_id) VALUES (?1)")?;
    let mut out = Vec::new();
    for &id in ids {
        if delete.execute([id])? > 0 {
            log.execute([id])?;
            out.push(id);
        }
    }
    Ok(out)
}

#[cfg(test)]
thread_local! {
    /// Fails [`delete_stored_under`] once it has deleted something, for
    /// the tests that a failed transaction keeps neither change.
    pub(crate) static FAIL_AFTER_DELETE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The ids [`ALL_BY_HASH`] finds under `hash`.
pub(crate) fn all_by_hash(tx: &Connection, hash: &[u8]) -> Result<Vec<i64>> {
    Ok(tx
        .prepare_cached(ALL_BY_HASH)?
        .query_map([hash], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?)
}

/// Begins a write transaction, taking the write lock up front (`BEGIN
/// IMMEDIATE`) and waiting for it up to the busy timeout. A deferred one
/// that reads first would get SQLITE_BUSY at once when its first write
/// finds another connection holding the lock (a WAL scrub's checkpoint,
/// say): SQLite doesn't wait to upgrade a read to a write. New write
/// transactions should use this whether or not they read first; it costs
/// nothing measurable and removes the trap.
pub(crate) fn begin_write(conn: &mut Connection) -> rusqlite::Result<rusqlite::Transaction<'_>> {
    conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
}

pub(crate) fn find_any(
    conn: &Connection,
    hashes: impl Iterator<Item = InfoHash>,
) -> Result<Option<i64>> {
    let mut stmt = conn.prepare_cached(FIND_BY_HASH)?;
    for h in hashes {
        if let Some(id) = stmt.query_row([&h.0[..]], |r| r.get(0)).optional()? {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

fn derive_flags(info: &Info) -> i64 {
    let mut f = 0;
    let mut set = |cond: bool, bit: i64| {
        if cond {
            f |= bit;
        }
    };
    set(info.private, flags::PRIVATE);
    set(info.v2.is_some(), flags::V2);
    set(info.version == MetaVersion::Hybrid, flags::HYBRID);
    set(info.files.iter().any(|f| f.is_padding()), flags::PADDING);
    set(
        info.files
            .iter()
            .any(|f| f.attrs.contains(FileAttrs::SYMLINK)),
        flags::SYMLINKS,
    );
    set(info.single_file, flags::SINGLE_FILE);
    set(!info.warnings.is_empty(), flags::WARNINGS);
    f
}

/// The files as [`prepare`] stores them.
fn stored_files(info: &Info) -> std::borrow::Cow<'_, [File]> {
    if info.files.iter().all(|f| f.symlink_target.is_none()) {
        return std::borrow::Cow::Borrowed(&info.files);
    }
    let mut files = info.files.clone();
    for f in &mut files {
        f.symlink_target = None;
    }
    std::borrow::Cow::Owned(files)
}

/// The raw name bytes a commit stores, whoever prepared the row: only
/// bytes that decode under their own encoding, with no replacement
/// character, to exactly the row's name. Any others are left out and the
/// name is kept.
fn stored_name_raw(p: &Prepared) -> Option<(&[u8], u8)> {
    let (raw, enc) = p.name_raw.as_ref()?;
    name_raw_ok(&p.name, raw, *enc).then_some((raw.as_slice(), *enc))
}

/// The legacy encoding id a commit stores: one metainfo picks for names,
/// UTF-8 included.
fn stored_legacy(p: &Prepared) -> Option<u8> {
    p.legacy_enc.filter(|&e| legacy_ok(e))
}

/// Whether `enc` is an encoding id a stored legacy encoding may hold: one
/// metainfo picks for names, UTF-8 included.
fn legacy_ok(enc: u8) -> bool {
    TextEncoding::from_id(enc).is_some_and(|e| !NOT_NAME_ENCODINGS.contains(&e.name()))
}

/// A stored torrent's legacy encoding: its `legacy_enc` where it holds
/// one (UTF-8 included), else (a row the column is empty for, or from a
/// worker that doesn't send it) its raw name's encoding or its file
/// tree's, where either isn't UTF-8. `None` where none of them gives one.
pub fn legacy_of(
    legacy_enc: Option<i64>,
    name_enc: Option<i64>,
    tree: TextEncoding,
) -> Option<TextEncoding> {
    let id = |e: Option<i64>| {
        e.and_then(|e| u8::try_from(e).ok())
            .filter(|&e| legacy_ok(e))
            .and_then(TextEncoding::from_id)
    };
    id(legacy_enc)
        .or_else(|| id(name_enc).filter(|&e| e != TextEncoding::UTF8))
        .or_else(|| (tree != TextEncoding::UTF8).then_some(tree))
}

/// Encodings metainfo never picks for a name: a raw name held in one is
/// never stored (as the results wire decoder refuses them).
const NOT_NAME_ENCODINGS: [&str; 4] = ["UTF-16BE", "UTF-16LE", "x-user-defined", "replacement"];

/// The rule a stored raw name meets: an encoding other than UTF-8 (a
/// UTF-8 name keeps no raw bytes) that metainfo picks for names, bytes
/// that decode under it with no replacement character to exactly `name`,
/// and pass [`reads_alike`].
pub(crate) fn name_raw_ok(name: &str, raw: &[u8], enc: u8) -> bool {
    match TextEncoding::from_id(enc) {
        Some(e) if e != TextEncoding::UTF8 && !NOT_NAME_ENCODINGS.contains(&e.name()) => {
            e.decode_exact(raw).as_deref() == Some(name) && reads_alike(e, raw)
        }
        _ => false,
    }
}

/// True when `bytes` decode under `enc` with no replacement character and,
/// for an `enc` other than UTF-8, either aren't valid UTF-8 or decode as
/// UTF-8 to the same text.
pub(crate) fn reads_alike(enc: TextEncoding, bytes: &[u8]) -> bool {
    let Some(text) = enc.decode_exact(bytes) else {
        return false;
    };
    if enc == TextEncoding::UTF8 {
        return true;
    }
    match std::str::from_utf8(bytes) {
        Ok(u) => u == text,
        Err(_) => true,
    }
}

/// The archive copy a commit may write, whoever prepared it: one
/// [`raw_fits_row`] accepts.
fn kept_raw<'p>(codec: &BlobCodec, p: &'p Prepared) -> Option<&'p [u8]> {
    let raw = p.raw.as_deref()?;
    let name_raw = p.name_raw.as_ref().map(|(raw, enc)| (raw.as_slice(), *enc));
    let files = &p.files;
    raw_fits_row(
        codec,
        raw,
        &p.name,
        name_raw,
        stored_legacy(p).map(i64::from),
        files.codec,
        files.dict_id,
        &files.data,
    )
    .then_some(raw)
}

/// Whether `raw` may be archived beside a row named `name`, with its raw
/// name bytes and their encoding id when it has them, its `legacy_enc`
/// column, and the given file-tree blob ([`kept_raw`]).
///
/// The copy must pass [`archive_safe`], and metainfo must derive from it
/// ([`archive_info`]) exactly the row's name and the row's file paths, in
/// order, decoded as the row decodes them, with the copy's name and each
/// path segment passing [`reads_alike`]. The copy's name and each of its
/// path segments, as its bytes ([`archive_forms`]), must read only as the
/// row's other readings hold ([`reads_within`]). The row's raw name,
/// when it has one, must meet [`name_raw_ok`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn raw_fits_row(
    codec: &BlobCodec,
    raw: &[u8],
    name: &str,
    name_raw: Option<(&[u8], u8)>,
    legacy_enc: Option<i64>,
    files_codec: Codec,
    dict_id: Option<i64>,
    files: &[u8],
) -> bool {
    if let Some((bytes, enc)) = name_raw
        && !name_raw_ok(name, bytes, enc)
    {
        return false;
    }
    let Some((_, tree)) = copy_derives(codec, raw, name, files_codec, dict_id, files) else {
        return false;
    };
    // The copy's own bytes: each reads only as the row's readings hold.
    let Some(forms) = archive_forms(raw) else {
        return false;
    };
    let legacy = legacy_of(
        legacy_enc,
        name_raw.map(|(_, e)| i64::from(e)),
        tree.encoding,
    )
    .unwrap_or(TextEncoding::UTF8);
    reads_within(&forms.name, name, legacy)
        && forms.paths.len() == tree.files.len()
        && forms.paths.iter().zip(&tree.files).all(|(raw, t)| {
            raw.len() == t.path.len()
                && raw
                    .iter()
                    .zip(&t.path)
                    .all(|(r, s)| reads_within(r, &tree.encoding.decode(s), legacy))
        })
}

/// The legacy encoding id metainfo reads in archive copy `raw`, where the
/// copy derives the row named `name` with the given file-tree blob
/// ([`copy_derives`]).
pub(crate) fn copy_legacy(
    codec: &BlobCodec,
    raw: &[u8],
    name: &str,
    files_codec: Codec,
    dict_id: Option<i64>,
    files: &[u8],
) -> Option<u8> {
    copy_derives(codec, raw, name, files_codec, dict_id, files)
        .map(|(info, _)| info.legacy_encoding.id())
}

/// The info metainfo derives from archive copy `raw` and the row's file
/// tree, where the copy passes [`archive_safe`] and metainfo derives from
/// it ([`archive_info`]) exactly the row's name and the row's file paths,
/// in order, decoded as the row decodes them, with the copy's name and
/// each path segment passing [`reads_alike`].
fn copy_derives(
    codec: &BlobCodec,
    raw: &[u8],
    name: &str,
    files_codec: Codec,
    dict_id: Option<i64>,
    files: &[u8],
) -> Option<(Info, filetree::FileTree)> {
    if !archive_safe(raw) {
        return None;
    }
    let info = archive_info(raw)?;
    if info.name.decode() != name
        || !reads_alike(info.name.encoding, &info.name.raw)
        || !info
            .files
            .iter()
            .flat_map(|f| &f.path)
            .all(|s| reads_alike(info.path_encoding, s))
    {
        return None;
    }
    let data = codec
        .decompress_capped(files_codec, dict_id, files, KEPT_RAW_TREE_CAP)
        .ok()?;
    let tree = filetree::decode(&data).ok()?;
    let decoded = |enc: TextEncoding, path: &[Vec<u8>]| -> Vec<String> {
        path.iter().map(|s| enc.decode(s).into_owned()).collect()
    };
    let same_paths =
        tree.files.len() == info.files.len()
            && tree.files.iter().zip(&info.files).all(|(t, a)| {
                decoded(tree.encoding, &t.path) == decoded(info.path_encoding, &a.path)
            });
    same_paths.then_some((info, tree))
}

/// The largest file tree [`kept_raw`] decompresses to compare.
const KEPT_RAW_TREE_CAP: usize = 64 << 20;

fn to_i64(v: u64) -> Result<i64> {
    i64::try_from(v).map_err(|_| Error::Corrupt("integer out of SQLite range"))
}

/// Reads a column that must hold a non-negative integer.
fn get_u64(r: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<u64> {
    let v: i64 = r.get(idx)?;
    u64::try_from(v).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Integer, Box::new(e))
    })
}

/// Puts stored torrents `ids` aside, in `c`'s transaction, when the engine
/// that judged them was loaded at core epoch `judged` and the store's
/// [`CORE_EPOCH_KEY`] has moved past it: a change to your rules or the
/// packs committed after they were judged. Returns how many it put aside.
pub(crate) fn note_core_written(c: &Connection, judged: i64, ids: &[i64]) -> Result<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    let now: i64 = c
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [CORE_EPOCH_KEY],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    if judged >= now {
        return Ok(0);
    }
    list_pending::hide_ids(c, ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        static PANICS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        static PANICKED: std::cell::RefCell<Vec<&'static str>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    pub(crate) fn panic_where(what: &'static str) {
        if PANICS.with(|p| p.get()) {
            PANICKED.with(|p| p.borrow_mut().push(what));
            panic!("injected");
        }
    }

    /// What follows a batch's commit can't take it back: a panic there
    /// leaves it written, and the connection as it was.
    #[test]
    fn a_batch_stands_when_what_follows_it_panics() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let source = store.register_source("dht", "1", 0).unwrap();
        let key = InfoHash([1; 20]);
        let hashes = [[2; 20]];
        let ended = [(key, source)];
        let batch = WriteBatch {
            queue: QueueDelta {
                ended: &ended,
                added: &[],
            },
            cohorts: &[CohortCount {
                cohort: 1,
                source,
                stage: 1,
                reason: 0,
                count: 5,
            }],
            filtered: &[Filtered {
                hashes: &hashes,
                rule: "CS-4a",
                action: 0,
                held: Some(Held::Quarantine),
                sealed: None,
                evidence: &[],
                at: 1,
                expires_at: 10,
                adult_hold: false,
            }],
            ..WriteBatch::default()
        };
        PANICS.with(|p| p.set(true));
        let written = store.write(&batch);
        store.scrub_wal();
        PANICS.with(|p| p.set(false));
        written.unwrap();
        assert_eq!(PANICKED.with(|p| p.take()), ["fold", "scrub"]);
        assert!(store.scrub_pending);
        assert_eq!(
            store.quarantine_rule(&hashes[0]).unwrap().as_deref(),
            Some("CS-4a")
        );
        let busy: i64 = store
            .conn
            .query_row("PRAGMA busy_timeout", [], |r| r.get(0))
            .unwrap();
        assert_eq!(busy, schema::BUSY_TIMEOUT.as_millis() as i64);
        store.scrub_wal();
        assert!(!store.scrub_pending);
    }

    /// Claims taken off a stored torrent that panic when they're asked
    /// whether they shape its record count as ones that do.
    #[test]
    fn claims_are_taken_off_when_their_shape_panics() {
        for panics in [false, true] {
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let source = store.register_source("feed", "1", 0).unwrap();
            let row = "INSERT INTO torrents (info_hash, name, size, piece_len, piece_count,
                           file_count, info_size, flags, discovered_at, metadata_at, last_seen_at)
                       VALUES (?1, 'x', 1, 1, 1, 1, 1, 0, 1, 1, 1)";
            store.conn.execute(row, [&[1; 20][..]]).unwrap();
            let id = store.conn.last_insert_rowid();
            let claims = claims::Claims {
                name: Some("Garden Tour".into()),
                ..claims::Claims::default()
            };
            assert!(store.put_claims(id, source, &claims, false).unwrap());
            let off = unverified::RefiledClaims {
                torrent_id: id,
                source,
                filtered: None,
            };
            PANICS.with(|p| p.set(panics));
            let done = store.refile_claims(&[off], || true);
            PANICS.with(|p| p.set(false));
            let done = done.unwrap().unwrap();
            assert_eq!((done.claims, done.rederive), (1, panics));
            assert!(store.torrent_claims(id).unwrap().is_empty());
        }
    }

    /// A stored torrent whose file list panics when it's read for its
    /// signature is held all the same, without one: by a rule, a report or
    /// a confirmation.
    #[test]
    fn a_hold_is_written_when_its_list_panics() {
        for how in ["refiled", "reported", "confirmed"] {
            held_when_the_list_panics(how);
        }
    }

    fn held_when_the_list_panics(how: &str) {
        use lodestar_bencode::{OwnedValue, to_vec};
        for panics in [false, true] {
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let source = store.register_source("dht", "1", 0).unwrap();
            let raw = to_vec(&OwnedValue::Dict(
                [
                    (b"length".to_vec(), OwnedValue::Int(900 << 20)),
                    (b"name".to_vec(), OwnedValue::Bytes(b"Garden Tour".to_vec())),
                    (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
                    (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
                ]
                .into_iter()
                .collect(),
            ));
            let info = Info::parse(&raw).unwrap();
            let put = store.insert(&[NewTorrent {
                info: &info,
                raw_info: Some(&raw),
                discovered_at: 1,
                metadata_at: 1,
                extra_flags: 0,
                source,
            }]);
            let id = put.unwrap()[0].id();
            let hashes = [info.primary_hash().0];
            let refiled = Refiled {
                id,
                filtered: Filtered {
                    hashes: &hashes,
                    rule: "CS-0a",
                    action: 0,
                    held: Some(Held::Quarantine),
                    sealed: None,
                    evidence: &[],
                    at: 1,
                    expires_at: 10,
                    adult_hold: false,
                },
                flags: 0,
            };
            let generation = store.class_gen().unwrap();
            PANICS.with(|p| p.set(panics));
            let sigs = match how {
                "refiled" => store
                    .set_marks_rejudged(generation, &[refiled], &[])
                    .map(|n| n.expect("written")),
                "reported" => store.report_cs_hashes(&hashes, 1, 1).map(|f| f.sigs.len()),
                _ => store.confirm_cs(&hashes[0], 0, 1).map(|f| f.sigs.len()),
            };
            PANICS.with(|p| p.set(false));
            let sigs = sigs.unwrap();
            assert_eq!(PANICKED.with(|p| p.take()).contains(&"list"), panics);
            assert!(store.torrent_any(id).unwrap().is_none(), "{how}");
            if how != "refiled" {
                assert_eq!(store.filter_state().unwrap().cs_hashes.len(), 1, "{how}");
                assert_eq!(sigs, usize::from(!panics), "{how}");
                assert_eq!(store.cs_sigs().unwrap().len(), sigs, "{how}");
                continue;
            }
            let sig: Option<i64> = store
                .conn
                .query_row(
                    "SELECT sig FROM quarantine WHERE hash = ?1",
                    [&hashes[0][..]],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(sig.is_none(), panics);
        }
    }

    #[test]
    fn reads_alike_cases() {
        let gbk = TextEncoding::for_label(b"gbk").unwrap();
        assert!(reads_alike(gbk, &[0xd6, 0xd0, 0xce, 0xc4]));
        assert!(reads_alike(gbk, b"plain"));
        assert!(!reads_alike(gbk, b"a\x81"), "case a");
        assert!(!reads_alike(gbk, "Тест".as_bytes()), "case b");
        assert!(reads_alike(TextEncoding::UTF8, "Тест".as_bytes()));
        assert!(!reads_alike(TextEncoding::UTF8, b"a\xff"));
        let jis = TextEncoding::for_label(b"iso-2022-jp").unwrap();
        assert!(!reads_alike(jis, b"\x1b(IAB\x1b(B"), "case c");
    }

    #[test]
    fn name_raw_ok_cases() {
        let gbk = TextEncoding::for_label(b"gbk").unwrap();
        assert!(name_raw_ok("中文", &[0xd6, 0xd0, 0xce, 0xc4], gbk.id()));
        // Bytes that aren't UTF-8, so only the encoding decides.
        let le = TextEncoding::for_label(b"utf-16le").unwrap();
        let bytes = [0x41, 0x8c];
        let text = le.decode_exact(&bytes).unwrap().into_owned();
        assert!(reads_alike(le, &bytes));
        assert!(!name_raw_ok(&text, &bytes, le.id()), "case a");
        assert!(!name_raw_ok("AB", b"AB", TextEncoding::UTF8.id()), "case b");
    }

    /// X-import-rate-1m: bulk writes change only this connection's page
    /// cache and WAL auto-checkpoint, and setting them back restores
    /// SQLite's defaults. Another connection keeps the defaults throughout.
    #[test]
    fn bulk_writes_tune_only_this_connection_and_go_back() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let store = Store::open(&db, StoreConfig::default()).unwrap();
        let other = Store::open(&db, StoreConfig::default()).unwrap();
        let read = |s: &Store| {
            let cache: i64 = s
                .conn
                .pragma_query_value(None, "cache_size", |r| r.get(0))
                .unwrap();
            let checkpoint: i64 = s
                .conn
                .pragma_query_value(None, "wal_autocheckpoint", |r| r.get(0))
                .unwrap();
            (cache, checkpoint)
        };
        let defaults = (-DEFAULT_CACHE_KIB, DEFAULT_CHECKPOINT_PAGES);
        assert_eq!(read(&store), defaults, "SQLite's own defaults");
        store.set_bulk_writes(Some(1024)).unwrap();
        assert_eq!(
            read(&store),
            (-(BULK_CACHE_MIB as i64) * 1024, BULK_CHECKPOINT_PAGES),
            "held to the most"
        );
        assert_eq!(read(&other), defaults);
        store.set_bulk_writes(Some(64)).unwrap();
        assert_eq!(read(&store).0, -64 * 1024, "the caller's size below it");
        store.set_bulk_writes(Some(0)).unwrap();
        assert_eq!(
            read(&store).0,
            -DEFAULT_CACHE_KIB,
            "never below SQLite's own"
        );
        store.set_bulk_writes(None).unwrap();
        assert_eq!(read(&store), defaults);
    }

    /// A store with an active file dictionary, on disk, and a second
    /// connection holding it exclusively (as an import does).
    fn store_with_dict(dir: &std::path::Path) -> std::path::PathBuf {
        let db = dir.join("lodestar.db");
        let store = Store::open(&db, StoreConfig::default()).unwrap();
        store
            .conn
            .execute(
                "INSERT INTO zstd_dicts (id, kind, created_at, samples, data) \
                 VALUES (7, 'file', 1, 1, x'00')",
                [],
            )
            .unwrap();
        store
            .conn
            .execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, 7)",
                [FILE_DICT_SETTING],
            )
            .unwrap();
        drop(store);
        db
    }

    fn hold_exclusively(db: &std::path::Path) -> rusqlite::Connection {
        let c = rusqlite::Connection::open(db).unwrap();
        c.pragma_update(None, "locking_mode", "EXCLUSIVE").unwrap();
        c.execute_batch("BEGIN IMMEDIATE; COMMIT;").unwrap();
        c
    }

    /// The active-dictionary check maps a refused read to the busy error,
    /// not to `Corrupt`; a dictionary that's really missing is `Corrupt`.
    #[test]
    fn a_busy_dictionary_check_is_busy_and_a_missing_one_is_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let db = store_with_dict(dir.path());
        let read_only = || {
            rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap()
        };
        // Free: present, and an id that isn't stored is corrupt.
        let reader = read_only();
        active_dict_present(&reader, 7).unwrap();
        let missing = active_dict_present(&reader, 8).unwrap_err();
        assert!(matches!(missing, Error::Corrupt(_)), "{missing}");
        assert!(!missing.is_busy());
        // The lock can't be taken while another connection has the store
        // open, so the reader opens again once it's held.
        drop(reader);

        // Held: no wait (busy timeout 0), and the error says busy.
        let held = hold_exclusively(&db);
        let reader = read_only();
        reader.busy_timeout(std::time::Duration::ZERO).unwrap();
        let busy = active_dict_present(&reader, 7).unwrap_err();
        assert!(busy.is_busy(), "{busy}");
        let says = busy.to_string();
        assert!(
            says.contains("try again") && !says.contains("corrupt"),
            "{says}"
        );
        assert!(!matches!(busy, Error::Corrupt(_)));
        drop(held);
        active_dict_present(&reader, 7).unwrap();
    }

    /// Opening a store another connection holds exclusively fails as busy
    /// once the busy timeout runs out, never as corrupt; free again, it
    /// opens, and a store whose active dictionary is gone is corrupt.
    #[test]
    fn opening_a_held_store_is_busy_never_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let db = store_with_dict(dir.path());
        let held = hold_exclusively(&db);
        let began = std::time::Instant::now();
        let e = Store::open_reader(&db, StoreConfig::default()).unwrap_err();
        assert!(e.is_busy(), "{e}");
        // Bounded by the store's busy timeout, with room to spare.
        assert!(began.elapsed() < std::time::Duration::from_secs(60));
        drop(held);
        Store::open_reader(&db, StoreConfig::default()).unwrap();

        let c = rusqlite::Connection::open(&db).unwrap();
        c.execute("DELETE FROM zstd_dicts WHERE id = 7", [])
            .unwrap();
        drop(c);
        let e = Store::open_reader(&db, StoreConfig::default()).unwrap_err();
        assert!(matches!(e, Error::Corrupt(_)), "{e}");
    }

    #[test]
    fn hash_lookup_uses_indexes() {
        let store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let plan: Vec<String> = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {FIND_BY_HASH}"))
            .unwrap()
            .query_map([&[0u8; 20][..]], |r| r.get(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(
            plan.iter().all(|step| !step.starts_with("SCAN")),
            "{plan:?}"
        );
        assert!(
            plan.iter().any(|step| step.contains("torrents_v2")),
            "{plan:?}"
        );
    }

    /// The upgrade's check that another row holds a dict's v2 hash reads
    /// the partial `torrents_v2` index, not the whole table.
    #[test]
    fn the_v2_taken_check_uses_the_v2_index() {
        let store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let plan: Vec<String> = store
            .conn
            .prepare(&format!("EXPLAIN QUERY PLAN {V2_TAKEN}"))
            .unwrap()
            .query_map(params![&[0u8; 20][..], 1], |r| r.get(3))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(
            plan.iter().all(|step| !step.starts_with("SCAN")),
            "{plan:?}"
        );
        assert!(
            plan.iter().any(|step| step.contains("torrents_v2")),
            "{plan:?}"
        );
    }

    /// A worker's file tree is refused by its shape, before any path is
    /// built (WK-9): deeper than metainfo's 64, more than its 200,000
    /// files, or more path components than the caller allows. A deep chain
    /// of a few hundred KB is refused with no path built.
    #[test]
    fn decode_files_refuses_a_tree_over_its_shape_limits() {
        use lodestar_metainfo::{File, FileAttrs, FileHashes, TextEncoding};
        let file = |path: Vec<Vec<u8>>| File {
            path,
            size: 1,
            attrs: FileAttrs::empty(),
            symlink_target: None,
            pieces_root: None,
            hashes: FileHashes::default(),
        };
        let raw = |files: &[File]| Compressed {
            codec: Codec::Raw,
            dict_id: None,
            data: filetree::encode(files, TextEncoding::UTF8).unwrap(),
        };
        let p = Preparer::from_dict(None, 3, false);
        let deep = |d: usize| raw(&[file((0..d).map(|i| vec![b'a' + (i % 26) as u8]).collect())]);
        let max = 64 << 20;
        let any = u64::MAX;
        let (tree, _, shape) = p.decode_files(&deep(64), max, any, any).unwrap();
        assert_eq!(tree.files[0].path.len(), 64, "depth 64 is accepted");
        let parts = shape.components;
        assert_eq!(parts, (1..=63).sum::<u64>() + 64);
        assert!(
            p.decode_files(&deep(65), max, any, any).is_err(),
            "depth 65 isn't"
        );
        // Exactly the components allowed, then one fewer; the same for bytes.
        assert!(p.decode_files(&deep(64), max, parts, any).is_ok());
        assert!(p.decode_files(&deep(64), max, parts - 1, any).is_err());
        let bytes = shape.path_bytes;
        assert_eq!(bytes, (1..=64).sum::<u64>(), "one byte a name");
        assert!(p.decode_files(&deep(64), max, any, bytes).is_ok());
        assert!(p.decode_files(&deep(64), max, any, bytes - 1).is_err());
        let many = |n: usize| {
            let files: Vec<File> = (0..n)
                .map(|i| file(vec![format!("{i}").into_bytes()]))
                .collect();
            raw(&files)
        };
        assert!(p.decode_files(&many(200_000), max, any, any).is_ok());
        assert!(
            p.decode_files(&many(200_001), max, any, any).is_err(),
            "200,001 files"
        );
        // A 60,000-deep chain in under 300 KB: refused by its shape.
        let mut chain = vec![filetree::FORMAT_VERSION, 0, TextEncoding::UTF8.id()];
        let put = |out: &mut Vec<u8>, mut v: u64| loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                break;
            }
            out.push(b | 0x80);
        };
        put(&mut chain, 60_000);
        put(&mut chain, 1);
        for i in 0..60_000 {
            put(&mut chain, i);
        }
        chain.extend(std::iter::repeat_n(0, 60_000));
        put(&mut chain, 60_000);
        chain.extend([0, 7]);
        assert!(chain.len() < 300 << 10);
        let blob = Compressed {
            codec: Codec::Raw,
            dict_id: None,
            data: chain,
        };
        assert!(p.decode_files(&blob, max, any, any).is_err());
    }

    /// One long directory name under many files is cheap as a blob and
    /// costly to decode (every file copies it): a name or path over
    /// metainfo's 4,096 bytes is refused by its shape, and so is a tree
    /// whose paths sum past the caller's budget, raw or zstd at the 16 MiB
    /// cap (WK-9, from the security review).
    #[test]
    fn a_long_directory_name_times_many_files_is_refused() {
        use lodestar_metainfo::{File, FileAttrs, FileHashes, TextEncoding};
        let tree = |dir_len: usize, files: usize| {
            let dir = vec![b'x'; dir_len];
            let files: Vec<File> = (0..files)
                .map(|i| File {
                    path: vec![dir.clone(), format!("{i}").into_bytes()],
                    size: 1,
                    attrs: FileAttrs::empty(),
                    symlink_target: None,
                    pieces_root: None,
                    hashes: FileHashes::default(),
                })
                .collect();
            filetree::encode(&files, TextEncoding::UTF8).unwrap()
        };
        let p = Preparer::from_dict(None, 3, false);
        let any = u64::MAX;
        let cap = 16 << 20;
        // A 400 KB name under 2,000 files: 800 MB of paths from 413 KB.
        let long = tree(400_000, 2_000);
        assert!(long.len() < 420_000, "{} bytes", long.len());
        let shape = filetree::shape(&long, usize::MAX, usize::MAX).unwrap();
        assert!(shape.path_bytes > 800_000_000);
        let raw = Compressed {
            codec: Codec::Raw,
            dict_id: None,
            data: long,
        };
        assert!(
            p.decode_files(&raw, cap, any, any).is_err(),
            "a path over 4,096 bytes"
        );
        // Names within the limit, but 30,000 files under a 4,000-byte
        // directory: 120 MB of paths in about 150 KB, compressed to less.
        let wide = tree(4_000, 30_000);
        let shape = filetree::shape(&wide, usize::MAX, usize::MAX).unwrap();
        assert!(shape.path_bytes > 120_000_000 && shape.longest_path <= 4_096);
        let z = BlobCodec::new(19).compress(&wide).unwrap();
        assert!(z.data.len() < 64 << 10);
        assert!(
            p.decode_files(&z, cap, any, cap as u64).is_err(),
            "over the record's budget"
        );
        assert!(
            p.decode_files(&z, cap, any, any).is_ok(),
            "only the budget refuses it"
        );
    }

    /// A preparer built from the active dictionary's bytes prepares the
    /// same bytes as the store's own, with and without a dictionary and
    /// with archiving on (WK-7: a worker gets the dictionary, not a store).
    #[test]
    fn a_preparer_from_the_dictionary_matches_the_stores() {
        use lodestar_bencode::{OwnedValue, to_vec};
        let info = |i: usize| {
            let files = (0..6)
                .map(|f| {
                    OwnedValue::Dict(
                        [
                            (b"length".to_vec(), OwnedValue::Int(1 << 20)),
                            (
                                b"path".to_vec(),
                                OwnedValue::List(vec![OwnedValue::from(
                                    format!("Show.S01E{f:02}.1080p.WEB-DL-{i}.mkv").as_str(),
                                )]),
                            ),
                        ]
                        .into_iter()
                        .collect(),
                    )
                })
                .collect();
            to_vec(&OwnedValue::Dict(
                [
                    (b"files".to_vec(), OwnedValue::List(files)),
                    (
                        b"name".to_vec(),
                        OwnedValue::from(format!("Show {i}").as_str()),
                    ),
                    (b"piece length".to_vec(), OwnedValue::Int(1 << 18)),
                    (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20 * 24])),
                    (b"private".to_vec(), OwnedValue::Int(0)),
                ]
                .into_iter()
                .collect(),
            ))
        };
        let raws: Vec<Vec<u8>> = (0..400).map(info).collect();
        let samples: Vec<Vec<u8>> = raws.iter().map(|r| r[..r.len() - 520].to_vec()).collect();
        let dict = compress::train(&samples, 8 << 10).unwrap();
        for (archive_raw, with_dict) in [(false, false), (false, true), (true, true)] {
            let config = StoreConfig {
                archive_raw,
                ..StoreConfig::default()
            };
            let mut store = Store::open_in_memory(config.clone()).unwrap();
            let shipped = with_dict.then(|| {
                store.codec.add_dict(7, dict.clone());
                store.codec.set_active(Some(7));
                (7, dict.clone())
            });
            let mut ours = store.preparer();
            let mut theirs =
                Preparer::from_dict(shipped, config.compression_level, config.archive_raw);
            assert_eq!(theirs.dict_id(), with_dict.then_some(7));
            for raw in raws.iter().take(20) {
                let parsed = Info::parse(raw).unwrap();
                let a = ours.prepare(&parsed, Some(raw)).unwrap();
                let b = theirs.prepare(&parsed, Some(raw)).unwrap();
                assert_eq!(a, b);
                assert_eq!(b.files.dict_id, with_dict.then_some(7));
                assert_eq!(b.raw.is_some(), archive_raw);
                // A worker's blob decodes, under the coordinator's
                // dictionaries, to the tree the local path stores (WK-9).
                let (tree, took, shape) = ours
                    .decode_files(&b.files, 1 << 20, 1 << 20, 1 << 20)
                    .unwrap();
                assert_eq!(shape.components, 6, "six files, one component each");
                assert!(
                    ours.decode_files(&b.files, 1 << 20, 5, 1 << 20).is_err(),
                    "over its components"
                );
                assert_eq!(
                    tree,
                    FileTree {
                        encoding: parsed.path_encoding,
                        files: parsed.files.clone(),
                    }
                );
                assert_eq!(
                    took,
                    filetree::encode(&parsed.files, parsed.path_encoding)
                        .unwrap()
                        .len()
                );
                assert!(
                    ours.decode_files(&b.files, took - 1, 1 << 20, 1 << 20)
                        .is_err(),
                    "over its cap"
                );
            }
            assert_eq!(ours.has_dict(7), with_dict);
            assert!(!ours.has_dict(8));
        }
    }

    fn listed(path: Vec<Vec<u8>>, size: u64) -> lodestar_metainfo::File {
        lodestar_metainfo::File {
            path,
            size,
            attrs: lodestar_metainfo::FileAttrs::empty(),
            symlink_target: None,
            pieces_root: None,
            hashes: lodestar_metainfo::FileHashes::default(),
        }
    }

    /// A file list stored as a writer stores it, read back through the
    /// store's own read.
    fn read_back(files: &[lodestar_metainfo::File]) -> Result<FileTree> {
        let raw = filetree::encode(files, lodestar_metainfo::TextEncoding::UTF8).unwrap();
        let mut codec = BlobCodec::new(3);
        let blob = codec.compress(&raw).unwrap();
        local_files(&mut codec, blob.codec as i64, blob.dict_id, &blob.data)
    }

    proptest::proptest! {
        /// Any file list within metainfo's limits reads back exactly as
        /// it was written.
        #[test]
        fn a_file_list_within_its_limits_reads_back(
            entries in proptest::collection::vec(
                (
                    proptest::collection::vec(
                        proptest::collection::vec(proptest::prelude::any::<u8>(), 1..12),
                        1..8,
                    ),
                    proptest::prelude::any::<u64>(),
                ),
                1..48,
            )
        ) {
            let files: Vec<_> = entries.into_iter().map(|(p, n)| listed(p, n)).collect();
            let tree = read_back(&files).unwrap();
            proptest::prop_assert_eq!(tree.files, files);
        }
    }

    /// A file list past metainfo's limits (more files, or a deeper path,
    /// than it accepts) is refused for that row, as is a blob in a codec
    /// this build doesn't know or one that doesn't decompress.
    #[test]
    fn a_file_list_past_its_limits_is_refused() {
        let limits = lodestar_metainfo::Limits::DEFAULT;
        let name = |i: usize| i.to_string().into_bytes();
        let at_most: Vec<_> = (0..limits.max_files)
            .map(|i| listed(vec![name(i)], 1))
            .collect();
        assert_eq!(read_back(&at_most).unwrap().files.len(), limits.max_files);
        let mut over = at_most;
        over.push(listed(vec![b"one more".to_vec()], 1));
        assert!(matches!(read_back(&over), Err(Error::FileListRefused)));

        let deep = |depth: usize| vec![listed((0..depth).map(name).collect(), 1)];
        assert!(read_back(&deep(limits.max_path_depth)).is_ok());
        assert!(matches!(
            read_back(&deep(limits.max_path_depth + 1)),
            Err(Error::FileListRefused)
        ));

        // At metainfo's path totals, every file under directories of its
        // own: read back, and one component more is refused.
        let per_file = limits.max_total_path_segments / limits.max_files;
        let chains = |last_depth: usize| -> Vec<_> {
            (0..limits.max_files)
                .map(|i| {
                    let depth = if i + 1 == limits.max_files {
                        last_depth
                    } else {
                        per_file
                    };
                    let mut path = vec![name(i)];
                    path.resize(depth, b"d".to_vec());
                    listed(path, 1)
                })
                .collect()
        };
        assert!(read_back(&chains(per_file)).is_ok());
        assert!(matches!(
            read_back(&chains(per_file + 1)),
            Err(Error::FileListRefused)
        ));

        // A symlink target is held to a path's own depth and length.
        let link = |target: Vec<Vec<u8>>| {
            let mut file = listed(vec![b"link".to_vec()], 0);
            file.attrs = lodestar_metainfo::FileAttrs::SYMLINK;
            file.symlink_target = Some(target);
            vec![file]
        };
        let segments = |n: usize| (0..n).map(name).collect::<Vec<_>>();
        assert!(read_back(&link(segments(limits.max_path_depth))).is_ok());
        assert!(matches!(
            read_back(&link(segments(limits.max_path_depth + 1))),
            Err(Error::FileListRefused)
        ));
        let long = |n: usize| vec![vec![b'x'; n]];
        assert!(read_back(&link(long(limits.max_path_bytes))).is_ok());
        assert!(matches!(
            read_back(&link(long(limits.max_path_bytes + 1))),
            Err(Error::FileListRefused)
        ));

        let raw = filetree::encode(&deep(2), lodestar_metainfo::TextEncoding::UTF8).unwrap();
        let mut codec = BlobCodec::new(3);
        assert!(matches!(
            local_files(&mut codec, 9, None, &raw),
            Err(Error::FileListRefused)
        ));
        assert!(matches!(
            local_files(&mut codec, Codec::Zstd as i64, None, &raw),
            Err(Error::FileListRefused)
        ));
        assert!(local_files(&mut codec, Codec::Raw as i64, None, &raw).is_ok());
    }

    /// Writes the `remote_blob` fuzz seed for a huge directory claim (run by
    /// hand: `cargo test -p lodestar-store -- --ignored write_remote_blob_seed`).
    #[test]
    #[ignore]
    fn write_remote_blob_seed() {
        let mut blob = vec![filetree::FORMAT_VERSION, 0, 0];
        blob.extend([0x80, 0x9b, 0xee, 0x02]); // 6,000,000 directories
        blob.push(0); // no files
        blob.resize(blob.len() + 12_000_000, 0);
        let z = BlobCodec::new(19).compress(&blob).unwrap();
        // Odd: zstd; then a 16 MiB cap in KiB.
        let mut seed = vec![1u8, 0x40, 0x00];
        seed.extend(&z.data);
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fuzz/seeds/remote_blob");
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(format!("{dir}/huge_dir_count"), seed).unwrap();
    }
}
