//! The unverified tier, claims and plugin state (V14, architecture §18.5;
//! `docs/decisions/2026-11-02-SRC-1.md`).
//!
//! - **Unverified items** are keys a source found with claims but no
//!   metadata yet. They take ids from `id_seq` and keep them when they
//!   become torrents ([`Store::promote`]), so index documents, hot-column
//!   slots and saved-search hits stay valid.
//! - **Claims** are what one source asserted about a key
//!   ([`claims`](crate::claims)), on an unverified item or a stored torrent.
//! - **Plugin state** is each plugin's key-value store (cursors, ETags).
//!
//! **Usenet items** (UN-0, `docs/decisions/2026-11-12-UN-0.md`) live in the
//! same table under [`Network::Usenet`], keyed by [`UsenetKey`]. The store
//! enforces their rules whatever the caller passes: they're always
//! private-source (§18.7), never offered for verification or promoted
//! (`Error::NeverVerified`), never looked up as a swarm hash, capped at
//! [`USENET_CAP`] oldest first, and purged as a tier
//! ([`Store::purge_network`], §18.6).
//!
//! **BitTorrent items** are kept to [`BT_SOURCE_CAP`] per source and
//! [`BT_CAP`] in all, oldest first, and age out [`BT_MAX_AGE`] after a
//! source last reported them ([`Store::age_out_unverified`]). Neither is
//! journalled for the snapshot purge.
//!
//! **Content safety.** Nothing here writes under a hash in `tombstones`,
//! `quarantine` or `cs_hashes`, and the schema's triggers delete the item
//! or claims under a hash that enters one later (journalling the hash for
//! the snapshot purge). The filter engine still judges every claim before
//! it reaches these calls, and again when its rules change: the re-judge
//! pages ([`Store::unverified_after`], [`Store::claims_after`]) are
//! bounded in rows and decoded bytes, and each write is its own short
//! transaction, so a sweep can stop between any two.

use std::fmt;
use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use sha2::{Digest, Sha256};

use crate::claims::{self, Claims};
use crate::filter::Filtered;
use crate::insights::SearchableCodes;
use crate::sources::{SourceId, SourceState};
use crate::{Error, PreparedTorrent, Result, Store, begin_write, flags};

/// `unverified_items.flags`: found only through private sources (§18.7).
/// Never sent to public peer finding. A public sighting clears it.
pub(crate) const PRIVATE: i64 = 1;
/// `unverified_items.flags`, and `torrent_claims.flags` as 1: the claims
/// came through a private source (a private indexer's names, tracker URLs
/// with passkeys). Unlike [`PRIVATE`], a public sighting of the key
/// doesn't clear it: only public claims replacing them do. Private claims
/// never leave the instance (§18.7).
const CLAIMS_PRIVATE: i64 = 2;

/// Rows in one re-judge page at most.
pub const MAX_PAGE: usize = 1024;
/// Decoded claims in one re-judge page at most, by
/// [`Claims::decoded_size`]. A page always holds at least one row, so it
/// holds less than this plus one row's largest ([`MAX_ROW`]): under
/// 9.5 MiB of claims.
pub const PAGE_BYTES: usize = 8 << 20;
/// The largest [`Claims::decoded_size`] one row can have: all the text,
/// the external reference, and every entry at its count limit.
pub const MAX_ROW: usize = std::mem::size_of::<Claims>()
    + claims::MAX_TOTAL
    + claims::MAX_EXTERNAL_REF
    + claims::MAX_FILES * std::mem::size_of::<claims::ClaimedFile>()
    + claims::MAX_TRACKERS * std::mem::size_of::<String>()
    + claims::MAX_IDS * std::mem::size_of::<claims::ExternalId>();
/// Rows one purge step looks at, at most.
pub const MAX_PURGE_STEP: usize = 4096;
/// A step of a source's purge takes no more claims or torrents after this:
/// one with a long file list takes far longer than most. The commit comes
/// on top.
const PURGE_TIME: Duration = Duration::from_millis(125);
/// The claims a purge deletes between two looks at the time.
const PURGE_CLAIMS: usize = 8;

/// Bytes in a plugin state key (as `lodestar_sources::state`).
pub const STATE_MAX_KEY: usize = 128;
/// Bytes in a plugin state value.
pub const STATE_MAX_VALUE: usize = 64 * 1024;
/// Keys per plugin.
pub const STATE_MAX_KEYS: usize = 1024;

/// Usenet items kept at most (plan Q13, a §2.26 number the runner sets):
/// past it, the oldest (lowest id, first found) go first. Each write of
/// new usenet items evicts in the same transaction, at most
/// [`MAX_PURGE_STEP`] rows.
pub const USENET_CAP: u64 = 1_000_000;
/// Usenet items one [`Store::put_unverified`] call may hold: with the cap
/// at least this, one batch's eviction always brings the tier back under
/// [`USENET_CAP`], and never evicts the batch's own new items.
pub const MAX_USENET_BATCH: usize = MAX_PURGE_STEP;
const _: () = assert!(USENET_CAP >= MAX_USENET_BATCH as u64);
/// BitTorrent unverified items kept at most, across every source (a
/// §2.26 number the runner sets): past it, the oldest (lowest id, first
/// found) go first, in the transaction of the write that passed it.
pub const BT_CAP: u64 = 2_000_000;
/// BitTorrent unverified items kept at most per source, counted by
/// `source_id`: the source that first found the item or, once that
/// source's claims were purged, the source whose claims took over. Past
/// it, that source's oldest go first, in the transaction of the write that
/// passed it.
pub const BT_SOURCE_CAP: u64 = 500_000;
/// Seconds after a source last reported a BitTorrent unverified item
/// (`last_at`) that it's dropped: 30 days.
pub const BT_MAX_AGE: i64 = 30 * 86_400;
const _: () = assert!(BT_CAP >= BT_SOURCE_CAP);

/// Unverified items a write or a sweep dropped, by why.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Evicted {
    /// Past [`BT_SOURCE_CAP`].
    pub cap_source: u64,
    /// Past [`BT_CAP`].
    pub cap_total: u64,
    /// Past [`BT_MAX_AGE`].
    pub aged: u64,
}

/// The caps one write applies.
#[derive(Debug, Clone, Copy)]
struct Caps {
    usenet: u64,
    bt: u64,
    bt_source: u64,
}

/// Bytes in each part of a [`UsenetKey`] at most: an indexer id or a
/// Newznab GUID longer than this is refused, not hashed.
pub const USENET_MAX_PART: usize = 1024;
/// The domain tag that starts every [`UsenetKey`] preimage.
const USENET_KEY_TAG: &[u8] = b"lodestar.usenet.v1";

/// Which network a key belongs to (§18.6). Values are persisted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Network {
    /// Clearnet BitTorrent: the key is a 20-byte swarm hash (a v1 hash or
    /// a truncated v2 one).
    Bt = 0,
    /// Usenet (v0.7, UN-0): the key is a 32-byte [`UsenetKey`]. Items are
    /// always private-source and never verified; there's no info hash.
    Usenet = 4,
}

impl Network {
    fn from_sql(v: i64) -> Result<Network> {
        match v {
            0 => Ok(Network::Bt),
            4 => Ok(Network::Usenet),
            _ => Err(Error::Corrupt("unknown network")),
        }
    }

    /// The name search's `network:` field uses (§18.6).
    pub fn as_str(self) -> &'static str {
        match self {
            Network::Bt => "bt",
            Network::Usenet => "usenet",
        }
    }
}

/// A usenet item's key (UN-0): SHA-256 over the indexer's id and the
/// item's Newznab GUID, each length-prefixed, so no two pairs share a
/// preimage. The preimage is
///
/// ```text
/// "lodestar.usenet.v1" || u32be(len(indexer)) || indexer || u32be(len(guid)) || guid
/// ```
///
/// with both parts as the indexer sent them (no case folding or trimming).
/// The NZB link isn't part of it: it embeds the indexer's API key.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct UsenetKey([u8; 32]);

impl UsenetKey {
    /// `Error::Invalid` for an empty part or one over [`USENET_MAX_PART`].
    pub fn new(indexer: &str, guid: &str) -> Result<UsenetKey> {
        let (i, g) = (indexer.as_bytes(), guid.as_bytes());
        for part in [i, g] {
            if part.is_empty() || part.len() > USENET_MAX_PART {
                return Err(Error::Invalid("a usenet key part is 1 to 1024 bytes"));
            }
        }
        let mut h = Sha256::new();
        h.update(USENET_KEY_TAG);
        for part in [i, g] {
            // Fits: bounded by USENET_MAX_PART above.
            h.update((part.len() as u32).to_be_bytes());
            h.update(part);
        }
        Ok(UsenetKey(h.finalize().into()))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for UsenetKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("UsenetKey(")?;
        for b in &self.0[..4] {
            write!(f, "{b:02x}")?;
        }
        f.write_str("…)")
    }
}

/// A key a source found, for [`Store::put_unverified`].
#[derive(Debug, Clone, Copy)]
pub struct NewUnverified<'a> {
    pub network: Network,
    pub key: &'a [u8],
    pub source: SourceId,
    /// Found through a private source (§18.7). Ignored for
    /// [`Network::Usenet`]: a usenet item is always private-source.
    pub private_source: bool,
    /// Already judged by the filter engine. A new item needs them: bare
    /// keys wait in the verification queue, not here (§18.5).
    pub claims: Option<&'a Claims>,
    pub at: i64,
}

/// What [`Store::put_unverified`] did with one key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Put {
    /// A new unverified item, with this id.
    New(i64),
    /// An unverified item already held the key: it gained the source, and
    /// its claims when they're the source's own or it had none.
    Existing(i64),
    /// A stored torrent holds the key: it gained the source's bit, and
    /// the claims went to `torrent_claims`.
    Torrent(i64),
    /// The key is tombstoned, quarantined or on the CS-1 list: nothing
    /// was written.
    Held,
    /// A new key with no claims: nothing was written.
    Bare,
}

/// An unverified item, for the re-judge sweep and the verification queue.
/// Its `Debug` holds no claim text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnverifiedItem {
    pub id: i64,
    pub network: Network,
    pub key: Vec<u8>,
    /// The source whose claims these are, or one that found it.
    pub source: SourceId,
    /// Every source that found it, a bitset over [`SourceId`]s.
    pub sources: u64,
    pub private_source: bool,
    /// The claims came through a private source.
    pub claims_private: bool,
    /// `None` when the item has none (they were purged), or they don't
    /// decode (`unreadable`).
    pub claims: Option<Claims>,
    /// The stored claims don't decode: drop the item, it can't be judged.
    pub unreadable: bool,
    pub first_at: i64,
    pub last_at: i64,
}

/// An unverified item's key, for the verification cursor (SRC-2): no
/// claims are read or decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingKey {
    pub id: i64,
    pub network: Network,
    pub key: Vec<u8>,
    /// The source whose claims the item holds.
    pub source: SourceId,
    pub private_source: bool,
}

/// A torrent's claims from one source, for the re-judge sweep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredClaims {
    pub torrent_id: i64,
    pub source: SourceId,
    /// They came through a private source (§18.7): never exported or
    /// served beyond this instance.
    pub private_source: bool,
    /// `None` when they don't decode: drop them.
    pub claims: Option<Claims>,
}

/// What [`Store::refile_unverified`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnverifiedRefiled {
    /// Unverified items removed.
    pub ids: Vec<i64>,
    /// Torrents a held decision deleted: a crawled torrent under the same
    /// hash, not yet merged with the item. Logged for the search index.
    pub torrents_deleted: Vec<i64>,
    /// Items kept without their claims
    /// ([`refile_unverified_keeping`](Store::refile_unverified_keeping)).
    pub kept: Vec<i64>,
}

/// What [`Store::refile_claims`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaimsRefiled {
    /// Claim rows removed.
    pub claims: usize,
    /// Torrents a held decision deleted, logged for the search index as
    /// [`Store::delete_torrents`] does.
    pub torrents_deleted: Vec<i64>,
    /// A removed claim shaped its torrent's record, so the torrent is
    /// marked for the backfill and the generation moved, as a purge's
    /// [`PurgeStep::rederive`]: a running writer should start a pass.
    pub rederive: bool,
}

/// An unverified item the rules now hold back, or that can't be judged.
#[derive(Debug, Clone, Copy)]
pub struct RefiledUnverified<'a> {
    pub id: i64,
    /// The decision, written as ingest writes one (a filter hit, and a
    /// hold on the hashes when `held` is set). `None` only removes it.
    pub filtered: Option<Filtered<'a>>,
}

/// A torrent's claims the rules now hold back, or that can't be judged.
#[derive(Debug, Clone, Copy)]
pub struct RefiledClaims<'a> {
    pub torrent_id: i64,
    pub source: SourceId,
    pub filtered: Option<Filtered<'a>>,
}

/// What [`Store::promote`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Promoted {
    /// Stored as a torrent under the item's own id.
    Kept(i64),
    /// A torrent already held one of its hashes: it gained the item's
    /// sources and claims, and the item is gone. Its id isn't reused.
    Merged(i64),
    /// One of its hashes is held: nothing was stored, and the item is
    /// gone (its hash journalled for the snapshot purge).
    Held,
    /// No such unverified item.
    Gone,
}

/// Where a chunked [`Store::purge_source`] goes on from. Start with
/// [`PurgeCursor::START`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PurgeCursor {
    stage: Stage,
    after: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Unverified,
    Claims,
    Torrents,
    Imports,
    State,
}

impl PurgeCursor {
    pub const START: PurgeCursor = PurgeCursor {
        stage: Stage::Unverified,
        after: 0,
    };
}

/// One step of [`Store::purge_source`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PurgeStep {
    /// Where to go on from; `None` when the purge is done.
    pub next: Option<PurgeCursor>,
    /// Unverified items only this source found, deleted.
    pub unverified_deleted: usize,
    /// Unverified items others found too, kept without this source.
    pub unverified_kept: usize,
    /// Claims of stored torrents deleted.
    pub claims_deleted: usize,
    /// Waiting candidates of its import jobs deleted.
    pub candidates_deleted: usize,
    /// Its import jobs' private candidates kept by hash and privacy, their
    /// name and size cleared.
    pub candidates_stripped: usize,
    /// Its import jobs' memberships of stored torrents deleted.
    pub memberships_deleted: usize,
    /// Kept torrents no other job holds whose info was verified: their
    /// import marks cleared.
    pub imports_cleared: usize,
    /// Kept torrents no other job holds whose info its import alone
    /// vouched for: imports whose info is unknown, fetched again, with the
    /// import's text and what was derived from it gone.
    pub back_to_fetch: usize,
    /// Kept torrents' newly-stored counts moved to their new first source.
    pub stored_moved: usize,
    /// Newly-stored counts of torrents that lost the imported mark.
    pub stored_added: usize,
    /// Its rollup rows by source deleted (hourly and daily).
    pub rollups_deleted: usize,
    /// Torrents only this source found, deleted: the search index drops
    /// them through `reindex_log`, as [`Store::delete_torrents`] does.
    pub torrents_deleted: Vec<i64>,
    /// Torrents others found too, kept without this source's bit.
    pub torrents_kept: usize,
    /// Plugin state keys deleted.
    pub state_deleted: usize,
    /// Persisted fetch-queue keys of this source dropped.
    pub queue_deleted: usize,
    /// Kept torrents whose first source it was, given a remaining one.
    pub firsts_moved: usize,
    /// Its funnel rows (`cohort_hour`, `cohort_day`) deleted.
    pub cohorts_deleted: usize,
    /// Kept torrents were marked to be derived again: the backfill should
    /// start another pass.
    pub rederive: bool,
}

/// What [`Store::purge_source`] would remove for a source if it ran now,
/// counted with the same rules and changing nothing
/// ([`Store::purge_preview`]). Each count matches the sum of the
/// [`PurgeStep`] field of the same name over a whole purge run while
/// nothing else writes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PurgePreview {
    pub unverified_deleted: u64,
    pub unverified_kept: u64,
    pub claims_deleted: u64,
    pub candidates_deleted: u64,
    pub candidates_stripped: u64,
    pub memberships_deleted: u64,
    pub imports_cleared: u64,
    pub back_to_fetch: u64,
    pub stored_moved: u64,
    pub stored_added: u64,
    pub rollups_deleted: u64,
    pub torrents_deleted: u64,
    pub torrents_kept: u64,
    pub state_deleted: u64,
    pub queue_deleted: u64,
    pub firsts_moved: u64,
    pub cohorts_deleted: u64,
}

/// One step of [`Store::purge_network`]. Start with `after` 0, then pass
/// `next` back until it's `None`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NetworkPurgeStep {
    /// The id to go on after; `None` when the tier is empty past it.
    pub next: Option<i64>,
    /// Unverified items deleted in this step.
    pub deleted: usize,
}

/// What a purge of one source does to a row its bit may be set on. The
/// one rule [`Store::purge_source`] applies and [`Store::purge_preview`]
/// counts, so the two can't drift apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    /// Not this source's: left as it is.
    Untouched,
    /// Only this source found it: deleted.
    Delete,
    /// Others found it too: kept, without this source's bit.
    Keep,
}

/// `rollup_hour.metric` codes whose dim is a source, as the pipeline
/// persists them (`lodestar_pipeline::metric`, append only): keys
/// harvested, rediscovered and dropped, torrents newly stored (dim =
/// first source, at the hour of `metadata_at`), and late results, which the
/// funnel's identity takes off the source's losses.
const HARVESTED_METRIC: u32 = 1;
const REDISCOVERED_METRIC: u32 = 2;
const DROPPED_METRIC: u32 = 3;
const STORED_METRIC: u32 = 4;
const LATE_RESULTS_METRIC: u32 = 16;
pub(crate) const BY_SOURCE: [u32; 5] = [
    HARVESTED_METRIC,
    REDISCOVERED_METRIC,
    DROPPED_METRIC,
    STORED_METRIC,
    LATE_RESULTS_METRIC,
];
/// A source's rows of metric `?1`, by `?2` its id.
const ROLLUPS_OF: [&str; 2] = [
    "rollup_hour WHERE metric = ?1 AND dim = ?2",
    "rollup_day WHERE metric = ?1 AND dim = ?2",
];

/// Deletes a purged source's counts: its funnel, each (cohort, source) group
/// whole, so every other source's cohorts keep theirs, and its rollups.
/// Returns how many rows of each went.
pub(crate) fn drop_counts(tx: &Connection, source: SourceId) -> Result<(usize, usize)> {
    let (mut cohorts, mut rollups) = (0, 0);
    for table in COHORTS_OF {
        cohorts += tx
            .prepare_cached(&format!("DELETE FROM {table}"))?
            .execute([source.get()])?;
    }
    for table in ROLLUPS_OF {
        for metric in BY_SOURCE {
            rollups += tx
                .prepare_cached(&format!("DELETE FROM {table}"))?
                .execute(params![metric, source.get()])?;
        }
    }
    Ok((cohorts, rollups))
}

/// Moves one newly-stored count at `hour` from first source `from` to
/// `to`: in its hourly row, or its day's row once the hour is compacted.
/// Nothing when neither holds one (a torrent stored before Insights
/// counted). Returns how many it moved.
fn move_stored(tx: &Transaction<'_>, hour: i64, from: u8, to: u32) -> Result<usize> {
    for (table, col, at) in [
        ("rollup_hour", "hour", hour),
        ("rollup_day", "day", hour.div_euclid(24)),
    ] {
        let taken = tx
            .prepare_cached(&format!(
                "UPDATE {table} SET value = value - 1
                 WHERE {col} = ?1 AND metric = ?2 AND dim = ?3 AND key = 0 AND value > 0"
            ))?
            .execute(params![at, STORED_METRIC, from])?;
        if taken == 0 {
            continue;
        }
        tx.prepare_cached(&format!(
            "DELETE FROM {table} WHERE {col} = ?1 AND metric = ?2 AND dim = ?3 AND key = 0
             AND value = 0"
        ))?
        .execute(params![at, STORED_METRIC, from])?;
        tx.prepare_cached(&format!(
            "INSERT INTO {table} ({col}, metric, dim, key, value) VALUES (?1, ?2, ?3, 0, 1)
             ON CONFLICT DO UPDATE SET value = value + 1"
        ))?
        .execute(params![at, STORED_METRIC, to])?;
        return Ok(1);
    }
    Ok(0)
}

/// Counts one torrent newly stored at `hour` under first source `first`:
/// in the hour's row, or its day's once the hour is compacted.
pub(crate) fn count_stored(
    tx: &Connection,
    hour: i64,
    compacted_before_day: i64,
    first: u8,
) -> Result<()> {
    let (table, col, at) = if hour.div_euclid(24) < compacted_before_day {
        ("rollup_day", "day", hour.div_euclid(24))
    } else {
        ("rollup_hour", "hour", hour)
    };
    tx.prepare_cached(&format!(
        "INSERT INTO {table} ({col}, metric, dim, key, value) VALUES (?1, ?2, ?3, 0, 1)
         ON CONFLICT DO UPDATE SET value = value + 1"
    ))?
    .execute(params![at, STORED_METRIC, first])?;
    Ok(())
}

/// What the purge's [`move_stored`] calls and its State stage do to the
/// rollups by source: (newly-stored counts moved, rows deleted), played
/// out hour by hour over `by_hour`, the kept non-imports it was first to
/// find.
fn previewed_stored(
    conn: &Connection,
    source: SourceId,
    by_hour: std::collections::HashMap<i64, i64>,
) -> Result<(u64, u64)> {
    use std::collections::HashMap;
    let rows = |table: &str, col: &str| -> Result<HashMap<i64, i64>> {
        Ok(conn
            .prepare(&format!(
                "SELECT {col}, value FROM {table} WHERE metric = ?1 AND dim = ?2 AND key = 0"
            ))?
            .query_map(params![STORED_METRIC, source.get()], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()?)
    };
    let (mut hourly, mut daily) = (rows("rollup_hour", "hour")?, rows("rollup_day", "day")?);
    let (mut moved, mut emptied) = (0, 0);
    for (hour, n) in by_hour {
        let mut take = |values: &mut HashMap<i64, i64>, at: i64, want: i64| -> i64 {
            let Some(v) = values.get_mut(&at).filter(|v| **v > 0) else {
                return 0;
            };
            let got = want.min(*v);
            *v -= got;
            if *v == 0 {
                emptied += 1;
            }
            got
        };
        let from_hour = take(&mut hourly, hour, n);
        let from_day = take(&mut daily, hour.div_euclid(24), n - from_hour);
        moved += from_hour + from_day;
    }
    let mut total = 0;
    for table in ROLLUPS_OF {
        for metric in BY_SOURCE {
            total += conn.query_row(
                &format!("SELECT count(*) FROM {table}"),
                params![metric, source.get()],
                |r| r.get::<_, i64>(0),
            )?;
        }
    }
    Ok((moved as u64, (total - emptied) as u64))
}

/// The lowest source in `sources`, if any.
fn remaining(sources: i64) -> Option<u32> {
    (sources != 0).then(|| sources.trailing_zeros())
}

/// A row's name while its info is unknown: its hash in lowercase hex.
fn hex_name(hash: &[u8]) -> String {
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

/// The funnel tables a source's rows are deleted from, by `?1` its id.
const COHORTS_OF: [&str; 2] = [
    "cohort_hour WHERE source = ?1",
    "cohort_day WHERE source = ?1",
];

fn fate(sources: i64, bit: i64) -> Fate {
    if sources & bit == 0 {
        Fate::Untouched
    } else if sources & !bit == 0 {
        Fate::Delete
    } else {
        Fate::Keep
    }
}

/// The rows a purge reads, in pages, and the tables it clears by source:
/// the same text in the purge and the preview.
macro_rules! unverified_page {
    () => {
        "SELECT id, sources, source_id FROM unverified_items WHERE id > ?1 ORDER BY id LIMIT ?2"
    };
}
macro_rules! torrents_page {
    () => {
        "SELECT id, sources, first_source FROM torrents WHERE id > ?1 ORDER BY id LIMIT ?2"
    };
}
/// Source `?1`'s import jobs: those of an import source with its plugin as
/// the adapter.
macro_rules! jobs_of {
    () => {
        "(SELECT j.id FROM import_jobs j JOIN import_sources s ON s.id = j.source
          WHERE s.adapter = (SELECT plugin FROM sources WHERE id = ?1))"
    };
}
/// Source `?1`'s import jobs' waiting candidates, as `c`.
macro_rules! candidates_of {
    () => {
        concat!("import_candidates c WHERE c.job IN ", jobs_of!())
    };
}
/// Source `?1`'s import jobs' memberships, as `m`.
macro_rules! memberships_of {
    () => {
        concat!("import_membership m WHERE m.job IN ", jobs_of!())
    };
}
macro_rules! claims_of {
    () => {
        "torrent_claims WHERE source_id = ?1"
    };
}
macro_rules! state_of {
    () => {
        "source_state WHERE source_id = ?1"
    };
}
macro_rules! queue_of {
    () => {
        "fetch_queue WHERE source = ?1"
    };
}

/// Judges a write's consent on its own transaction ([`Store::put_claims_at_consented`]).
type ConsentCheck<'a> = dyn FnMut(&Connection) -> Result<bool> + 'a;

impl Store {
    /// Records keys sources found, in one transaction (see [`Put`]).
    /// Claims must be within the [`claims`] limits (`Error::Invalid`
    /// otherwise, and nothing is written).
    ///
    /// A [`Network::Usenet`] item is stored private-source whatever
    /// `private_source` says, and never matched against torrents or holds
    /// by hash (it has none). More than [`MAX_USENET_BATCH`] usenet items
    /// in one call is `Error::Invalid`. A call that adds usenet items drops
    /// the oldest past [`USENET_CAP`] in its transaction.
    ///
    /// A call brings each source that put BitTorrent items (new or seen
    /// again) back to [`BT_SOURCE_CAP`], and, when it added any, the network
    /// back to [`BT_CAP`], in its transaction, oldest first.
    /// Each eviction removes up to [`MAX_PURGE_STEP`] more than the call
    /// put, so a store over a cap comes back under it however fast a
    /// source writes, and a source handed items by a purge is trimmed by
    /// its next write.
    pub fn put_unverified(&mut self, items: &[NewUnverified<'_>]) -> Result<Vec<Put>> {
        Ok(self.put_unverified_counted(items)?.0)
    }

    /// [`Store::put_unverified`], with what its caps evicted.
    pub fn put_unverified_counted(
        &mut self,
        items: &[NewUnverified<'_>],
    ) -> Result<(Vec<Put>, Evicted)> {
        self.put_unverified_with(
            items,
            Caps {
                usenet: USENET_CAP,
                bt: BT_CAP,
                bt_source: BT_SOURCE_CAP,
            },
        )
    }

    #[cfg(test)]
    fn put_unverified_capped(
        &mut self,
        items: &[NewUnverified<'_>],
        usenet_cap: u64,
    ) -> Result<Vec<Put>> {
        Ok(self
            .put_unverified_with(
                items,
                Caps {
                    usenet: usenet_cap,
                    bt: BT_CAP,
                    bt_source: BT_SOURCE_CAP,
                },
            )?
            .0)
    }

    fn put_unverified_with(
        &mut self,
        items: &[NewUnverified<'_>],
        caps: Caps,
    ) -> Result<(Vec<Put>, Evicted)> {
        let usenet = items
            .iter()
            .filter(|i| i.network == Network::Usenet)
            .count();
        if usenet > MAX_USENET_BATCH {
            return Err(Error::Invalid("too many usenet items in one batch"));
        }
        let level = self.config.compression_level;
        let blobs = items
            .iter()
            .map(|i| i.claims.map(|c| encode(c, level)).transpose())
            .collect::<Result<Vec<_>>>()?;
        for i in items {
            check_key(i.network, i.key)?;
        }
        let tx = begin_write(&mut self.conn)?;
        let mut sources: Vec<SourceId> = items.iter().map(|i| i.source).collect();
        sources.sort_unstable();
        sources.dedup();
        for s in sources {
            check_running(&tx, s)?;
        }
        let mut out = Vec::with_capacity(items.len());
        // The usenet items this write added: how many, and their lowest
        // and highest ids (for the cap's recount, [`cap_network`]).
        let mut added = Added::default();
        // BitTorrent items each source put on the tier (new or seen
        // again), by source id, with the new ones among them; and the
        // network's new ones (for the caps' recount, [`cap_bt_tier`]).
        let mut bt_put = [(0u64, Added::default()); 64];
        let mut bt_added = Added::default();
        for (item, blob) in items.iter().zip(&blobs) {
            let put = put_one(&tx, item, blob.as_deref(), self.adult_mark, false)?;
            match (item.network, put) {
                (Network::Usenet, Put::New(id)) => added.push(id),
                (Network::Bt, Put::New(id)) => {
                    let (n, new) = &mut bt_put[usize::from(item.source.get())];
                    *n += 1;
                    new.push(id);
                    bt_added.push(id);
                }
                (Network::Bt, Put::Existing(_)) => bt_put[usize::from(item.source.get())].0 += 1,
                _ => {}
            }
            out.push(put);
        }
        if added.n > 0 {
            cap_network(&tx, Network::Usenet, caps.usenet, added)?;
        }
        let mut evicted = Evicted::default();
        for (source, &(n, new)) in bt_put.iter().enumerate() {
            if n > 0 {
                evicted.cap_source += cap_bt_source(&tx, source as i64, caps.bt_source, n, new)?;
            }
        }
        if bt_added.n > 0 {
            evicted.cap_total = cap_bt(&tx, caps.bt, bt_added)?;
        }
        tx.commit()?;
        Ok((out, evicted))
    }

    /// Records that `source` found the swarm hash `key`, without claims:
    /// as [`put_unverified`](Store::put_unverified) records a key with
    /// claims, except that a new key is stored with none rather than
    /// refused. Only a source the store's source mark names is recorded;
    /// for any other, nothing is written (`Put::Bare`). Its source's cap
    /// ([`BT_SOURCE_CAP`]) applies as to any write. At the network's cap
    /// ([`BT_CAP`]), a new key takes the place of its source's oldest item,
    /// or isn't recorded when the source has none: it never evicts another
    /// source's items.
    pub fn keep_sighting(
        &mut self,
        key: &[u8; 20],
        source: SourceId,
        private_source: bool,
        at: i64,
    ) -> Result<Put> {
        self.keep_sighting_with(
            key,
            source,
            private_source,
            at,
            Caps {
                usenet: USENET_CAP,
                bt: BT_CAP,
                bt_source: BT_SOURCE_CAP,
            },
        )
    }

    fn keep_sighting_with(
        &mut self,
        key: &[u8; 20],
        source: SourceId,
        private_source: bool,
        at: i64,
        caps: Caps,
    ) -> Result<Put> {
        let tx = begin_write(&mut self.conn)?;
        check_running(&tx, source)?;
        let marked = (self.adult_mark.sources as i64) & source.bit() != 0;
        if !marked {
            return Ok(Put::Bare);
        }
        let at_cap = stored_count(&tx, Network::Bt)? >= caps.bt;
        let item = NewUnverified {
            network: Network::Bt,
            key,
            source,
            private_source,
            claims: None,
            at,
        };
        let put = put_one(&tx, &item, None, self.adult_mark, true)?;
        let mut new = Added::default();
        match put {
            Put::New(id) if at_cap => {
                let oldest: Option<i64> = tx
                    .prepare_cached(
                        "SELECT id FROM unverified_items
                         WHERE network = 0 AND source_id = ?1 AND id != ?2
                         ORDER BY id LIMIT 1",
                    )?
                    .query_row(params![source.get(), id], |r| r.get(0))
                    .optional()?;
                // None of its own to give up: the write is rolled back.
                let Some(oldest) = oldest else {
                    return Ok(Put::Bare);
                };
                let gone = delete_item(&tx, oldest, false)?;
                crate::pair_use::forget(&tx, gone.as_slice())?;
                new.push(id);
            }
            Put::New(id) => new.push(id),
            Put::Existing(_) => {}
            _ => {
                tx.commit()?;
                return Ok(put);
            }
        }
        cap_bt_source(&tx, i64::from(source.get()), caps.bt_source, 1, new)?;
        tx.commit()?;
        Ok(put)
    }

    /// Drops BitTorrent unverified items a source last reported more than
    /// [`BT_MAX_AGE`] before `now`, least recently reported first, at most
    /// `limit` (and [`MAX_PURGE_STEP`]) in one transaction. Returns how
    /// many it dropped: fewer than `limit` once none is left past the age.
    pub fn age_out_unverified(&mut self, now: i64, limit: usize) -> Result<usize> {
        let limit = limit.clamp(1, MAX_PURGE_STEP);
        let before = now.saturating_sub(BT_MAX_AGE);
        let due: bool = self
            .conn
            .prepare_cached(AGED_DUE)?
            .query_row([before], |r| r.get(0))?;
        if !due {
            return Ok(0);
        }
        let tx = begin_write(&mut self.conn)?;
        let ids: Vec<i64> = tx
            .prepare_cached(AGED_PAGE)?
            .query_map(params![before, limit as i64], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut gone = Vec::new();
        for &id in &ids {
            gone.extend(delete_item(&tx, id, false)?);
        }
        crate::pair_use::forget(&tx, &gone)?;
        tx.commit()?;
        Ok(ids.len())
    }

    /// Each source's unverified items under `network`, from V21's kept
    /// counts, by `source_id` (see [`BT_SOURCE_CAP`]). Sources with none
    /// are left out.
    pub fn unverified_source_counts(&self, network: Network) -> Result<Vec<(SourceId, u64)>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT source_id, n FROM unverified_source_counts
             WHERE network = ?1 AND n > 0 ORDER BY source_id",
        )?;
        let rows = stmt.query_map([network as i64], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (source, n) = row?;
            let source = u8::try_from(source)
                .ok()
                .and_then(SourceId::new)
                .ok_or(Error::Corrupt("source id"))?;
            out.push((source, u64::try_from(n).unwrap_or(0)));
        }
        Ok(out)
    }

    /// Stores `source`'s claims on a torrent, replacing its earlier ones;
    /// `private_source` when they came through a private source (§18.7).
    /// False when the torrent isn't stored or one of its hashes is held.
    /// They're stamped with the store's clock;
    /// [`put_claims_at`](Store::put_claims_at) takes the caller's.
    pub fn put_claims(
        &mut self,
        torrent_id: i64,
        source: SourceId,
        claims: &Claims,
        private_source: bool,
    ) -> Result<bool> {
        self.put_one_claims(torrent_id, source, claims, private_source, None, None)
    }

    /// [`put_claims`](Store::put_claims), stamped as written at `at` (Unix
    /// seconds): the identify runtime's retention reads it (ENR-terms).
    pub fn put_claims_at(
        &mut self,
        torrent_id: i64,
        source: SourceId,
        claims: &Claims,
        private_source: bool,
        at: i64,
    ) -> Result<bool> {
        self.put_one_claims(torrent_id, source, claims, private_source, Some(at), None)
    }

    /// [`put_claims_at`](Store::put_claims_at) for an answer that needs
    /// `plugin`'s consent (ENR-G): `consent` is given its consent record
    /// and stored credential names, read inside the write's transaction,
    /// and nothing is written unless it says the condition holds. A
    /// withdrawal is a write too, so it can't land between the check and
    /// the write. `None` when consent refused it.
    #[allow(clippy::too_many_arguments)]
    pub fn put_claims_at_consented(
        &mut self,
        torrent_id: i64,
        source: SourceId,
        claims: &Claims,
        private_source: bool,
        at: i64,
        plugin: &str,
        consent: &dyn Fn(Option<&str>, &[String]) -> bool,
    ) -> Result<Option<bool>> {
        let mut refused = false;
        let mut check = |conn: &Connection| -> Result<bool> {
            let ok = consent(
                crate::sources::consent_of(conn, plugin)?.as_deref(),
                &crate::sources::secret_names_of(conn, plugin)?,
            );
            refused = !ok;
            Ok(ok)
        };
        let put = self.put_one_claims(
            torrent_id,
            source,
            claims,
            private_source,
            Some(at),
            Some(&mut check),
        )?;
        Ok((!refused).then_some(put))
    }

    fn put_one_claims(
        &mut self,
        torrent_id: i64,
        source: SourceId,
        claims: &Claims,
        private_source: bool,
        at: Option<i64>,
        consent: Option<&mut ConsentCheck<'_>>,
    ) -> Result<bool> {
        let blob = encode(claims, self.config.compression_level)?;
        let tx = begin_write(&mut self.conn)?;
        check_running(&tx, source)?;
        if let Some(consent) = consent
            && !consent(&tx)?
        {
            return Ok(false);
        }
        let Some(hashes) = torrent_hashes(&tx, torrent_id)? else {
            return Ok(false);
        };
        if held(&tx, &hashes)? {
            return Ok(false);
        }
        write_claims(&tx, torrent_id, source, &blob, private_source, at)?;
        tx.commit()?;
        Ok(true)
    }

    /// When `source`'s claims on torrent `torrent_id` were last written
    /// (Unix seconds; 0 for a row older than the column), or `None` when it
    /// has none.
    pub fn claims_stored_at(&self, torrent_id: i64, source: SourceId) -> Result<Option<i64>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT stored_at FROM torrent_claims WHERE torrent_id = ?1 AND source_id = ?2",
            )?
            .query_row(params![torrent_id, source.get()], |r| r.get(0))
            .optional()?)
    }

    /// Deletes `source`'s claims written before `before` or after `after`
    /// (Unix seconds), at most `limit` rows (capped at [`MAX_PAGE`]), and
    /// only that source's: the identify runtime's retention sweep
    /// (ENR-terms). Each torrent that lost a row is marked for the
    /// backfill, so a title it resolved goes too, and logged for the index
    /// when the row could have supplied a served answer, in the same
    /// transaction.
    /// Returns those torrents; fewer than `limit` means none is left. A
    /// deleted row no longer matches, so repeated calls go on where the
    /// last stopped, with no cursor. It doesn't check the source's state: a
    /// disabled source's claims expire too.
    pub fn drop_claims_outside(
        &mut self,
        source: SourceId,
        before: i64,
        after: i64,
        limit: usize,
    ) -> Result<Vec<i64>> {
        let tx = begin_write(&mut self.conn)?;
        let ids = {
            // The bundled SQLite has no `DELETE … LIMIT`: the rows are
            // chosen first, through the `(source_id, stored_at)` index.
            let mut stmt = tx.prepare_cached(
                "SELECT torrent_id FROM torrent_claims WHERE source_id = ?1 AND stored_at < ?2
                 UNION ALL
                 SELECT torrent_id FROM torrent_claims WHERE source_id = ?1 AND stored_at > ?3
                 LIMIT ?4",
            )?;
            let rows = stmt.query_map(
                params![source.get(), before, after, limit.clamp(1, MAX_PAGE) as i64],
                |r| r.get::<_, i64>(0),
            )?;
            rows.collect::<rusqlite::Result<Vec<i64>>>()?
        };
        let mut shaped = false;
        for id in &ids {
            shaped |= drop_one(&tx, *id, source)? == Some(true);
        }
        // A backfill batch that read an expired answer would write its
        // title back over the mark (§20.9): it's refused instead.
        if shaped {
            crate::rules::bump_class_gen(&tx)?;
        }
        tx.commit()?;
        Ok(ids)
    }

    /// Records `source`'s new terms (`record`, under
    /// [`TERMS_KEY`](crate::identify_sweep::TERMS_KEY)) and marks every
    /// torrent holding its claims for the backfill: the plugin's terms
    /// stopped allowing its answers to rename the record (ENR-terms). In
    /// the same transaction, a torrent whose claims could have supplied a
    /// served answer ([`shaped_or_unreadable`]) is logged for the index,
    /// which drops the answer at its next pass, and the classification
    /// generation moves when there was one, as a purge does. A backfill
    /// batch then either read the old terms under the old generation, and
    /// is refused (§20.9), or reads the new terms: none can write the
    /// title back. Returns how many were marked: the caller
    /// (`lodestar_pipeline::identify::record_terms`) re-arms the running
    /// writer's backfill when it's more than none.
    pub fn mark_claims_unenriched(&mut self, source: SourceId, record: &[u8]) -> Result<usize> {
        let key = crate::identify_sweep::TERMS_KEY;
        check_state(key, Some(record))?;
        let tx = begin_write(&mut self.conn)?;
        put_state(&tx, source, key, None, Some(record), false)?;
        let marked = tx.execute(
            "UPDATE torrent_parsed SET parser_ver = 0 WHERE torrent_id IN
                 (SELECT torrent_id FROM torrent_claims WHERE source_id = ?1)",
            [source.get()],
        )?;
        let mut shaped = false;
        {
            // Through the `(source_id, …)` index, one row at a time:
            // nothing is collected, each logged row is inserted as it's
            // read.
            let mut stmt = tx.prepare_cached(
                "SELECT torrent_id, data FROM torrent_claims WHERE source_id = ?1",
            )?;
            let mut log = tx.prepare_cached("INSERT INTO reindex_log (torrent_id) VALUES (?1)")?;
            let mut rows = stmt.query([source.get()])?;
            while let Some(r) = rows.next()? {
                let data: &[u8] = r.get_ref(1)?.as_blob().map_err(rusqlite::Error::from)?;
                if shaped_or_unreadable(data) {
                    log.execute([r.get::<_, i64>(0)?])?;
                    shaped = true;
                }
            }
        }
        if shaped {
            crate::rules::bump_class_gen(&tx)?;
        }
        tx.commit()?;
        Ok(marked)
    }

    /// Deletes `source`'s claims on torrent `torrent_id`, marking it for
    /// the backfill (and logging it for the index when the claims could
    /// have supplied a served answer): a refresh that no longer matches
    /// (ENR-terms). False when it had none.
    pub fn drop_claims(&mut self, torrent_id: i64, source: SourceId) -> Result<bool> {
        let tx = begin_write(&mut self.conn)?;
        let dropped = drop_one(&tx, torrent_id, source)?;
        // As [`Store::drop_claims_outside`]: a batch that read the answer
        // is refused.
        if dropped == Some(true) {
            crate::rules::bump_class_gen(&tx)?;
        }
        tx.commit()?;
        Ok(dropped.is_some())
    }

    /// The first claim after `after`, as [`claims_after`](Store::claims_after)
    /// goes: its torrent, its source as stored, and whether it reads.
    pub fn next_claim(&self, after: (i64, SourceId)) -> Result<Option<(i64, i64, bool)>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT torrent_id, source_id, flags, data FROM torrent_claims
                 WHERE (torrent_id, source_id) > (?1, ?2)
                 ORDER BY torrent_id, source_id LIMIT 1",
            )?
            .query_row(params![after.0, after.1.get()], |r| {
                let reads = matches!(read_claims(r), Ok(Ok(_)));
                Ok((r.get(0)?, r.get(1)?, reads))
            })
            .optional()?)
    }

    /// The next claims after `after`, as [`claims_after`](Store::claims_after)
    /// goes, as stored: at most `limit` (capped at [`MAX_PAGE`]) rows, and
    /// no more than unpack to [`PAGE_BYTES`] plus one row.
    pub fn claim_blobs_after(
        &self,
        after: (i64, SourceId),
        limit: usize,
    ) -> Result<Vec<ClaimsBlob>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT torrent_id, source_id, data FROM torrent_claims
             WHERE (torrent_id, source_id) > (?1, ?2)
             ORDER BY torrent_id, source_id LIMIT ?3",
        )?;
        let limit = limit.clamp(1, MAX_PAGE) as i64;
        let mut rows = stmt.query(params![after.0, after.1.get(), limit])?;
        let (mut out, mut bytes) = (Vec::new(), 0);
        while let Some(r) = rows.next()? {
            let data: Vec<u8> = r.get(2)?;
            bytes += claims::unpacked_len(&data);
            out.push(ClaimsBlob {
                torrent_id: r.get(0)?,
                source: SourceId::from_sql(r.get(1)?)?,
                data,
            });
            if bytes >= PAGE_BYTES {
                break;
            }
        }
        Ok(out)
    }

    /// The sources with a claim on stored torrent `torrent_id`, as stored.
    pub fn claim_sources(&self, torrent_id: i64) -> Result<Vec<i64>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT source_id FROM torrent_claims WHERE torrent_id = ?1 ORDER BY source_id",
            )?
            .query_map([torrent_id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Takes claims that can't be judged off a stored torrent, in one
    /// transaction: the one stored under `source`, which won't read, or
    /// with `None` every one, because the torrent's own row won't. That
    /// torrent is put aside, to be judged by its own details or not served.
    pub fn drop_unreadable_claims(&mut self, torrent_id: i64, source: Option<i64>) -> Result<()> {
        let tx = begin_write(&mut self.conn)?;
        let n = tx
            .prepare_cached(
                "DELETE FROM torrent_claims
                 WHERE torrent_id = ?1 AND (?2 IS NULL OR source_id = ?2)",
            )?
            .execute(params![torrent_id, source])?;
        if n > 0 {
            // As claims that don't decode: its record and index entry may
            // have come from them.
            tx.prepare_cached("UPDATE torrent_parsed SET parser_ver = 0 WHERE torrent_id = ?1")?
                .execute([torrent_id])?;
            tx.prepare_cached("INSERT INTO reindex_log (torrent_id) VALUES (?1)")?
                .execute([torrent_id])?;
            crate::rules::bump_class_gen(&tx)?;
        }
        if source.is_none() {
            crate::list_pending::hide_ids(&tx, &[torrent_id])?;
        }
        tx.commit()?;
        if n > 0 {
            self.scrub_wal();
        }
        Ok(())
    }

    /// A torrent's claims, by source. Claims that don't decode are left
    /// out.
    pub fn torrent_claims(&self, torrent_id: i64) -> Result<Vec<StoredClaims>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT torrent_id, source_id, flags, data FROM torrent_claims
             WHERE torrent_id = ?1 ORDER BY source_id",
        )?;
        let rows = stmt.query_map([torrent_id], read_claims)?;
        let mut out = Vec::new();
        for row in rows {
            let c = row??;
            if c.claims.is_some() {
                out.push(c);
            }
        }
        Ok(out)
    }

    /// Writes the holds a source's claims earned (SRC-2: a filter hit and
    /// a tombstone or quarantine each) and deletes any torrent stored under
    /// their hashes, in one transaction, so nothing is ever left stored
    /// under a held hash. Returns the torrents deleted, logged for the
    /// search index as [`Store::delete_torrents`] does.
    pub fn hold_claims(&mut self, holds: &[Filtered<'_>]) -> Result<Vec<i64>> {
        let tx = begin_write(&mut self.conn)?;
        let ids = crate::write_holds(&tx, holds, &[])?;
        tx.commit()?;
        if !ids.is_empty() {
            self.scrub_wal();
        }
        Ok(ids)
    }

    /// Whether any clearnet BitTorrent unverified item is stored: the
    /// writer's duplicate check is skipped for a batch when none is
    /// (SRC-2), so a store with no sources pays one cheap read per batch,
    /// not a probe per insert. Usenet items don't count: the writer looks
    /// up swarm hashes, and a usenet key is never one (UN-0).
    pub fn has_unverified(&self) -> Result<bool> {
        Ok(self
            .conn
            .prepare_cached("SELECT EXISTS (SELECT 1 FROM unverified_items WHERE network = ?1)")?
            .query_row([Network::Bt as i64], |r| r.get(0))?)
    }

    /// A stored torrent's swarm hashes (its v1 hash, and a hybrid's
    /// truncated v2 one), for judging its claims again (SRC-2).
    pub fn torrent_swarm_hashes(&self, torrent_id: i64) -> Result<Option<Vec<[u8; 20]>>> {
        torrent_hashes(&self.conn, torrent_id)
    }

    /// The unverified item under a key.
    pub fn unverified(&self, network: Network, key: &[u8]) -> Result<Option<UnverifiedItem>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {ITEM_COLUMNS} FROM unverified_items WHERE network = ?1 AND key = ?2"
        ))?;
        let row = stmt
            .query_row(params![network as i64, key], read_item)
            .optional()?;
        row.map(|r| r.into_item()).transpose()
    }

    /// Unverified items after `after` (by id): one keyset page of the
    /// re-judge sweep or the verification queue. At most `limit` (capped
    /// at [`MAX_PAGE`]) rows, and no more decoded claims than [`PAGE_BYTES`]
    /// past the first row.
    pub fn unverified_after(&self, after: i64, limit: usize) -> Result<Vec<UnverifiedItem>> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {ITEM_COLUMNS} FROM unverified_items WHERE id > ?1 ORDER BY id LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![after, limit.clamp(1, MAX_PAGE) as i64], read_item)?;
        let mut out = Vec::new();
        let mut bytes = 0;
        for row in rows {
            let item = row?.into_item()?;
            bytes += item.claims.as_ref().map_or(0, Claims::decoded_size);
            out.push(item);
            if bytes >= PAGE_BYTES {
                break;
            }
        }
        Ok(out)
    }

    /// Keys of unverified items after `after` (by id), at most `limit`
    /// (capped at [`MAX_PAGE`]), whose claims' source is enabled or paused:
    /// a disabled or purged source's items aren't verified. Their claims
    /// aren't read (SRC-2's verification cursor). Only clearnet
    /// BitTorrent keys: a usenet item is never verified, so its key never
    /// reaches peer finding (UN-0).
    pub fn pending_keys_after(&self, after: i64, limit: usize) -> Result<Vec<PendingKey>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT u.id, u.network, u.key, u.source_id, u.flags
             FROM unverified_items u JOIN sources s ON s.id = u.source_id
             WHERE u.id > ?1 AND s.state IN (?2, ?3) AND u.network = ?5
             ORDER BY u.id LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![
                after,
                SourceState::Enabled as i64,
                SourceState::Paused as i64,
                limit.clamp(1, MAX_PAGE) as i64,
                Network::Bt as i64
            ],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Vec<u8>>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            },
        )?;
        let mut out = Vec::new();
        for row in rows {
            let (id, network, key, source, flags) = row?;
            let network = Network::from_sql(network)?;
            out.push(PendingKey {
                id,
                network,
                key,
                source: SourceId::from_sql(source)?,
                private_source: forced_private(network, flags),
            });
        }
        Ok(out)
    }

    /// Torrent claims after `after` (`(torrent_id, source)`, exclusive):
    /// one keyset page of the re-judge sweep, bounded as
    /// [`unverified_after`](Store::unverified_after).
    pub fn claims_after(&self, after: (i64, SourceId), limit: usize) -> Result<Vec<StoredClaims>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT torrent_id, source_id, flags, data FROM torrent_claims
             WHERE (torrent_id, source_id) > (?1, ?2)
             ORDER BY torrent_id, source_id LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![after.0, after.1.get(), limit.clamp(1, MAX_PAGE) as i64],
            read_claims,
        )?;
        let mut out = Vec::new();
        let mut bytes = 0;
        for row in rows {
            let c = row??;
            bytes += c.claims.as_ref().map_or(0, Claims::decoded_size);
            out.push(c);
            if bytes >= PAGE_BYTES {
                break;
            }
        }
        Ok(out)
    }

    /// Removes unverified items the rules now hold back (or that can't be
    /// judged), in one transaction, writing each decision as ingest would.
    /// Every removed key is journalled for the snapshot purge.
    ///
    /// `current` is asked inside the transaction whether the rules the
    /// items were judged under are still the engine's; when they aren't,
    /// nothing is written and this returns `None`. Items already gone are
    /// skipped.
    ///
    /// A decision that holds also deletes a torrent stored under the item's
    /// key or the decision's hashes (crawled before SRC-2's writer merged
    /// the two), as [`refile_claims`](Store::refile_claims) does: nothing
    /// stays stored under a held hash.
    pub fn refile_unverified(
        &mut self,
        refiled: &[RefiledUnverified<'_>],
        current: impl FnOnce() -> bool,
    ) -> Result<Option<UnverifiedRefiled>> {
        self.refile_unverified_keeping(refiled, &[], current)
    }

    /// [`refile_unverified`](Store::refile_unverified), except that an
    /// item in `keep` whose decision holds nothing keeps its row and its
    /// sources, and loses only its claims. A
    /// decision that holds removes it as usual.
    pub fn refile_unverified_keeping(
        &mut self,
        refiled: &[RefiledUnverified<'_>],
        keep: &[i64],
        current: impl FnOnce() -> bool,
    ) -> Result<Option<UnverifiedRefiled>> {
        let tx = begin_write(&mut self.conn)?;
        if !current() {
            return Ok(None);
        }
        let mut done = UnverifiedRefiled::default();
        let mut gone = Vec::new();
        for r in refiled {
            let key: Option<(i64, Vec<u8>)> = tx
                .prepare_cached("SELECT network, key FROM unverified_items WHERE id = ?1")?
                .query_row([r.id], |row| Ok((row.get(0)?, row.get(1)?)))
                .optional()?;
            let Some((network, key)) = key else {
                continue;
            };
            if let Some(f) = &r.filtered {
                let mut deleted = crate::write_holds(&tx, std::slice::from_ref(f), &[])?;
                // And under the item's own key, whatever the caller passed.
                if f.held.is_some()
                    && network == Network::Bt as i64
                    && let Ok(k) = <[u8; 20]>::try_from(key.as_slice())
                {
                    deleted.extend(crate::delete_stored_under(&tx, &[k])?);
                }
                done.torrents_deleted.extend(deleted);
            }
            if keep.contains(&r.id) && r.filtered.is_none_or(|f| f.held.is_none()) {
                tx.prepare_cached(
                    "UPDATE unverified_items SET claims = NULL, flags = flags & ~?2 WHERE id = ?1",
                )?
                .execute([r.id, CLAIMS_PRIVATE])?;
                done.kept.push(r.id);
                continue;
            }
            gone.extend(delete_item(&tx, r.id, true)?);
            done.ids.push(r.id);
        }
        crate::pair_use::forget(&tx, &gone)?;
        tx.commit()?;
        if !done.ids.is_empty() || !done.kept.is_empty() {
            self.scrub_wal();
        }
        Ok(Some(done))
    }

    /// Removes torrent claims the rules now hold back (or that can't be
    /// judged), as [`refile_unverified`](Store::refile_unverified) does
    /// for items. A decision that holds (a tombstone or quarantine) also
    /// deletes the torrent, as the stored-torrent refile does: nothing
    /// stays stored under a held hash. A torrent that loses a claim that
    /// shaped it is logged for the index and marked for the backfill
    /// ([`ClaimsRefiled::rederive`]). `None` when the rules moved on.
    pub fn refile_claims(
        &mut self,
        refiled: &[RefiledClaims<'_>],
        current: impl FnOnce() -> bool,
    ) -> Result<Option<ClaimsRefiled>> {
        let tx = begin_write(&mut self.conn)?;
        if !current() {
            return Ok(None);
        }
        let mut done = ClaimsRefiled::default();
        for r in refiled {
            let lost: Option<Vec<u8>> = tx
                .prepare_cached(
                    "DELETE FROM torrent_claims WHERE torrent_id = ?1 AND source_id = ?2
                     RETURNING data",
                )?
                .query_row(params![r.torrent_id, r.source.get()], |r| r.get(0))
                .optional()?;
            let Some(data) = lost else { continue };
            done.claims += 1;
            // An answer the index serves, and a match or title the record
            // took from it, go with the claim (X-purge-index-shapes), in
            // this transaction, as the purge's Claims stage does.
            if shaped_or_unreadable(&data) {
                tx.prepare_cached("INSERT INTO reindex_log (torrent_id) VALUES (?1)")?
                    .execute([r.torrent_id])?;
                tx.prepare_cached(
                    "UPDATE torrent_parsed SET parser_ver = 0 WHERE torrent_id = ?1",
                )?
                .execute([r.torrent_id])?;
                done.rederive = true;
            }
            let Some(f) = &r.filtered else { continue };
            let mut deleted = crate::write_holds(&tx, std::slice::from_ref(f), &[])?;
            if f.held.is_some() {
                deleted.extend(crate::delete_stored_ids(&tx, &[r.torrent_id])?);
            }
            done.torrents_deleted.extend(deleted);
        }
        // A backfill batch that read the held-back claim would write its
        // title back over the mark (§20.9).
        if done.rederive {
            crate::rules::bump_class_gen(&tx)?;
        }
        tx.commit()?;
        if done.claims > 0 {
            self.scrub_wal();
        }
        Ok(Some(done))
    }

    /// Stores an unverified item's verified metadata as a torrent, in one
    /// transaction (see [`Promoted`]). The torrent keeps the item's id and
    /// gains its sources and claims; `t.source` is added too. It stays
    /// private-source if the item was and `t` says so. The id goes into
    /// `reindex_log`: it's below the search index's id watermark. A kept
    /// id is also queued for the percolator (SRC-2b,
    /// [`Store::promoted_due`]).
    ///
    /// `Error::Invalid` when `t`'s hashes don't include the item's key,
    /// `t` isn't verified metadata (§18.5: only that promotes), or `t` is
    /// a remote worker's record (`REMOTE_UNVERIFIED`), which only
    /// [`Store::promote_from`] with its worker promotes (WK-12's rail).
    /// `Error::NeverVerified` for a usenet item, which nothing promotes
    /// (UN-0); it's left as it was.
    ///
    /// **Insights** (SRC-2): a kept id at or below the searchable watermark
    /// is counted as newly searchable at `at` under `codes`, in this
    /// transaction ([`crate::insights::count_promoted`]), so a promoted
    /// torrent deleted later leaves the rollups consistent.
    pub fn promote(
        &mut self,
        id: i64,
        t: &PreparedTorrent<'_>,
        codes: SearchableCodes,
        at: i64,
    ) -> Result<Promoted> {
        self.promote_from(id, t, codes, at, 0, None, None)
    }

    /// [`Store::promote`] of a record `worker` prepared (WK-12: the
    /// authenticated session's id, 0 for the built-in worker). A remote
    /// worker's kept torrent, or the partial import its record upgrades,
    /// is recorded in `torrent_worker` in the promotion's transaction
    /// ([`crate::workers`]). A remote record (`REMOTE_UNVERIFIED`) with
    /// worker 0 is refused (`Error::Invalid`), with nothing written.
    /// `lists_epoch` and `core_epoch` are the judging engine's, as
    /// [`crate::WriteBatch::lists_epoch`] and
    /// [`crate::WriteBatch::core_epoch`].
    #[allow(clippy::too_many_arguments)]
    pub fn promote_from(
        &mut self,
        id: i64,
        t: &PreparedTorrent<'_>,
        codes: SearchableCodes,
        at: i64,
        worker: u32,
        lists_epoch: Option<i64>,
        core_epoch: Option<i64>,
    ) -> Result<Promoted> {
        crate::workers::check_attributed(t, worker)?;
        let p = t.torrent;
        // A usenet item is refused first, with its own error, whatever
        // `t` is; checked again in the transaction below.
        let network: Option<i64> = self
            .conn
            .prepare_cached("SELECT network FROM unverified_items WHERE id = ?1")?
            .query_row([id], |r| r.get(0))
            .optional()?;
        if network == Some(Network::Usenet as i64) {
            return Err(Error::NeverVerified);
        }
        if !t.verified {
            return Err(Error::Invalid("promotion needs verified metadata"));
        }
        if p.files.dict_id.is_some_and(|d| !self.codec.has_dict(d)) {
            return Err(Error::Corrupt("prepared blob names an unknown dictionary"));
        }
        let tx = begin_write(&mut self.conn)?;
        let row = tx
            .prepare_cached(&format!(
                "SELECT {ITEM_COLUMNS} FROM unverified_items WHERE id = ?1"
            ))?
            .query_row([id], read_item)
            .optional()?;
        let Some(row) = row else {
            return Ok(Promoted::Gone);
        };
        if row.network == Network::Usenet as i64 {
            return Err(Error::NeverVerified);
        }
        let hashes: Vec<[u8; 20]> = p.swarm_hashes().map(|h| h.0).collect();
        if row.network != Network::Bt as i64 || !hashes.iter().any(|h| h[..] == row.key[..]) {
            return Err(Error::Invalid(
                "promotion of a key the torrent doesn't hold",
            ));
        }
        if worker == 0 && crate::locally_verified(t) {
            crate::pairs::record(&tx, &hashes)?;
        }
        if held(&tx, &hashes)? {
            delete_item(&tx, id, true)?;
            // A dict verified here proves its swarm hashes are one
            // torrent's: the hold covers them all (a remote worker's other
            // hash is only its word), and nothing stays stored under any.
            if worker == 0 && crate::locally_verified(t) {
                crate::floor::hold_pair(&tx, &hashes)?;
            }
            crate::delete_stored_under(&tx, &hashes)?;
            tx.commit()?;
            self.scrub_wal();
            return Ok(Promoted::Held);
        }
        let item_source = SourceId::from_sql(row.source)?;
        // A disabled or purged source adds nothing (SRC-14b). With no live
        // finder left the item is the purge's: the torrent goes through
        // the usual insert, which refuses it the same way.
        let stopped = crate::sources::stopped_mask(&tx)?;
        let bits = ((row.sources as u64) | t.source.bit() as u64) & !stopped;
        if bits == 0 {
            return Ok(Promoted::Gone);
        }
        // The item's claims are a stopped source's: they're not carried.
        let row_claims = row
            .claims
            .as_ref()
            .filter(|_| stopped & item_source.bit() as u64 == 0);
        // The item's public mark may be a stopped finder's sighting: then
        // it's treated as private, so only a live public sighting (this
        // fetch, or a later one) makes it public (SRC-14b).
        let item_public = row.flags & PRIVATE == 0
            && (row.sources as u64) & stopped == 0
            && stopped & item_source.bit() as u64 == 0;
        let public = item_public || t.extra_flags & flags::PRIVATE_SOURCE == 0;
        let claims_private = i64::from(row.flags & CLAIMS_PRIVATE != 0);
        let out = if let Some(existing) = crate::find_any(&tx, p.swarm_hashes())? {
            crate::add_sources(&tx, existing, bits)?;
            if public {
                crate::make_public(&tx, existing)?;
            }
            // As `commit_one`: an import's partial file list, or its
            // unverified metadata, gets the fetched one.
            if t.extra_flags & flags::FILES_PARTIAL == 0
                && crate::upgrade_unverified(&tx, &self.codec, existing, t)?
            {
                crate::workers::record(&tx, Some(existing), worker)?;
            }
            if let Some(blob) = row_claims {
                tx.prepare_cached(
                    "INSERT INTO torrent_claims (torrent_id, source_id, flags, data)
                     VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING",
                )?
                .execute(params![
                    existing,
                    item_source.get(),
                    claims_private,
                    blob
                ])?;
            }
            Promoted::Merged(existing)
        } else {
            let mut fl = p.flags | t.extra_flags;
            if public {
                fl &= !flags::PRIVATE_SOURCE;
            } else {
                fl |= flags::PRIVATE_SOURCE;
            }
            let discovered = row.first_at.min(t.discovered_at);
            // `insert_new` takes the next id from `id_seq`: point it at the
            // item's id for this one insert, then put it back. The item's
            // id came from the sequence and was never a torrent's.
            let next: i64 = tx.query_row("SELECT next FROM id_seq", [], |r| r.get(0))?;
            if id <= 0 || id >= next {
                return Err(Error::Corrupt("unverified id outside the issued sequence"));
            }
            tx.execute("UPDATE id_seq SET next = ?1", [id])?;
            // The first finder, or the lowest live one when it's stopped.
            let first = if stopped & item_source.bit() as u64 == 0 {
                item_source
            } else {
                SourceId::new(bits.trailing_zeros() as u8).expect("bit under 64")
            };
            // Under the item's own id, which the open pass's mark may
            // already be past. The row is checked at this commit, and reads
            // apply the same check (`Store::raw_info`, `Store::files`). The
            // mark isn't moved here: it stops moving until the next open
            // checks what lies above it.
            let got = crate::insert_new(&tx, &self.codec, p, fl, discovered, t.metadata_at, first)?;
            tx.execute("UPDATE id_seq SET next = ?1", [next])?;
            if got != id {
                return Err(Error::Corrupt("promotion took another id"));
            }
            // Logged once, below, with the rest of the new row.
            crate::or_sources(&tx, id, bits)?;
            if let Some(blob) = row_claims {
                write_claims(&tx, id, item_source, blob, claims_private != 0, None)?;
            }
            tx.prepare_cached("INSERT INTO reindex_log (torrent_id) VALUES (?1)")?
                .execute([id])?;
            crate::saved::queue_promoted(&tx, tx.last_insert_rowid())?;
            crate::insights::count_promoted(&tx, id, at, codes)?;
            crate::workers::record(&tx, Some(id), worker)?;
            Promoted::Kept(id)
        };
        // Found by an always-adult source and not stored adult yet: marked
        // in this transaction, so the reclassification after it is retried.
        if let Promoted::Kept(t) | Promoted::Merged(t) = out {
            crate::mark_adult_found(&tx, self.adult_mark, t)?;
            // Judged by an engine older than the store's lists: put aside
            // until today's filter judges it.
            crate::list_pending::note_written(&tx, lists_epoch.unwrap_or(0), &[t])?;
            if let Some(judged) = core_epoch {
                crate::note_core_written(&tx, judged, &[t])?;
            }
        }
        // A promotion isn't a deletion: nothing is journalled.
        delete_item(&tx, id, false)?;
        tx.commit()?;
        Ok(out)
    }

    /// One step of purging `source` (§18.1: items only it found go, with
    /// all its claims and state; items others found too lose its bit).
    /// Each step is one transaction over at most `limit` (capped at
    /// [`MAX_PURGE_STEP`]) rows, fewer when they take long, so a purge of
    /// millions runs as a job that can stop between steps. Deleted keys
    /// and torrents are journalled for the snapshot purge.
    ///
    /// The source must be disabled or purged first (`Error::Invalid`
    /// otherwise), so nothing it finds meanwhile slips past the purge.
    ///
    /// When this connection's adult mark ([`Store::set_adult_mark`]) names
    /// `source`, a kept torrent it alone made Adult is derived again.
    pub fn purge_source(
        &mut self,
        source: SourceId,
        from: PurgeCursor,
        limit: usize,
    ) -> Result<PurgeStep> {
        self.purge_source_within(source, from, limit, PURGE_TIME)
    }

    /// [`Store::purge_source`] with the step's time given.
    fn purge_source_within(
        &mut self,
        source: SourceId,
        from: PurgeCursor,
        limit: usize,
        time: Duration,
    ) -> Result<PurgeStep> {
        let limit = limit.clamp(1, MAX_PURGE_STEP);
        let bit = source.bit();
        let tx = begin_write(&mut self.conn)?;
        // From here: the wait for another write isn't the step's.
        let started = Instant::now();
        let late = || started.elapsed() >= time;
        // Out of time: the next step goes on in the same stage.
        let mut cut = false;
        let state: Option<i64> = tx
            .query_row(
                "SELECT state FROM sources WHERE id = ?1",
                [source.get()],
                |r| r.get(0),
            )
            .optional()?;
        match state {
            None => return Err(Error::NotFound("source")),
            Some(s) if s == SourceState::Disabled as i64 || s == SourceState::Purged as i64 => {}
            Some(_) => return Err(Error::Invalid("purge of a source that isn't disabled")),
        }
        let mut step = PurgeStep::default();
        // The hashes of what it deletes, whose pairs go with them.
        let mut gone = Vec::new();
        let mut scanned = 0;
        let mut last = from.after;
        match from.stage {
            Stage::Unverified => {
                let rows: Vec<(i64, i64, i64)> = tx
                    .prepare_cached(unverified_page!())?
                    .query_map(params![from.after, limit as i64], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                for (id, sources, owner) in rows {
                    scanned += 1;
                    last = id;
                    let rest = sources & !bit;
                    match fate(sources, bit) {
                        Fate::Untouched => continue,
                        Fate::Delete => {
                            gone.extend(delete_item(&tx, id, true)?);
                            step.unverified_deleted += 1;
                            continue;
                        }
                        Fate::Keep => {}
                    }
                    if owner == i64::from(source.get()) {
                        tx.prepare_cached(
                            "UPDATE unverified_items
                             SET sources = ?2, source_id = ?3, claims = NULL, flags = flags & ~2
                             WHERE id = ?1",
                        )?
                        .execute(params![
                            id,
                            rest,
                            rest.trailing_zeros()
                        ])?;
                        step.unverified_kept += 1;
                    } else {
                        tx.prepare_cached(
                            "UPDATE unverified_items SET sources = ?2 WHERE id = ?1",
                        )?
                        .execute(params![id, rest])?;
                        step.unverified_kept += 1;
                    }
                }
            }
            Stage::Claims => {
                // A torrent that loses a claim that shaped its record is
                // derived again (ENR-G) and reindexed (X-purge-index-shapes):
                // a purged enrichment match or identification must not stay
                // in its record or its index entry. The index reads served
                // answers from the claims themselves, so the log entry, in
                // this transaction with the delete, drops the purged ids and
                // titles at its next pass whether or not the derivation
                // changes anything. RETURNING pairs the marks with exactly
                // the rows deleted. Plain feed claims shape neither, so their
                // torrents aren't marked.
                let mut delete = tx.prepare_cached(concat!(
                    "DELETE FROM torrent_claims WHERE rowid IN (SELECT rowid FROM ",
                    claims_of!(),
                    " LIMIT ?2) RETURNING torrent_id, data"
                ))?;
                let mut mark = tx.prepare_cached(
                    "UPDATE torrent_parsed SET parser_ver = 0 WHERE torrent_id = ?1",
                )?;
                let mut log =
                    tx.prepare_cached("INSERT INTO reindex_log (torrent_id) VALUES (?1)")?;
                let mut marked = false;
                while scanned < limit {
                    if scanned > 0 && late() {
                        cut = true;
                        break;
                    }
                    let some = PURGE_CLAIMS.min(limit - scanned);
                    let lost: Vec<(i64, Vec<u8>)> = delete
                        .query_map(params![source.get(), some as i64], |r| {
                            Ok((r.get(0)?, r.get(1)?))
                        })?
                        .collect::<rusqlite::Result<_>>()?;
                    scanned += lost.len();
                    for (id, data) in &lost {
                        // One that doesn't decode is marked: deriving again is
                        // the safe side. A torrent with no record yet has no
                        // row to mark but still counts: the backfill picks it
                        // up, and a batch may already have read the claim.
                        // A source holds one row per torrent, so each is
                        // logged once a step.
                        if shaped_or_unreadable(data) {
                            mark.execute(params![id])?;
                            log.execute(params![id])?;
                            marked = true;
                        }
                    }
                    if lost.len() < some {
                        break;
                    }
                }
                // A backfill batch that read these claims before the purge
                // would write the old match back over the mark, or into a
                // first record: moving the generation makes it rejected and
                // run again (§20.9). A purge of claims that shape nothing
                // leaves the generation.
                if marked {
                    crate::rules::bump_class_gen(&tx)?;
                    step.rederive = true;
                }
                step.claims_deleted = scanned;
            }
            Stage::Imports => {
                // What its import jobs left: candidates waiting, and each
                // stored torrent's membership. A private candidate keeps
                // its hash and privacy, without the job's text: a later
                // import of that hash is private by it, whichever job
                // wrote the claim (candidates fold into the oldest row).
                // A kept torrent no other job holds loses the import's
                // marks (its quality row and the imported flag), logged,
                // since its index entry reads them. One whose info the
                // import alone vouched for stays an import whose info is
                // unknown: its hash and privacy, without the import's
                // text or what was derived from it, so it's fetched again
                // (`wanted.rs`). It runs after the Torrents stage: a
                // torrent with no other source is gone, and the rollups'
                // move there saw the imported flag.
                let private = crate::import::Privacy::Private.code();
                {
                    let mut stmt = tx.prepare_cached(concat!(
                        "DELETE FROM import_candidates WHERE id IN (SELECT c.id FROM ",
                        candidates_of!(),
                        " AND c.privacy != ?3 LIMIT ?2)
                         RETURNING hash, substr(hash_v2, 1, 20)"
                    ))?;
                    let mut rows = stmt.query(params![source.get(), limit as i64, private])?;
                    while let Some(r) = rows.next()? {
                        gone.extend(crate::import::candidate_hashes(r)?);
                        step.candidates_deleted += 1;
                    }
                }
                let room = limit.saturating_sub(step.candidates_deleted);
                step.candidates_stripped = tx
                    .prepare_cached(concat!(
                        "UPDATE import_candidates SET name = NULL, size = NULL
                         WHERE id IN (SELECT c.id FROM ",
                        candidates_of!(),
                        " AND c.privacy = ?3 AND (c.name IS NOT NULL OR c.size IS NOT NULL)
                          LIMIT ?2)"
                    ))?
                    .execute(params![source.get(), room as i64, private])?;
                let room = room.saturating_sub(step.candidates_stripped);
                let members: Vec<(i64, i64)> = tx
                    .prepare_cached(concat!(
                        "SELECT m.torrent_id, m.job FROM ",
                        memberships_of!(),
                        " ORDER BY m.job, m.torrent_id LIMIT ?2"
                    ))?
                    .query_map(params![source.get(), room as i64], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                let mut forget = tx.prepare_cached(
                    "DELETE FROM import_membership WHERE torrent_id = ?1 AND job = ?2",
                )?;
                let mut held_elsewhere =
                    tx.prepare_cached("SELECT 1 FROM import_membership WHERE torrent_id = ?1")?;
                let mut quality =
                    tx.prepare_cached("DELETE FROM import_quality WHERE torrent_id = ?1")?;
                let mut unmark = tx.prepare_cached(
                    "UPDATE torrents SET flags = flags & ~?2 WHERE id = ?1 AND flags & ?2 != 0",
                )?;
                let mut log =
                    tx.prepare_cached("INSERT INTO reindex_log (torrent_id) VALUES (?1)")?;
                let mut row = tx.prepare_cached(
                    "SELECT info_hash, flags, first_source, metadata_at FROM torrents WHERE id = ?1",
                )?;
                // Insights' imported total counts it while it's marked, and
                // a repair's stored recount counts it once it isn't: both
                // follow the mark here, as an import's commit and delete do.
                let mut uncount = tx.prepare_cached(
                    "UPDATE insights_state SET value = value - 1 WHERE key = 'imported'
                     AND ?1 <= (SELECT coalesce(max(last_id), 0) FROM index_watermark_hour)",
                )?;
                let compacted = crate::insights_days::state(&tx)?.compacted_before_day;
                // Unknown info: its hash for a name, a partial file list
                // (none), and nothing derived from the import's text.
                let mut unknown = tx.prepare_cached(
                    "UPDATE torrents SET name = ?2, name_raw = NULL, name_enc = NULL,
                         legacy_enc = NULL, flags = flags | ?3, file_count = 0, content_type = NULL,
                         junk_score = NULL, group_key = NULL, comp = NULL
                     WHERE id = ?1",
                )?;
                let mut unverified = tx.prepare_cached(
                    "INSERT INTO import_quality (torrent_id, completeness, verification, privacy,
                         repair, source_at, imported_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, NULL, NULL)
                     ON CONFLICT (torrent_id) DO UPDATE SET completeness = ?2,
                         verification = ?3, privacy = ?4, repair = ?5, source_at = NULL",
                )?;
                let derived = [
                    "DELETE FROM torrent_raw WHERE torrent_id = ?1",
                    "DELETE FROM torrent_files WHERE torrent_id = ?1",
                    "DELETE FROM torrent_parsed WHERE torrent_id = ?1",
                    "DELETE FROM torrent_extra WHERE torrent_id = ?1",
                ];
                let mut reclassify = false;
                for &(id, job) in &members {
                    step.memberships_deleted += forget.execute(params![id, job])?;
                    if held_elsewhere.exists([id])? {
                        continue;
                    }
                    let (hash, fl, first_source, at): (Vec<u8>, i64, Option<u8>, i64) =
                        row.query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
                    if fl & flags::IMPORTED == 0 {
                        continue;
                    }
                    let Some(q) = crate::import::quality(&tx, id)? else {
                        continue;
                    };
                    if q.verification != crate::import::Verification::Verified {
                        unknown.execute(params![id, hex_name(&hash), flags::FILES_PARTIAL])?;
                        unverified.execute(params![
                            id,
                            crate::import::Completeness::Partial.code(),
                            crate::import::Verification::Unknown.code(),
                            q.privacy.code(),
                            crate::import::repair::MISSING_FILES
                                | crate::import::repair::LEFT_BEHIND
                        ])?;
                        for sql in derived {
                            tx.prepare_cached(sql)?.execute([id])?;
                        }
                        log.execute([id])?;
                        reclassify = true;
                        step.back_to_fetch += 1;
                        continue;
                    }
                    quality.execute([id])?;
                    unmark.execute(params![id, flags::IMPORTED])?;
                    log.execute([id])?;
                    uncount.execute([id])?;
                    step.imports_cleared += 1;
                    if let Some(first) = first_source {
                        count_stored(&tx, at.div_euclid(3600), compacted, first)?;
                        step.stored_added += 1;
                    }
                }
                // Its derived record is gone: the classifier's generation
                // moves, as a purge that reshapes a record moves it.
                if reclassify {
                    crate::rules::bump_class_gen(&tx)?;
                    step.rederive = true;
                }
                scanned = step.candidates_deleted + step.candidates_stripped + members.len();
            }
            Stage::Torrents => {
                let rows: Vec<(i64, i64, Option<u8>)> = tx
                    .prepare_cached(torrents_page!())?
                    .query_map(params![from.after, limit as i64], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                // Cached: the delete carries Insights' trigger (V11), so
                // the rollups count it as removed, as any deletion.
                let mut delete = tx.prepare_cached("DELETE FROM torrents WHERE id = ?1")?;
                let mut log =
                    tx.prepare_cached("INSERT INTO reindex_log (torrent_id) VALUES (?1)")?;
                let mut clear =
                    tx.prepare_cached("UPDATE torrents SET sources = sources & ~?2 WHERE id = ?1")?;
                // A torrent this source was first to find names a remaining
                // source as its first: the lowest one, since no source's own
                // time is stored; none when it has no other.
                let mut first = tx.prepare_cached(
                    "UPDATE torrents SET first_source = ?3 WHERE id = ?1 AND first_source = ?2",
                )?;
                // What its newly-stored count reads: a non-import is
                // counted at its `metadata_at` hour under its first source.
                let mut counted = tx.prepare_cached(
                    "SELECT metadata_at FROM torrents WHERE id = ?1 AND flags & ?2 = 0",
                )?;
                // An always-adult source made every torrent it found Adult
                // (X-source-adult, [`Store::set_adult_mark`]). One it found
                // that others keep, with no always-adult finder left, is
                // derived again when it's stored Adult: the backfill applies
                // detection, your correction and your rules as for any
                // torrent. Holds and the core's flag marks are never
                // touched (§20.5). Plain sources decide nothing in a
                // derivation, so their torrents aren't marked
                // (docs/decisions/2026-11-24-X-purge-rederive.md).
                let adult = self.adult_mark;
                let rederive = adult.sources & bit as u64 != 0;
                let mut mark = tx.prepare_cached(
                    "UPDATE torrent_parsed SET parser_ver = 0 WHERE torrent_id = ?1
                     AND EXISTS (SELECT 1 FROM torrents WHERE id = ?1 AND content_type = ?2)",
                )?;
                // Any such torrent moves the generation, marked or not: a
                // backfill batch (or the writer's adult step) that read its
                // old sources would otherwise store it Adult, and one not
                // enriched yet has nothing to mark.
                let mut moved = false;
                // Its first source and newly-stored count follow `to`.
                let mut rename = |id: i64, to: Option<u32>, step: &mut PurgeStep| -> Result<()> {
                    if first.execute(params![id, source.get(), to])? == 0 {
                        return Ok(());
                    }
                    step.firsts_moved += 1;
                    let at: Option<i64> = counted
                        .query_row(params![id, flags::IMPORTED], |r| r.get(0))
                        .optional()?;
                    if let (Some(at), Some(to)) = (at, to) {
                        step.stored_moved +=
                            move_stored(&tx, at.div_euclid(3600), source.get(), to)?;
                    }
                    Ok(())
                };
                for (id, sources, first_source) in rows {
                    if scanned > 0 && late() {
                        cut = true;
                        break;
                    }
                    scanned += 1;
                    last = id;
                    match fate(sources, bit) {
                        // One that names it without its bit.
                        Fate::Untouched if first_source == Some(source.get()) => {
                            rename(id, remaining(sources & !bit), &mut step)?;
                            log.execute([id])?;
                        }
                        Fate::Untouched => {}
                        Fate::Delete => {
                            gone.extend(crate::pair_use::hashes_of(&tx, id)?);
                            delete.execute([id])?;
                            log.execute([id])?;
                            step.torrents_deleted.push(id);
                        }
                        Fate::Keep => {
                            // Its index entry names its sources: logged, so
                            // the next pass writes it without this one.
                            clear.execute(params![id, bit])?;
                            log.execute([id])?;
                            step.torrents_kept += 1;
                            rename(id, remaining(sources & !bit), &mut step)?;
                            if rederive && (sources & !bit) as u64 & adult.sources == 0 {
                                mark.execute(params![id, adult.content_type])?;
                                moved = true;
                            }
                        }
                    }
                }
                if moved {
                    crate::rules::bump_class_gen(&tx)?;
                    step.rederive = true;
                }
            }
            Stage::State => {
                step.state_deleted = tx
                    .prepare_cached(concat!("DELETE FROM ", state_of!()))?
                    .execute([source.get()])?;
                // Keys it queued before it was disabled would otherwise be
                // stored under its bit after the purge. The pipeline's
                // in-memory queue is SRC-14's to drop.
                crate::queue_log::fold(&tx)?;
                step.queue_deleted = tx
                    .prepare_cached(concat!("DELETE FROM ", queue_of!()))?
                    .execute([source.get()])?;
                // Its funnel and its rollups, with the newly-stored counts
                // the Torrents stage didn't move (torrents gone with it).
                (step.cohorts_deleted, step.rollups_deleted) = drop_counts(&tx, source)?;
            }
        }
        crate::pair_use::forget(&tx, &gone)?;
        step.next = if from.stage == Stage::State {
            None
        } else if scanned < limit && !cut {
            let stage = match from.stage {
                Stage::Unverified => Stage::Claims,
                Stage::Claims => Stage::Torrents,
                Stage::Torrents => Stage::Imports,
                _ => Stage::State,
            };
            Some(PurgeCursor { stage, after: 0 })
        } else {
            Some(PurgeCursor {
                stage: from.stage,
                after: last,
            })
        };
        tx.commit()?;
        if step.unverified_deleted
            + step.unverified_kept
            + step.claims_deleted
            + step.candidates_deleted
            + step.candidates_stripped
            + step.memberships_deleted
            + step.back_to_fetch
            > 0
            || !step.torrents_deleted.is_empty()
        {
            self.scrub_wal();
        }
        Ok(step)
    }

    /// What purging `source` would remove now ([`PurgePreview`]),
    /// changing nothing. It reads the rows the purge reads, in the same
    /// pages, and judges each with the same rule (`fate`), so the two
    /// agree. Each page is its own short read, never one snapshot held
    /// across the scan, so a purge step's WAL checkpoint never waits on a
    /// preview of millions of rows. The counts are therefore exact only
    /// while nothing writes, which is already the case they promise:
    /// unlike [`Store::purge_source`] the preview doesn't need the source
    /// off, and an enabled source can still find more before a purge turns
    /// it off. It reads every unverified item and torrent once, as a purge
    /// does: run it on a reader ([`Store::open_reader`]) to keep the
    /// writer free. `Error::NotFound` for an unknown source.
    pub fn purge_preview(&self, source: SourceId) -> Result<PurgePreview> {
        let bit = source.bit();
        let conn = &self.conn;
        let known: Option<i64> = conn
            .query_row("SELECT 1 FROM sources WHERE id = ?1", [source.get()], |r| {
                r.get(0)
            })
            .optional()?;
        if known.is_none() {
            return Err(Error::NotFound("source"));
        }
        let mut preview = PurgePreview::default();
        let tally = |sources: i64, deleted: &mut u64, kept: &mut u64| match fate(sources, bit) {
            Fate::Untouched => {}
            Fate::Delete => *deleted += 1,
            Fate::Keep => *kept += 1,
        };
        let page = MAX_PURGE_STEP as i64;
        let mut unverified = conn.prepare_cached(unverified_page!())?;
        let mut after = 0;
        loop {
            let rows: Vec<(i64, i64)> = unverified
                .query_map(params![after, page], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for &(_, sources) in &rows {
                tally(
                    sources,
                    &mut preview.unverified_deleted,
                    &mut preview.unverified_kept,
                );
            }
            match rows.last() {
                Some(&(id, _)) if rows.len() as i64 == page => after = id,
                _ => break,
            }
        }
        drop(unverified);
        // The torrent pages, with what a kept one's first source and
        // newly-stored count read: kept torrents this source found first,
        // and the non-imports among them by `metadata_at` hour.
        let mut torrents = conn.prepare_cached(
            "SELECT id, sources, first_source, flags, metadata_at FROM torrents
             WHERE id > ?1 ORDER BY id LIMIT ?2",
        )?;
        let mut by_hour: std::collections::HashMap<i64, i64> = Default::default();
        let mut after = 0;
        loop {
            let rows: Vec<(i64, i64, Option<u8>, i64, i64)> = torrents
                .query_map(params![after, page], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            for &(_, sources, first, fl, at) in &rows {
                tally(
                    sources,
                    &mut preview.torrents_deleted,
                    &mut preview.torrents_kept,
                );
                if fate(sources, bit) != Fate::Delete && first == Some(source.get()) {
                    preview.firsts_moved += 1;
                    if fl & flags::IMPORTED == 0 && remaining(sources & !bit).is_some() {
                        *by_hour.entry(at.div_euclid(3600)).or_default() += 1;
                    }
                }
            }
            match rows.last() {
                Some(&(id, ..)) if rows.len() as i64 == page => after = id,
                _ => break,
            }
        }
        drop(torrents);
        let count = |sql: &str| -> Result<u64> {
            Ok(conn.query_row(sql, [source.get()], |r| r.get::<_, i64>(0))? as u64)
        };
        preview.claims_deleted = count(concat!("SELECT count(*) FROM ", claims_of!()))?;
        // Its jobs' candidates and memberships, in short pages as above.
        let private = crate::import::Privacy::Private.code();
        let mut candidates = conn.prepare_cached(concat!(
            "SELECT c.id, c.privacy, c.name IS NOT NULL OR c.size IS NOT NULL FROM ",
            candidates_of!(),
            " AND c.id > ?2 ORDER BY c.id LIMIT ?3"
        ))?;
        let mut after = 0;
        loop {
            let rows: Vec<(i64, i64, bool)> = candidates
                .query_map(params![source.get(), after, page], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            for &(_, privacy, text) in &rows {
                if privacy != private {
                    preview.candidates_deleted += 1;
                } else if text {
                    preview.candidates_stripped += 1;
                }
            }
            match rows.last() {
                Some(&(id, ..)) if rows.len() as i64 == page => after = id,
                _ => break,
            }
        }
        drop(candidates);
        let mut memberships = conn.prepare_cached(concat!(
            "SELECT m.job, m.torrent_id FROM ",
            memberships_of!(),
            " AND (m.job, m.torrent_id) > (?2, ?3) ORDER BY m.job, m.torrent_id LIMIT ?4"
        ))?;
        // Each torrent once: at its membership in the lowest of its jobs.
        let mut first_of = conn.prepare_cached(concat!(
            "SELECT NOT EXISTS (SELECT 1 FROM import_membership o
                                WHERE o.torrent_id = ?2 AND o.job < ?3 AND o.job IN ",
            jobs_of!(),
            ")"
        ))?;
        let mut held_elsewhere = conn.prepare_cached(concat!(
            "SELECT 1 FROM import_membership o WHERE o.torrent_id = ?2 AND o.job NOT IN ",
            jobs_of!()
        ))?;
        let mut torrent = conn.prepare_cached(
            "SELECT t.sources, t.flags, t.first_source,
                 coalesce(q.verification = ?2, t.info_size > 0)
             FROM torrents t LEFT JOIN import_quality q ON q.torrent_id = t.id
             WHERE t.id = ?1",
        )?;
        let verified = crate::import::Verification::Verified.code();
        let (mut job, mut after) = (0i64, 0i64);
        loop {
            let rows: Vec<(i64, i64)> = memberships
                .query_map(params![source.get(), job, after, page], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?
                .collect::<rusqlite::Result<_>>()?;
            for &(j, id) in &rows {
                let Some((sources, fl, first, vouched)) = torrent
                    .query_row(params![id, verified], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, i64>(1)?,
                            r.get::<_, Option<u8>>(2)?,
                            r.get::<_, bool>(3)?,
                        ))
                    })
                    .optional()?
                else {
                    continue;
                };
                // The Torrents stage's deletes take their own memberships
                // with them.
                if fate(sources, bit) == Fate::Delete {
                    continue;
                }
                preview.memberships_deleted += 1;
                if !first_of.query_row(params![source.get(), id, j], |r| r.get::<_, bool>(0))?
                    || held_elsewhere.exists(params![source.get(), id])?
                    || fl & flags::IMPORTED == 0
                {
                    continue;
                }
                if !vouched {
                    preview.back_to_fetch += 1;
                    continue;
                }
                preview.imports_cleared += 1;
                // Its first source as the Torrents stage leaves it.
                let first = if first == Some(source.get()) {
                    remaining(sources & !bit)
                } else {
                    first.map(u32::from)
                };
                if first.is_some() {
                    preview.stored_added += 1;
                }
            }
            match rows.last() {
                Some(&(j, id)) if rows.len() as i64 == page => (job, after) = (j, id),
                _ => break,
            }
        }
        preview.state_deleted = count(concat!("SELECT count(*) FROM ", state_of!()))?;
        preview.queue_deleted = (crate::queue_log::load(conn)?.iter())
            .filter(|q| q.source == source)
            .count() as u64;
        (preview.stored_moved, preview.rollups_deleted) = previewed_stored(conn, source, by_hour)?;
        for table in COHORTS_OF {
            preview.cohorts_deleted += count(&format!("SELECT count(*) FROM {table}"))?;
        }
        Ok(preview)
    }

    /// One step of purging a network tier's unverified items (§18.6's
    /// one-click purge per tier): at most `limit` (capped at
    /// [`MAX_PURGE_STEP`]) items with ids after `after`, in one
    /// transaction, whatever sources found them. Clearnet BitTorrent isn't
    /// a tier this purges (`Error::Invalid`): its items are the
    /// verification queue's, and its torrents are the store's.
    ///
    /// The store doesn't know which sources write a tier (that's their
    /// manifests'), so the caller disables them first, as for
    /// [`Store::purge_source`]: an item a running source writes behind the
    /// cursor would survive the purge. Deleted items aren't journalled for
    /// the snapshot purge (`docs/decisions/2026-11-12-UN-0.md`).
    pub fn purge_network(
        &mut self,
        network: Network,
        after: i64,
        limit: usize,
    ) -> Result<NetworkPurgeStep> {
        if network == Network::Bt {
            return Err(Error::Invalid("the clearnet tier isn't purged by network"));
        }
        let limit = limit.clamp(1, MAX_PURGE_STEP);
        let tx = begin_write(&mut self.conn)?;
        let ids: Vec<i64> = tx
            .prepare_cached(PURGE_PAGE)?
            .query_map(params![network as i64, after, limit as i64], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for &id in &ids {
            // Not journalled: the snapshot journal holds swarm hashes only.
            delete_item(&tx, id, false)?;
        }
        // The tier's purge is recorded, so the snapshot purge drops the
        // tier's items from every snapshot taken before it.
        crate::snapshots::record_purge(
            &tx,
            &format!("{}{}", crate::snapshots::PURGED_NETWORK_KEY, network as i64),
        )?;
        tx.commit()?;
        if !ids.is_empty() {
            self.scrub_wal();
        }
        Ok(NetworkPurgeStep {
            next: (ids.len() == limit).then(|| ids[ids.len() - 1]),
            deleted: ids.len(),
        })
    }

    /// Unverified items stored under `network`: the count a tier purge
    /// would remove now, and what [`USENET_CAP`] bounds. Read from the
    /// kept count (V16), not by counting the rows.
    pub fn unverified_count(&self, network: Network) -> Result<u64> {
        stored_count(&self.conn, network)
    }

    /// A plugin's state value.
    pub fn plugin_state(&self, source: SourceId, key: &str) -> Result<Option<Vec<u8>>> {
        check_state(key, None)?;
        Ok(self
            .conn
            .prepare_cached("SELECT value FROM source_state WHERE source_id = ?1 AND key = ?2")?
            .query_row(params![source.get(), key], |r| r.get(0))
            .optional()?)
    }

    /// Sets (or with `None` removes) a plugin's state value.
    /// `Error::Invalid` for a key or value over the limits, or a new key
    /// past [`STATE_MAX_KEYS`]. Writes nothing once the source's purge has
    /// begun.
    pub fn set_plugin_state(
        &mut self,
        source: SourceId,
        key: &str,
        value: Option<&[u8]>,
    ) -> Result<()> {
        self.swap_plugin_state(source, key, None, value, false)
            .map(|_| ())
    }

    /// Compare-and-set: writes `new` (or removes the key for `None`) only
    /// when the current value is `expected` (`None`: absent). Whether it
    /// wrote.
    pub fn compare_and_set_plugin_state(
        &mut self,
        source: SourceId,
        key: &str,
        expected: Option<&[u8]>,
        new: Option<&[u8]>,
    ) -> Result<bool> {
        self.swap_plugin_state(source, key, expected, new, true)
    }

    fn swap_plugin_state(
        &mut self,
        source: SourceId,
        key: &str,
        expected: Option<&[u8]>,
        new: Option<&[u8]>,
        compare: bool,
    ) -> Result<bool> {
        check_state(key, new)?;
        let tx = begin_write(&mut self.conn)?;
        // Once its purge has begun, a source's state is going: a plugin's
        // write that comes late (queued before the plugin was stopped)
        // writes nothing (§18.1).
        if crate::sources::purging_or_purged(&tx, source)? {
            return Ok(false);
        }
        if !put_state(&tx, source, key, expected, new, compare)? {
            return Ok(false);
        }
        tx.commit()?;
        Ok(true)
    }
}

/// [`Store::compare_and_set_plugin_state`]'s write, in the caller's
/// transaction; `new` already checked ([`check_state`]). False when
/// `compare` and the current value isn't `expected`.
fn put_state(
    tx: &Connection,
    source: SourceId,
    key: &str,
    expected: Option<&[u8]>,
    new: Option<&[u8]>,
    compare: bool,
) -> Result<bool> {
    let current: Option<Vec<u8>> = tx
        .prepare_cached("SELECT value FROM source_state WHERE source_id = ?1 AND key = ?2")?
        .query_row(params![source.get(), key], |r| r.get(0))
        .optional()?;
    if compare && current.as_deref() != expected {
        return Ok(false);
    }
    match new {
        Some(v) => {
            if current.is_none() {
                let n: i64 = tx
                    .prepare_cached("SELECT count(*) FROM source_state WHERE source_id = ?1")?
                    .query_row([source.get()], |r| r.get(0))?;
                if n >= STATE_MAX_KEYS as i64 {
                    return Err(Error::Invalid("plugin state is full"));
                }
            }
            tx.prepare_cached(
                "INSERT INTO source_state (source_id, key, value) VALUES (?1, ?2, ?3)
                     ON CONFLICT DO UPDATE SET value = excluded.value",
            )?
            .execute(params![source.get(), key, v])?;
        }
        None => {
            tx.prepare_cached("DELETE FROM source_state WHERE source_id = ?1 AND key = ?2")?
                .execute(params![source.get(), key])?;
        }
    }
    Ok(true)
}

const ITEM_COLUMNS: &str = "id, network, key, source_id, sources, flags, claims, first_at, last_at";

/// An `unverified_items` row as stored.
struct RawItem {
    id: i64,
    network: i64,
    key: Vec<u8>,
    source: i64,
    sources: i64,
    flags: i64,
    claims: Option<Vec<u8>>,
    first_at: i64,
    last_at: i64,
}

fn read_item(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawItem> {
    Ok(RawItem {
        id: r.get(0)?,
        network: r.get(1)?,
        key: r.get(2)?,
        source: r.get(3)?,
        sources: r.get(4)?,
        flags: r.get(5)?,
        claims: r.get(6)?,
        first_at: r.get(7)?,
        last_at: r.get(8)?,
    })
}

impl RawItem {
    fn into_item(self) -> Result<UnverifiedItem> {
        let (claims, unreadable) = match &self.claims {
            None => (None, false),
            Some(b) => match claims::decode(b) {
                Ok(c) => (Some(c), false),
                Err(_) => (None, true),
            },
        };
        let network = Network::from_sql(self.network)?;
        Ok(UnverifiedItem {
            id: self.id,
            network,
            key: self.key,
            source: SourceId::from_sql(self.source)?,
            sources: self.sources as u64,
            private_source: forced_private(network, self.flags),
            claims_private: self.flags & CLAIMS_PRIVATE != 0
                || (network == Network::Usenet && claims.is_some()),
            claims,
            unreadable,
            first_at: self.first_at,
            last_at: self.last_at,
        })
    }
}

fn encode(c: &Claims, level: i32) -> Result<Vec<u8>> {
    claims::encode(c, level).map_err(|_| Error::Invalid("claims over a limit"))
}

/// Refuses writes from a source that's disabled or purged: a poll still in
/// flight when the user disabled it, or one finishing after its purge
/// passed, mustn't put back what the purge removed. Checked inside the
/// write's transaction, so a purge (which needs the source disabled
/// first) and a write never interleave. A paused source may still finish.
fn check_running(conn: &Connection, source: SourceId) -> Result<()> {
    let state: Option<i64> = conn
        .prepare_cached("SELECT state FROM sources WHERE id = ?1")?
        .query_row([source.get()], |r| r.get(0))
        .optional()?;
    match state {
        None => Err(Error::NotFound("source")),
        Some(s) if s == SourceState::Disabled as i64 || s == SourceState::Purged as i64 => {
            Err(Error::Invalid("a write from a disabled source"))
        }
        Some(_) => Ok(()),
    }
}

fn check_key(network: Network, key: &[u8]) -> Result<()> {
    match network {
        Network::Bt if key.len() == 20 => Ok(()),
        Network::Bt => Err(Error::Invalid("a BitTorrent key is 20 bytes")),
        Network::Usenet if key.len() == 32 => Ok(()),
        Network::Usenet => Err(Error::Invalid("a usenet key is 32 bytes")),
    }
}

/// Whether a stored item is private-source: its flag, or always for a
/// usenet item (§18.7), so even a row written outside this module reads
/// back private.
fn forced_private(network: Network, flags: i64) -> bool {
    network == Network::Usenet || flags & PRIVATE != 0
}

/// [`cap_network`]'s eviction: `network`'s lowest ids, read in order
/// through `unverified_items_network` (V16).
const EVICT_OLDEST: &str = "DELETE FROM unverified_items WHERE id IN (
    SELECT id FROM unverified_items WHERE network = ?1 ORDER BY id LIMIT ?2)";
/// [`cap_bt_source`]'s eviction: a source's lowest BitTorrent ids, read in
/// order through `unverified_items_source` (V21).
const EVICT_SOURCE_OLDEST: &str = "SELECT id FROM unverified_items
    WHERE network = 0 AND source_id = ?1 ORDER BY id LIMIT ?2";
/// [`cap_bt`]'s eviction: the network's lowest ids, through
/// `unverified_items_network` (V16).
const EVICT_NETWORK_OLDEST: &str = "SELECT id FROM unverified_items
    WHERE network = ?1 ORDER BY id LIMIT ?2";
/// Whether any BitTorrent item was last reported before `?1`, through
/// `unverified_items_last` (V21).
const AGED_DUE: &str = "SELECT EXISTS (SELECT 1 FROM unverified_items
    WHERE network = 0 AND last_at < ?1)";
/// [`Store::age_out_unverified`]'s page: the least recently reported
/// first, through the same index.
const AGED_PAGE: &str = "SELECT id FROM unverified_items
    WHERE network = 0 AND last_at < ?1 ORDER BY last_at LIMIT ?2";
/// [`Store::purge_network`]'s page, through the same index.
const PURGE_PAGE: &str = "SELECT id FROM unverified_items WHERE network = ?1 AND id > ?2
    ORDER BY id LIMIT ?3";

/// [`Tier::recount`]'s count of a network: one pass over the network's
/// entries in an index that covers it, with no table read.
const COUNT_NETWORK: &str = "SELECT count(*) FROM unverified_items WHERE network = ?1";
/// [`Tier::recount`]'s count of a source's BitTorrent items: one pass over
/// its entries in `unverified_items_source` (V21), which covers it.
const COUNT_BT_SOURCE: &str =
    "SELECT count(*) FROM unverified_items WHERE network = 0 AND source_id = ?1";
/// The item [`EVICT_OLDEST`] would delete last, for `?2` = its count less
/// one.
const EVICT_LAST: &str = "SELECT id FROM unverified_items WHERE network = ?1
    ORDER BY id LIMIT 1 OFFSET ?2";
/// The network's highest id below `?2`: the last item it held before a
/// write's first new one, one seek through `unverified_items_network`.
const LAST_BEFORE: &str = "SELECT max(id) FROM unverified_items WHERE network = ?1 AND id < ?2";
/// A source's highest BitTorrent id below `?2`, one seek through
/// `unverified_items_source` (V21).
const LAST_BEFORE_BT_SOURCE: &str = "SELECT max(id) FROM unverified_items
    WHERE network = 0 AND source_id = ?1 AND id < ?2";

/// Item ids per periodic kept-count check: the write whose new items take
/// a tier's highest id past a multiple of this recounts the tier
/// ([`Tier::recount_due`]: the usenet cap's [`cap_network`],
/// X-unverified-count-heal; the BitTorrent caps' [`cap_bt`] and
/// [`cap_bt_source`], X-bt-count-heal). Ids come from the store's
/// one sequence (`id_seq`: torrents and every network's items), never
/// reused, so this check recounts each tier about once per this many ids
/// taken. It can fire again within the same multiple when the tier's
/// newest items were deleted since its last write; the caps' other
/// checks recount on their own (while the tier is over the cap, every
/// adding write does).
pub const RECOUNT_EVERY: i64 = 1 << 16;

/// The items of one network a write added: how many, and their lowest and
/// highest ids.
#[derive(Debug, Clone, Copy, Default)]
struct Added {
    n: u64,
    first: i64,
    last: i64,
}

impl Added {
    fn push(&mut self, id: i64) {
        if self.n == 0 {
            self.first = id;
            self.last = id;
        } else {
            self.first = self.first.min(id);
            self.last = self.last.max(id);
        }
        self.n += 1;
    }
}

/// Drops `network`'s oldest unverified items (lowest id: first found)
/// past `cap`, at most [`MAX_PURGE_STEP`] in this call. An old item seen
/// again in the same batch is still old: it can go, though the call
/// reported it as [`Put::Existing`]. Usenet items have
/// no swarm hash, so nothing is journalled. `added` is what this write
/// added to the network.
///
/// The count is V16's kept one ([`Tier::stored`]): one row read, so a
/// write under the cap does no counting. The eviction reads the lowest
/// ids through `unverified_items_network`, with no sort
/// (X-unverified-cap-index).
///
/// The kept count is checked against the rows ([`Tier::recount`]) before
/// it evicts anything, when any holds (X-unverified-count-heal):
/// - it says the network was over the cap before this write (it's more
///   than `cap` plus what the write added). An exact count is never over
///   after a capped write unless the cap was lowered or the network was
///   more than a step over, so a write at the cap pays nothing, and a
///   count that drifted over the cap is corrected before it evicts a row;
/// - the write's new items take the network's highest id past a multiple
///   of [`RECOUNT_EVERY`], or the network held nothing before them
///   ([`Tier::recount_due`]). That bounds how long any other drift, up or
///   down, lasts;
/// - the eviction would reach the write's own new items, or run out of
///   items ([`reaches_new`]). A count too high that still reads at or
///   under the cap can then never evict a write's own finds, or empty a
///   small tier, while it waits for a mark.
fn cap_network(tx: &Transaction<'_>, network: Network, cap: u64, added: Added) -> Result<usize> {
    let tier = Tier::Network(network);
    let excess_of = |n: u64| n.saturating_sub(cap).min(MAX_PURGE_STEP as u64);
    let mut n = tier.stored(tx)?;
    let counted = n > cap.saturating_add(added.n) || tier.recount_due(tx, added)?;
    if counted {
        n = tier.recount(tx)?;
    }
    let mut excess = excess_of(n);
    if excess > 0 && !counted && reaches_new(tx, network, excess, added)? {
        n = tier.recount(tx)?;
        excess = excess_of(n);
    }
    if excess == 0 {
        return Ok(0);
    }
    Ok(tx
        .prepare_cached(EVICT_OLDEST)?
        .execute(params![network as i64, excess as i64])?)
}

/// Whether evicting `excess` of `network`'s oldest items would reach
/// `added`, this write's own new items, or run out of items: the item
/// the eviction would delete last, read through `unverified_items_network`
/// (a walk over the entries the eviction reads anyway). With an exact
/// count and a batch no bigger than the cap, it never does.
fn reaches_new(tx: &Transaction<'_>, network: Network, excess: u64, added: Added) -> Result<bool> {
    let last: Option<i64> = tx
        .prepare_cached(EVICT_LAST)?
        .query_row(params![network as i64, excess as i64 - 1], |r| r.get(0))
        .optional()?;
    Ok(last.is_none_or(|id| added.n > 0 && id >= added.first))
}

/// A kept count a cap trusts, and the rows it counts: a network's items
/// (V16's `unverified_counts`, which [`cap_network`] and [`cap_bt`] read)
/// or one source's BitTorrent items by `source_id` (V21's
/// `unverified_source_counts`, which [`cap_bt_source`] reads). Their
/// triggers keep both exact in every write's transaction; the caps check
/// them against the rows anyway, on the same rules (X-unverified-count-heal,
/// X-bt-count-heal), since a count too high would evict below the cap and,
/// unlike `count(*)`, never come back by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tier {
    Network(Network),
    BtSource(i64),
}

impl Tier {
    /// The kept count as stored: `None` when it has no row.
    fn kept(self, conn: &Connection) -> Result<Option<i64>> {
        Ok(match self {
            Tier::Network(network) => conn
                .prepare_cached("SELECT n FROM unverified_counts WHERE network = ?1")?
                .query_row([network as i64], |r| r.get(0))
                .optional()?,
            Tier::BtSource(source) => conn
                .prepare_cached(
                    "SELECT n FROM unverified_source_counts WHERE network = 0 AND source_id = ?1",
                )?
                .query_row([source], |r| r.get(0))
                .optional()?,
        })
    }

    /// The kept count as a cap reads it: one row read. No row is no
    /// items; a negative count (only a write the triggers missed could
    /// leave one) reads as 0, so it evicts nothing.
    fn stored(self, conn: &Connection) -> Result<u64> {
        Ok(self
            .kept(conn)?
            .map_or(0, |n| u64::try_from(n).unwrap_or(0)))
    }

    /// Whether `added`'s ids take the tier's highest id past a multiple
    /// of [`RECOUNT_EVERY`], or the tier held nothing before them (its
    /// count is then the write's own items, cheap to check). One seek
    /// through the tier's index. No new items: no.
    fn recount_due(self, tx: &Transaction<'_>, added: Added) -> Result<bool> {
        if added.n == 0 {
            return Ok(false);
        }
        let before: Option<i64> = match self {
            Tier::Network(network) => tx
                .prepare_cached(LAST_BEFORE)?
                .query_row(params![network as i64, added.first], |r| r.get(0))?,
            Tier::BtSource(source) => tx
                .prepare_cached(LAST_BEFORE_BT_SOURCE)?
                .query_row(params![source, added.first], |r| r.get(0))?,
        };
        Ok(before
            .is_none_or(|b| added.last.div_euclid(RECOUNT_EVERY) != b.div_euclid(RECOUNT_EVERY)))
    }

    /// Counts the tier's rows and, when the kept count differs (too high,
    /// too low, negative or missing), sets it to that, in the write's
    /// transaction. A correct count, or no rows and no count row, writes
    /// nothing. Its cost is one pass over the tier's index entries: the
    /// tier the cap bounds. Returns the count.
    fn recount(self, tx: &Transaction<'_>) -> Result<u64> {
        let rows: i64 = match self {
            Tier::Network(network) => tx
                .prepare_cached(COUNT_NETWORK)?
                .query_row([network as i64], |r| r.get(0))?,
            Tier::BtSource(source) => tx
                .prepare_cached(COUNT_BT_SOURCE)?
                .query_row([source], |r| r.get(0))?,
        };
        let kept = self.kept(tx)?;
        if kept != Some(rows) && (rows != 0 || kept.is_some()) {
            match self {
                Tier::Network(network) => tx
                    .prepare_cached(
                        "INSERT INTO unverified_counts (network, n) VALUES (?1, ?2)
                         ON CONFLICT (network) DO UPDATE SET n = excluded.n",
                    )?
                    .execute(params![network as i64, rows])?,
                Tier::BtSource(source) => tx
                    .prepare_cached(
                        "INSERT INTO unverified_source_counts (network, source_id, n)
                         VALUES (0, ?1, ?2)
                         ON CONFLICT (network, source_id) DO UPDATE SET n = excluded.n",
                    )?
                    .execute(params![source, rows])?,
            };
        }
        Ok(u64::try_from(rows).unwrap_or(0))
    }

    /// The tier's `n` lowest ids, in order, through its index with no
    /// sort ([`EVICT_NETWORK_OLDEST`], [`EVICT_SOURCE_OLDEST`]).
    fn oldest(self, tx: &Transaction<'_>, n: u64) -> Result<Vec<i64>> {
        let n = i64::try_from(n).unwrap_or(i64::MAX);
        let ids = match self {
            Tier::Network(network) => tx
                .prepare_cached(EVICT_NETWORK_OLDEST)?
                .query_map(params![network as i64, n], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?,
            Tier::BtSource(source) => tx
                .prepare_cached(EVICT_SOURCE_OLDEST)?
                .query_map(params![source, n], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?,
        };
        Ok(ids)
    }
}

/// Drops `source`'s oldest BitTorrent items past `cap`: at
/// most [`MAX_PURGE_STEP`] more than the `put` items this write put
/// (new, or seen again), so the source ends at or under `cap` whenever it
/// started there, and comes closer by a step each write when it didn't.
/// `added` is the source's items the write added. See [`cap_bt_tier`].
fn cap_bt_source(
    tx: &Transaction<'_>,
    source: i64,
    cap: u64,
    put: u64,
    added: Added,
) -> Result<u64> {
    cap_bt_tier(tx, Tier::BtSource(source), cap, put, added)
}

/// Drops the network's oldest BitTorrent items past `cap`, at
/// most [`MAX_PURGE_STEP`] more than the `added` this write gave it. See
/// [`cap_bt_tier`].
fn cap_bt(tx: &Transaction<'_>, cap: u64, added: Added) -> Result<u64> {
    cap_bt_tier(tx, Tier::Network(Network::Bt), cap, added.n, added)
}

/// Drops `tier`'s oldest items (lowest id: first found) past `cap`, at
/// most [`MAX_PURGE_STEP`] more than the `put` items this write put in
/// it; `added` is the tier's items the write added. Not journalled: an
/// item a cap drops may stay in a snapshot until that snapshot expires,
/// as a usenet item the usenet cap drops does.
///
/// The count is the kept one ([`Tier::stored`]). It's checked against the
/// rows ([`Tier::recount`]) before anything is evicted, on the usenet
/// cap's rules ([`cap_network`], X-bt-count-heal), when any holds:
/// - it says the tier was over the cap before this write: it's more than
///   `cap` plus what the write put (a source's count also grows when it
///   takes over an item no source had claims for). An exact count is
///   never over after a capped write unless the cap was lowered, the
///   tier was more than a step over, or a purge handed the source items
///   past its cap; then every write recounts until it's back under, a
///   step a write;
/// - the write's new items take the tier's highest id past a multiple of
///   [`RECOUNT_EVERY`], or the tier held nothing before them
///   ([`Tier::recount_due`]);
/// - the page of ids the eviction would delete reaches the write's own
///   new items, or would leave the tier empty (or runs out of items).
///   The page is read anyway, one id longer, so this check costs next to
///   nothing. With an exact count it holds only for a write that puts
///   more than the cap in one go, where the recount confirms the count. A
///   count too high that still reads at or under the cap plus what the
///   write put can then never evict the write's own finds or empty the
///   tier while it waits for a mark; what's left to the mark is a tier
///   held below the cap by the drift, oldest items first.
fn cap_bt_tier(tx: &Transaction<'_>, tier: Tier, cap: u64, put: u64, added: Added) -> Result<u64> {
    let bound = put.saturating_add(MAX_PURGE_STEP as u64);
    let excess_of = |n: u64| n.saturating_sub(cap).min(bound);
    let mut n = tier.stored(tx)?;
    let counted = n > cap.saturating_add(put) || tier.recount_due(tx, added)?;
    if counted {
        n = tier.recount(tx)?;
    }
    let excess = excess_of(n);
    if excess == 0 {
        return Ok(0);
    }
    // One past the page: with an exact count and a cap of at least one,
    // the tier keeps an item past what it evicts.
    let mut ids = tier.oldest(tx, excess.saturating_add(1))?;
    let empties = ids.len() as u64 <= excess;
    ids.truncate(usize::try_from(excess).unwrap_or(usize::MAX));
    let reaches = empties
        || ids
            .last()
            .is_some_and(|&id| added.n > 0 && id >= added.first);
    if reaches && !counted {
        let excess = excess_of(tier.recount(tx)?);
        ids = if excess == 0 {
            Vec::new()
        } else {
            tier.oldest(tx, excess)?
        };
    }
    let mut gone = Vec::new();
    for &id in &ids {
        gone.extend(delete_item(tx, id, false)?);
    }
    crate::pair_use::forget(tx, &gone)?;
    Ok(ids.len() as u64)
}

/// `network`'s unverified items, from V16's `unverified_counts`, which
/// its triggers keep in step with every insert, delete and network
/// change. No row is no items; a negative count reads as 0. The caps
/// check the count against the rows before they trust it
/// ([`cap_network`], [`cap_bt_tier`]); this read, for
/// [`Store::unverified_count`], doesn't.
fn stored_count(conn: &Connection, network: Network) -> Result<u64> {
    Tier::Network(network).stored(conn)
}

fn check_state(key: &str, value: Option<&[u8]>) -> Result<()> {
    if key.is_empty() || key.len() > STATE_MAX_KEY {
        return Err(Error::Invalid("plugin state key"));
    }
    if value.is_some_and(|v| v.len() > STATE_MAX_VALUE) {
        return Err(Error::Invalid("plugin state value"));
    }
    Ok(())
}

/// `keep_bare`: a new key with no claims is stored as an item without
/// claims rather than refused ([`Store::keep_sighting`] only).
fn put_one(
    tx: &Transaction<'_>,
    item: &NewUnverified<'_>,
    blob: Option<&[u8]>,
    adult_mark: crate::AdultMark,
    keep_bare: bool,
) -> Result<Put> {
    let key = item.key;
    let bit = item.source.bit();
    // A usenet item is always private-source (§18.7), whatever the caller
    // says: its claims come from an account source.
    let private_source = item.private_source || item.network == Network::Usenet;
    // Only a swarm hash is looked up among holds and torrents: a usenet
    // key is neither, and is never treated as one.
    if item.network == Network::Bt
        && let Some(put) = put_bt_torrent(tx, item, blob, adult_mark)?
    {
        return Ok(put);
    }
    let existing: Option<(i64, i64, bool)> = tx
        .prepare_cached(
            "SELECT id, source_id, claims IS NULL FROM unverified_items
             WHERE network = ?1 AND key = ?2",
        )?
        .query_row(params![item.network as i64, key], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    // A public sighting clears the item's private mark; a private one
    // never sets it. The claims' mark follows whichever claims are kept.
    let keep_private = if private_source { PRIVATE } else { 0 };
    let claims_private = if private_source { CLAIMS_PRIVATE } else { 0 };
    match existing {
        Some((id, owner, bare)) => {
            let take = blob.is_some() && (bare || owner == i64::from(item.source.get()));
            tx.prepare_cached(
                "UPDATE unverified_items SET
                     sources = sources | ?2,
                     flags = (flags & ?3)
                         | CASE WHEN ?5 THEN ?8 ELSE flags & 2 END,
                     last_at = max(last_at, ?4),
                     source_id = CASE WHEN ?5 THEN ?6 ELSE source_id END,
                     claims = CASE WHEN ?5 THEN ?7 ELSE claims END
                 WHERE id = ?1",
            )?
            .execute(params![
                id,
                bit,
                keep_private,
                item.at,
                take,
                item.source.get(),
                blob,
                claims_private
            ])?;
            Ok(Put::Existing(id))
        }
        None => {
            if blob.is_none() && !keep_bare {
                return Ok(Put::Bare);
            }
            let id = crate::sources::next_id(tx)?;
            tx.prepare_cached(
                "INSERT INTO unverified_items
                     (id, network, key, source_id, sources, flags, claims, first_at, last_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
            )?
            .execute(params![
                id,
                item.network as i64,
                key,
                item.source.get(),
                bit,
                keep_private | if blob.is_some() { claims_private } else { 0 },
                blob,
                item.at
            ])?;
            Ok(Put::New(id))
        }
    }
}

/// A BitTorrent key's held and stored-torrent cases of [`put_one`]:
/// `None` when neither applies and the key goes to `unverified_items`.
fn put_bt_torrent(
    tx: &Transaction<'_>,
    item: &NewUnverified<'_>,
    blob: Option<&[u8]>,
    adult_mark: crate::AdultMark,
) -> Result<Option<Put>> {
    let swarm: [u8; 20] = item
        .key
        .try_into()
        .map_err(|_| Error::Invalid("key length"))?;
    if held(tx, &[swarm])? {
        return Ok(Some(Put::Held));
    }
    let Some(id) = crate::find_any(tx, std::iter::once(lodestar_metainfo::InfoHash(swarm)))? else {
        return Ok(None);
    };
    crate::add_sources(tx, id, item.source.bit() as u64)?;
    // An always-adult source's bit, in this transaction: marked for
    // the backfill, so the reclassification after it is retried if
    // it never commits (X-source-adult's crash window, SRC-13b).
    crate::mark_adult_found(tx, adult_mark, id)?;
    if !item.private_source {
        crate::make_public(tx, id)?;
    }
    if let Some(blob) = blob {
        write_claims(tx, id, item.source, blob, item.private_source, None)?;
    }
    Ok(Some(Put::Torrent(id)))
}

/// Writes a claims row, stamped `at` (Unix seconds), or with the store's
/// clock when `None`.
fn write_claims(
    conn: &Connection,
    torrent_id: i64,
    source: SourceId,
    blob: &[u8],
    private_source: bool,
    at: Option<i64>,
) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO torrent_claims (torrent_id, source_id, flags, data, stored_at)
         VALUES (?1, ?2, ?3, ?4, COALESCE(?5, unixepoch()))
         ON CONFLICT DO UPDATE SET flags = excluded.flags, data = excluded.data,
             stored_at = excluded.stored_at",
    )?
    .execute(params![
        torrent_id,
        source.get(),
        i64::from(private_source),
        blob,
        at
    ])?;
    Ok(())
}

/// Whether a deleted claims blob could have shaped its torrent's record or
/// index entry ([`Claims::shapes_the_record`](crate::claims::Claims::shapes_the_record)).
/// One that doesn't decode, or that makes this panic (a bug), counts:
/// re-deriving and reindexing is the safe side.
fn shaped_or_unreadable(data: &[u8]) -> bool {
    std::panic::catch_unwind(|| {
        #[cfg(test)]
        crate::tests::panic_where("shape");
        !matches!(crate::claims::decode(data), Ok(c) if !c.shapes_the_record())
    })
    .unwrap_or(true)
}

/// Deletes one claims row and marks its torrent for the backfill, and
/// logs it for the index when the row could have supplied a served answer
/// ([`shaped_or_unreadable`], X-purge-index-shapes). `Some(shaped)` when
/// there was one: the caller moves the classification generation once for
/// its transaction when any shaped (X-claims-refile-rearm). `None` when
/// there was none.
fn drop_one(conn: &Connection, torrent_id: i64, source: SourceId) -> Result<Option<bool>> {
    let lost: Option<Vec<u8>> = conn
        .prepare_cached(
            "DELETE FROM torrent_claims WHERE torrent_id = ?1 AND source_id = ?2 RETURNING data",
        )?
        .query_row(params![torrent_id, source.get()], |r| r.get(0))
        .optional()?;
    let Some(data) = lost else { return Ok(None) };
    conn.prepare_cached("UPDATE torrent_parsed SET parser_ver = 0 WHERE torrent_id = ?1")?
        .execute([torrent_id])?;
    let shaped = shaped_or_unreadable(&data);
    if shaped {
        conn.prepare_cached("INSERT INTO reindex_log (torrent_id) VALUES (?1)")?
            .execute([torrent_id])?;
    }
    Ok(Some(shaped))
}

/// A claims row as stored ([`Store::claim_blobs_after`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimsBlob {
    pub torrent_id: i64,
    pub source: SourceId,
    /// As [`claims::decode`](crate::claims::decode) reads it.
    pub data: Vec<u8>,
}

fn read_claims(r: &rusqlite::Row<'_>) -> rusqlite::Result<Result<StoredClaims>> {
    let (torrent_id, source, flags, data): (i64, i64, i64, Vec<u8>) =
        (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
    Ok(SourceId::from_sql(source).map(|source| StoredClaims {
        torrent_id,
        source,
        private_source: flags & 1 != 0,
        claims: claims::decode(&data).ok(),
    }))
}

/// Deletes an unverified item, journalling its key when `journal` (a
/// deletion, not a promotion).
fn delete_item(conn: &Connection, id: i64, journal: bool) -> Result<Option<[u8; 20]>> {
    if journal {
        conn.prepare_cached(
            "INSERT INTO snapshot_deletions (hash, at)
             SELECT key, unixepoch() FROM unverified_items WHERE id = ?1 AND network = 0
             ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at)",
        )?
        .execute([id])?;
    }
    let key: Option<Option<Vec<u8>>> = conn
        .prepare_cached(
            "DELETE FROM unverified_items WHERE id = ?1
             RETURNING CASE WHEN network = 0 THEN key END",
        )?
        .query_row([id], |r| r.get(0))
        .optional()?;
    Ok(key.flatten().and_then(|k| k.try_into().ok()))
}

fn torrent_hashes(conn: &Connection, id: i64) -> Result<Option<Vec<[u8; 20]>>> {
    let row: Option<(Vec<u8>, Option<Vec<u8>>)> = conn
        .prepare_cached("SELECT info_hash, info_hash_v2 FROM torrents WHERE id = ?1")?
        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let Some((h, v2)) = row else { return Ok(None) };
    let mut out = vec![<[u8; 20]>::try_from(h).map_err(|_| Error::Corrupt("hash length"))?];
    if let Some(v2) = v2 {
        let t: [u8; 20] = v2
            .get(..20)
            .and_then(|t| t.try_into().ok())
            .ok_or(Error::Corrupt("v2 hash length"))?;
        if t != out[0] {
            out.push(t);
        }
    }
    Ok(Some(out))
}

/// Whether any of the hashes, or a hash paired with one of them, is
/// tombstoned, in the floor or quarantined ([`crate::pairs::held_hashes`]).
fn held(conn: &Connection, hashes: &[[u8; 20]]) -> Result<bool> {
    Ok(crate::pairs::held_hashes(conn, hashes)?.is_some())
}

impl fmt::Display for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::StoreConfig;

    const T: i64 = 1_700_000_000;

    fn claims() -> Claims {
        Claims {
            name: Some("x".into()),
            ..Claims::default()
        }
    }

    fn usenet<'a>(k: &'a UsenetKey, source: SourceId, c: &'a Claims, at: i64) -> NewUnverified<'a> {
        NewUnverified {
            network: Network::Usenet,
            key: k.as_bytes(),
            source,
            private_source: false,
            claims: Some(c),
            at,
        }
    }

    fn ids(store: &Store) -> Vec<i64> {
        let mut stmt = store
            .conn
            .prepare("SELECT id FROM unverified_items WHERE network = 4 ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// A page of claims as stored ends by what they unpack to, however
    /// small they are stored.
    #[test]
    fn a_page_of_blobs_is_bounded_by_what_they_unpack_to() {
        let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
        s.register_source("dht", "1", T).unwrap();
        let big = Claims {
            name: Some("x".into()),
            files: (0..100)
                .map(|_| crate::claims::ClaimedFile {
                    path: "a".repeat(4_000),
                    size: Some(1),
                })
                .collect(),
            ..Claims::default()
        };
        let source = SourceId::new(0).unwrap();
        for id in 1..=50_i64 {
            let mut hash = [0u8; 20];
            hash[0] = id as u8;
            s.conn
                .execute(
                    "INSERT INTO torrents (id, info_hash, name, size, piece_len, piece_count,
                         file_count, info_size, flags, discovered_at, metadata_at, last_seen_at)
                     VALUES (?1, ?2, 'x', 1, 1, 1, 1, 1, 0, 0, 0, 0)",
                    params![id, &hash[..]],
                )
                .unwrap();
            assert!(s.put_claims(id, source, &big, false).unwrap());
        }
        let page = s.claim_blobs_after((0, source), MAX_PAGE).unwrap();
        let stored: usize = page.iter().map(|b| b.data.len()).sum();
        assert!(stored < PAGE_BYTES / 10, "the control: {stored}");
        assert!((20..=21).contains(&page.len()), "{}", page.len());
        let rest = s.claim_blobs_after((page.len() as i64, source), MAX_PAGE);
        assert_eq!(rest.unwrap()[0].torrent_id, page.len() as i64 + 1);
    }

    /// Claims that won't read go with their text, the torrent is derived
    /// and indexed again without them, and one whose own row won't read is
    /// put aside, not served until it's judged by its own details.
    #[test]
    fn unreadable_claims_go_and_their_torrent_is_judged_again() {
        let marker = "unreadable-claim-marker-7c1e";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        for (source, left) in [(Some(1), 1), (None, 0)] {
            let _ = std::fs::remove_file(&path);
            // Uncompressed text: found on disk as it's written.
            let config = StoreConfig {
                compression_level: 0,
                ..StoreConfig::default()
            };
            let mut s = Store::open(&path, config).unwrap();
            for name in ["dht", "a", "b"] {
                s.register_source(name, "1", T).unwrap();
            }
            s.conn
                .execute_batch(
                    "INSERT INTO torrents (id, info_hash, name, size, piece_len, piece_count,
                         file_count, info_size, flags, discovered_at, metadata_at, last_seen_at)
                     VALUES (1, x'0101010101010101010101010101010101010101', 'x', 1, 1, 1, 1, 1,
                         0, 0, 0, 0);
                     INSERT INTO torrent_parsed (torrent_id, parser_ver, data)
                     VALUES (1, 4, x'aa');",
                )
                .unwrap();
            for id in [1, 2] {
                let c = Claims {
                    name: Some(if id == 1 { marker } else { "other" }.into()),
                    ..Claims::default()
                };
                assert!(
                    s.put_claims(1, SourceId::new(id).unwrap(), &c, false)
                        .unwrap()
                );
            }
            let on_disk = || {
                let mut all = std::fs::read(&path).unwrap();
                all.extend(std::fs::read(dir.path().join("t.db-wal")).unwrap_or_default());
                all.windows(marker.len()).any(|w| w == marker.as_bytes())
            };
            assert!(on_disk(), "the control");
            let generation = s.class_gen().unwrap();
            s.drop_unreadable_claims(1, source).unwrap();
            let n = |sql: &str| -> i64 { s.conn.query_row(sql, [], |r| r.get(0)).unwrap() };
            assert_eq!(n("SELECT count(*) FROM torrent_claims"), left);
            assert_eq!(n("SELECT parser_ver FROM torrent_parsed"), 0);
            assert!(n("SELECT count(*) FROM reindex_log WHERE torrent_id = 1") > 0);
            assert_ne!(s.class_gen().unwrap(), generation);
            assert!(!on_disk(), "{source:?}");
            assert_eq!(s.torrent(1).unwrap().is_some(), source.is_some());
            assert_eq!(s.list_pending_count().unwrap(), i64::from(source.is_none()));
            drop(s);
        }
    }

    #[test]
    fn networks_decode_and_name_themselves() {
        assert_eq!(Network::from_sql(0).unwrap(), Network::Bt);
        assert_eq!(Network::from_sql(4).unwrap(), Network::Usenet);
        for v in [-1, 1, 2, 3, 5, 15, 16, i64::MAX] {
            assert!(matches!(
                Network::from_sql(v),
                Err(Error::Corrupt("unknown network"))
            ));
        }
        // As search's `network:` values (`lodestar_search::query::Network`).
        assert_eq!(Network::Bt.as_str(), "bt");
        assert_eq!(Network::Usenet.as_str(), "usenet");
        assert_eq!(Network::Usenet as i64, 4);
    }

    #[test]
    fn the_key_preimage_is_as_documented() {
        let mut h = Sha256::new();
        h.update(b"lodestar.usenet.v1\0\0\0\x017\0\0\0\x03abc");
        let want: [u8; 32] = h.finalize().into();
        assert_eq!(UsenetKey::new("7", "abc").unwrap().as_bytes(), &want);
    }

    #[test]
    fn the_cap_evicts_the_oldest_first() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let bt_source = store.register_source("dht", "1", T).unwrap();
        let src = store.register_source("prowlarr", "1", T).unwrap();
        let c = claims();
        let keys: Vec<UsenetKey> = (0..8)
            .map(|n| UsenetKey::new("1", &format!("g{n}")).unwrap())
            .collect();
        // A Bt item in between counts for nothing and is never evicted.
        let bt = [5u8; 20];
        let first: Vec<i64> = store
            .put_unverified_capped(
                &[
                    usenet(&keys[0], src, &c, T),
                    usenet(&keys[1], src, &c, T),
                    NewUnverified {
                        network: Network::Bt,
                        key: &bt,
                        source: bt_source,
                        private_source: false,
                        claims: Some(&c),
                        at: T,
                    },
                    usenet(&keys[2], src, &c, T),
                ],
                3,
            )
            .unwrap()
            .into_iter()
            .filter_map(|p| match p {
                Put::New(id) => Some(id),
                _ => None,
            })
            .collect();
        assert_eq!(ids(&store).len(), 3);
        // Two more: the two oldest go, in the same call.
        store
            .put_unverified_capped(
                &[
                    usenet(&keys[3], src, &c, T + 1),
                    usenet(&keys[4], src, &c, T + 1),
                ],
                3,
            )
            .unwrap();
        let kept = ids(&store);
        assert_eq!(kept.len(), 3);
        assert!(!kept.contains(&first[0]) && !kept.contains(&first[1]));
        assert!(kept.contains(&first[3]), "the third usenet item stays");
        assert!(store.unverified(Network::Bt, &bt).unwrap().is_some());
        // Seeing a kept item again adds nothing, so evicts nothing.
        store
            .put_unverified_capped(&[usenet(&keys[2], src, &c, T + 2)], 3)
            .unwrap();
        assert_eq!(ids(&store), kept);
        // A cap lowered under the stored count converges, at most a step
        // per call.
        store
            .put_unverified_capped(&[usenet(&keys[5], src, &c, T + 3)], 1)
            .unwrap();
        assert_eq!(ids(&store).len(), 1);
        assert!(
            store
                .unverified(Network::Usenet, keys[5].as_bytes())
                .unwrap()
                .is_some(),
            "the newest is kept"
        );
    }

    /// A recorded sighting keeps its source within its source's cap, and
    /// at the network's cap takes the place of its source's own oldest
    /// item: another source's items stay.
    #[test]
    fn a_recorded_sighting_evicts_only_its_own_sources_items() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let marked = store.register_source("marked", "1", T).unwrap();
        let other = store.register_source("other", "1", T).unwrap();
        let second = store.register_source("second", "1", T).unwrap();
        store.set_adult_mark(crate::AdultMark {
            sources: (marked.bit() | second.bit()) as u64,
            content_type: 11,
        });
        let caps = Caps {
            usenet: USENET_CAP,
            bt: 3,
            bt_source: 2,
        };
        let key = |b: u8| [b; 20];
        // Each evicted item's pair goes with it.
        for b in 1..=4 {
            crate::pairs::record(&store.conn, &[key(b), key(b + 0x40)]).unwrap();
        }
        let paired = |store: &Store| -> Vec<u8> {
            (1..=4)
                .filter(|b| !store.swarm_partners(&[key(*b)]).unwrap().is_empty())
                .collect()
        };
        let keep = |store: &mut Store, b: u8, s: SourceId| {
            store
                .keep_sighting_with(&key(b), s, false, T, caps)
                .unwrap()
        };
        let has = |store: &Store, b: u8| store.unverified(Network::Bt, &key(b)).unwrap().is_some();
        // The source's cap: its oldest goes.
        for b in 1..=3 {
            assert!(matches!(keep(&mut store, b, marked), Put::New(_)));
        }
        assert!(!has(&store, 1) && has(&store, 2) && has(&store, 3));
        assert_eq!(paired(&store), [2, 3, 4]);
        // Another source's item brings the network to its cap.
        let c = claims();
        store
            .put_unverified(&[NewUnverified {
                network: Network::Bt,
                key: &key(9),
                source: other,
                private_source: false,
                claims: Some(&c),
                at: T,
            }])
            .unwrap();
        assert_eq!(stored_count(&store.conn, Network::Bt).unwrap(), 3);
        // At the cap: a new key replaces the source's own oldest.
        assert!(matches!(keep(&mut store, 4, marked), Put::New(_)));
        assert!(!has(&store, 2) && has(&store, 3) && has(&store, 4) && has(&store, 9));
        assert_eq!(paired(&store), [3, 4]);
        assert_eq!(stored_count(&store.conn, Network::Bt).unwrap(), 3);
        // A key seen again at the cap gains the source.
        assert!(matches!(keep(&mut store, 9, second), Put::Existing(_)));
        let item = store.unverified(Network::Bt, &key(9)).unwrap().unwrap();
        assert_ne!(item.sources & second.bit() as u64, 0);
        // A source with no item of its own to give up: nothing.
        assert!(matches!(keep(&mut store, 5, second), Put::Bare));
        assert!(!has(&store, 5) && has(&store, 9));
        assert_eq!(stored_count(&store.conn, Network::Bt).unwrap(), 3);
    }

    #[test]
    fn the_cap_step_is_bounded() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let src = store.register_source("prowlarr", "1", T).unwrap();
        let c = claims();
        let keys: Vec<UsenetKey> = (0..MAX_PURGE_STEP + 10)
            .map(|n| UsenetKey::new("1", &format!("g{n}")).unwrap())
            .collect();
        for chunk in keys.chunks(MAX_USENET_BATCH) {
            let items: Vec<_> = chunk.iter().map(|k| usenet(k, src, &c, T)).collect();
            store.put_unverified_capped(&items, u64::MAX).unwrap();
        }
        let tx = begin_write(&mut store.conn).unwrap();
        assert_eq!(
            cap_network(&tx, Network::Usenet, 0, Added::default()).unwrap(),
            MAX_PURGE_STEP
        );
        assert_eq!(
            cap_network(&tx, Network::Usenet, 0, Added::default()).unwrap(),
            10
        );
        assert_eq!(
            cap_network(&tx, Network::Usenet, 0, Added::default()).unwrap(),
            0
        );
    }

    /// Sets the kept usenet count as a write the triggers missed would
    /// leave it: `Some(n)` for `n`, `None` for no row.
    fn force_count(store: &Store, n: Option<i64>) {
        store
            .conn
            .execute("DELETE FROM unverified_counts WHERE network = 4", [])
            .unwrap();
        if let Some(n) = n {
            store
                .conn
                .execute(
                    "INSERT INTO unverified_counts (network, n) VALUES (4, ?1)",
                    [n],
                )
                .unwrap();
        }
    }

    fn kept(store: &Store) -> Option<i64> {
        store
            .conn
            .query_row(
                "SELECT n FROM unverified_counts WHERE network = 4",
                [],
                |r| r.get(0),
            )
            .optional()
            .unwrap()
    }

    /// Moves the store's id sequence to the next multiple of
    /// [`RECOUNT_EVERY`], so the next new item's id is on the mark.
    fn jump_to_a_recount_mark(store: &Store) {
        store
            .conn
            .execute(
                "UPDATE id_seq SET next = (next / ?1 + 1) * ?1",
                [RECOUNT_EVERY],
            )
            .unwrap();
    }

    /// A count that drifted over the cap is recounted before the write
    /// that would trust it evicts anything: the tier keeps every item, and
    /// the count is its rows again (X-unverified-count-heal).
    #[test]
    fn a_count_forced_over_the_cap_heals_before_it_evicts() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let src = store.register_source("prowlarr", "1", T).unwrap();
        let c = claims();
        let keys: Vec<UsenetKey> = (0..7)
            .map(|n| UsenetKey::new("1", &format!("g{n}")).unwrap())
            .collect();
        let items: Vec<_> = keys[..3].iter().map(|k| usenet(k, src, &c, T)).collect();
        store.put_unverified_capped(&items, 5).unwrap();
        let before = ids(&store);
        for forced in [6, 7, 100, i64::MAX / 2] {
            force_count(&store, Some(forced));
            // Seen again: nothing added, so nothing evicts and nothing
            // recounts.
            store
                .put_unverified_capped(&[usenet(&keys[0], src, &c, T)], 5)
                .unwrap();
            assert_eq!(ids(&store), before);
            assert_eq!(kept(&store), Some(forced));
        }
        // The next write that adds an item: without the recount it would
        // have evicted the whole tier, its own item included.
        let put = store
            .put_unverified_capped(&[usenet(&keys[3], src, &c, T)], 5)
            .unwrap();
        let Put::New(new) = put[0] else {
            panic!("{put:?}")
        };
        let mut want = before.clone();
        want.push(new);
        assert_eq!(ids(&store), want);
        assert_eq!(kept(&store), Some(4));
        // At the cap again, the count is exact: the next item evicts
        // exactly the oldest.
        store
            .put_unverified_capped(&[usenet(&keys[4], src, &c, T)], 5)
            .unwrap();
        store
            .put_unverified_capped(&[usenet(&keys[5], src, &c, T)], 5)
            .unwrap();
        assert_eq!(ids(&store).len(), 5);
        assert_eq!(ids(&store)[0], want[1]);
        assert_eq!(kept(&store), Some(5));
        // A full tier, the count over the cap by less than the tier: the
        // eviction wouldn't reach the write's own item, but trusted it
        // would take two more of the oldest.
        force_count(&store, Some(7));
        let full = ids(&store);
        store
            .put_unverified_capped(&[usenet(&keys[6], src, &c, T)], 5)
            .unwrap();
        let now = ids(&store);
        assert_eq!(now.len(), 5);
        assert_eq!(now[..4], full[1..]);
        assert_eq!(kept(&store), Some(5));
    }

    /// A drift that doesn't put the count over the cap (high or low, a
    /// negative count, a missing row) heals on the write whose new items
    /// pass a multiple of [`RECOUNT_EVERY`]; until then it's left as it is,
    /// so a write at an exact cap never counts (X-unverified-count-heal).
    #[test]
    fn a_drift_under_the_cap_heals_at_the_next_recount_mark() {
        // The forced count, and the kept count and tier the write that
        // passes no mark leaves: a high count evicts below the cap, a low
        // one lets the tier grow, and neither is corrected yet.
        for (forced, kept_after, tier_after) in [
            (Some(4), 5, 3),
            (Some(5), 5, 2),
            (Some(0), 1, 3),
            (Some(-3), -2, 3),
            (None, 1, 3),
        ] {
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let src = store.register_source("prowlarr", "1", T).unwrap();
            let c = claims();
            let keys: Vec<UsenetKey> = (0..8)
                .map(|n| UsenetKey::new("1", &format!("g{n}")).unwrap())
                .collect();
            let items: Vec<_> = keys[..2].iter().map(|k| usenet(k, src, &c, T)).collect();
            store.put_unverified_capped(&items, 5).unwrap();
            force_count(&store, forced);
            // No mark passed: the drift stays (a low count lets the tier
            // past the cap; a high one evicts below it).
            store
                .put_unverified_capped(&[usenet(&keys[2], src, &c, T)], 5)
                .unwrap();
            assert_eq!(kept(&store), Some(kept_after), "{forced:?}");
            let tier = ids(&store).len();
            assert_eq!(tier, tier_after, "{forced:?}");
            // The next new item passes a mark: the count is the rows, and
            // the cap holds exactly.
            jump_to_a_recount_mark(&store);
            store
                .put_unverified_capped(&[usenet(&keys[3], src, &c, T)], 5)
                .unwrap();
            assert_eq!(kept(&store), Some(ids(&store).len() as i64), "{forced:?}");
            assert_eq!(ids(&store).len(), (tier + 1).min(5), "{forced:?}");
        }
    }

    /// A count too high that still reads at or under the cap is recounted
    /// before its eviction would reach the write's own new items, or run
    /// out of items: a small tier is never emptied while it waits for a
    /// mark (X-unverified-count-heal).
    #[test]
    fn a_drift_never_evicts_the_writes_own_items() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let src = store.register_source("prowlarr", "1", T).unwrap();
        let c = claims();
        let keys: Vec<UsenetKey> = (0..4)
            .map(|n| UsenetKey::new("1", &format!("g{n}")).unwrap())
            .collect();
        store
            .put_unverified_capped(&[usenet(&keys[0], src, &c, T)], 5)
            .unwrap();
        force_count(&store, Some(5));
        // Trusted, the count says 8 after the write: three to evict, the
        // old item and two of the three new ones.
        let items: Vec<_> = keys[1..].iter().map(|k| usenet(k, src, &c, T)).collect();
        store.put_unverified_capped(&items, 5).unwrap();
        assert_eq!(ids(&store).len(), 4);
        assert_eq!(kept(&store), Some(4));
    }

    /// A network that held nothing recounts on its first new items: a
    /// stale count with no rows behind it can't evict them.
    #[test]
    fn a_stale_count_on_an_empty_tier_heals_on_the_first_write() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let src = store.register_source("prowlarr", "1", T).unwrap();
        let c = claims();
        let keys: Vec<UsenetKey> = (0..2)
            .map(|n| UsenetKey::new("1", &format!("g{n}")).unwrap())
            .collect();
        force_count(&store, Some(5));
        let items: Vec<_> = keys.iter().map(|k| usenet(k, src, &c, T)).collect();
        store.put_unverified_capped(&items, 5).unwrap();
        assert_eq!(ids(&store).len(), 2);
        assert_eq!(kept(&store), Some(2));
    }

    /// A recount of an exact count writes nothing, and one with no rows
    /// and no count row adds none.
    #[test]
    fn a_recount_leaves_a_correct_count_untouched() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let src = store.register_source("prowlarr", "1", T).unwrap();
        let c = claims();
        {
            let tx = begin_write(&mut store.conn).unwrap();
            let changes = tx.total_changes();
            assert_eq!(Tier::Network(Network::Usenet).recount(&tx).unwrap(), 0);
            assert_eq!(tx.total_changes(), changes);
        }
        assert_eq!(kept(&store), None);
        let keys: Vec<UsenetKey> = (0..3)
            .map(|n| UsenetKey::new("1", &format!("g{n}")).unwrap())
            .collect();
        let items: Vec<_> = keys.iter().map(|k| usenet(k, src, &c, T)).collect();
        store.put_unverified_capped(&items, 5).unwrap();
        let tx = begin_write(&mut store.conn).unwrap();
        let changes = tx.total_changes();
        assert_eq!(Tier::Network(Network::Usenet).recount(&tx).unwrap(), 3);
        assert_eq!(tx.total_changes(), changes, "nothing written");
        tx.execute("UPDATE unverified_counts SET n = 9 WHERE network = 4", [])
            .unwrap();
        assert_eq!(Tier::Network(Network::Usenet).recount(&tx).unwrap(), 3);
        let n: i64 = tx
            .query_row(
                "SELECT n FROM unverified_counts WHERE network = 4",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 3);
    }

    /// The recount reads only the network's index entries, the check for a
    /// recount mark is one seek, and the check of what an eviction would
    /// reach walks the entries the eviction reads (X-unverified-count-heal).
    #[test]
    fn the_recount_and_its_check_use_an_index() {
        let store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let plan = |sql: &str| -> Vec<String> {
            let mut stmt = store
                .conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap();
            let ones = vec![1i64; stmt.parameter_count()];
            stmt.query_map(rusqlite::params_from_iter(ones), |r| r.get(3))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        let count = plan(COUNT_NETWORK);
        assert!(
            count.len() == 1
                && count[0].starts_with("SEARCH unverified_items USING COVERING INDEX")
                && count[0].ends_with("(network=?)"),
            "{count:?}"
        );
        let evict_last = plan(EVICT_LAST);
        assert!(
            evict_last.len() == 1
                && evict_last[0].starts_with(
                    "SEARCH unverified_items USING COVERING INDEX unverified_items_network (network=?)"
                ),
            "{evict_last:?}"
        );
        let last = plan(LAST_BEFORE);
        assert_eq!(
            last,
            [
                "SEARCH unverified_items USING COVERING INDEX unverified_items_network (network=? AND id<?)"
            ],
        );
    }

    /// The recount's cost on a usenet tier at the cap, and what it adds to
    /// a write at the cap, in memory and on a file (X-unverified-count-heal).
    /// Run with `--release --ignored --nocapture`; the decisions file has
    /// the numbers.
    #[test]
    #[ignore = "measurement: builds a 1M-item tier"]
    fn recount_cost_at_the_cap() {
        use std::time::Instant;
        let dir = tempfile::tempdir().unwrap();
        for file in [false, true] {
            let mut store = if file {
                Store::open(dir.path().join("s.db"), StoreConfig::default()).unwrap()
            } else {
                Store::open_in_memory(StoreConfig::default()).unwrap()
            };
            let src = store.register_source("prowlarr", "1", T).unwrap();
            let fill = USENET_CAP as i64;
            store
                .conn
                .execute(
                    "WITH RECURSIVE i(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM i WHERE n < ?1)
                     INSERT INTO unverified_items
                         (id, network, key, source_id, sources, flags, first_at, last_at)
                     SELECT (SELECT next FROM id_seq) + n, 4, randomblob(32), ?2, 1 << ?2, 1,
                         ?3, ?3 FROM i",
                    params![fill, src.get(), T],
                )
                .unwrap();
            store
                .conn
                .execute("UPDATE id_seq SET next = next + ?1 + 1", [fill])
                .unwrap();
            let c = claims();
            let mut batch = 0u32;
            let mut write = |store: &mut Store, mark: bool| {
                if mark {
                    jump_to_a_recount_mark(store);
                }
                let keys: Vec<UsenetKey> = (0..256)
                    .map(|n| UsenetKey::new("1", &format!("b{batch}-{n}")).unwrap())
                    .collect();
                batch += 1;
                let items: Vec<_> = keys.iter().map(|k| usenet(k, src, &c, T)).collect();
                let t = Instant::now();
                store.put_unverified(&items).unwrap();
                t.elapsed()
            };
            // Warm the cache, as a running store's is.
            for _ in 0..4 {
                write(&mut store, false);
            }
            let mut recounts = Vec::new();
            for _ in 0..5 {
                let tx = begin_write(&mut store.conn).unwrap();
                let t = Instant::now();
                assert_eq!(
                    Tier::Network(Network::Usenet).recount(&tx).unwrap(),
                    USENET_CAP
                );
                recounts.push(t.elapsed());
            }
            let plain: Vec<_> = (0..9).map(|_| write(&mut store, false)).collect();
            let marked: Vec<_> = (0..5).map(|_| write(&mut store, true)).collect();
            assert_eq!(store.unverified_count(Network::Usenet).unwrap(), USENET_CAP);
            eprintln!(
                "file {file}: recount {recounts:?}; write of 256 at the cap {plain:?}; \
                 the same passing a mark {marked:?}"
            );
        }
    }

    /// A store upgraded from V13 to V14 through the real migration path
    /// (as a released v0.6 store is) takes usenet rows under its CHECKs,
    /// with no migration of UN-0's own.
    #[test]
    fn an_upgraded_v14_schema_accepts_usenet_rows() {
        let v14 = crate::schema::MIGRATIONS
            .iter()
            .position(|(v, _)| *v == 14)
            .unwrap();
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (
                 version INTEGER PRIMARY KEY, applied_at INTEGER NOT NULL) STRICT;",
        )
        .unwrap();
        for (v, sql) in &crate::schema::MIGRATIONS[..v14] {
            conn.execute_batch(sql).unwrap();
            conn.execute("INSERT INTO schema_migrations VALUES (?1, 0)", [v])
                .unwrap();
        }
        // V13 data: a registered source.
        conn.execute(
            "INSERT INTO sources (id, plugin, version, state, added_at) VALUES (1, 'p', '1', 0, 0)",
            [],
        )
        .unwrap();
        crate::schema::migrate(&mut conn, None).unwrap();
        let version: i64 = conn
            .query_row("SELECT max(version) FROM schema_migrations", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(version >= 14);
        let k = UsenetKey::new("1", "g").unwrap();
        let blob = claims::encode(&claims(), 3).unwrap();
        conn.execute(
            "INSERT INTO unverified_items (id, network, key, source_id, sources, flags, claims,
                 first_at, last_at) VALUES (8, ?1, ?2, 1, 2, 3, ?3, 0, 0)",
            params![Network::Usenet as i64, &k.as_bytes()[..], blob],
        )
        .unwrap();
        let item = conn
            .query_row(
                &format!("SELECT {ITEM_COLUMNS} FROM unverified_items"),
                [],
                read_item,
            )
            .unwrap()
            .into_item()
            .unwrap();
        assert_eq!(item.network, Network::Usenet);
        assert!(item.private_source);
        assert_eq!(item.claims, Some(claims()));
    }

    /// The cap's eviction and the tier purge read a network's lowest ids
    /// through V16's `unverified_items_network`, in order: no sort, no
    /// scan of the table. The count reads one row (X-unverified-cap-index).
    #[test]
    fn the_cap_and_the_purge_use_the_index() {
        let store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let plan = |sql: &str| -> Vec<String> {
            let mut stmt = store
                .conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap();
            let ones = vec![1i64; stmt.parameter_count()];
            stmt.query_map(rusqlite::params_from_iter(ones), |r| r.get(3))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        for sql in [EVICT_OLDEST, PURGE_PAGE] {
            let plan = plan(sql);
            assert!(
                plan.iter()
                    .any(|s| s.contains("COVERING INDEX unverified_items_network (network=?")),
                "{plan:?}"
            );
            assert!(
                plan.iter()
                    .all(|s| !s.contains("TEMP B-TREE") && !s.starts_with("SCAN unverified_items")),
                "{plan:?}"
            );
        }
        let plan = plan("SELECT n FROM unverified_counts WHERE network = ?1");
        assert!(
            plan.iter()
                .all(|s| s.starts_with("SEARCH unverified_counts")),
            "{plan:?}"
        );
    }

    fn bt<'a>(key: &'a [u8; 20], source: SourceId, c: &'a Claims, at: i64) -> NewUnverified<'a> {
        NewUnverified {
            network: Network::Bt,
            key,
            source,
            private_source: false,
            claims: Some(c),
            at,
        }
    }

    fn key(n: u32) -> [u8; 20] {
        let mut k = [0u8; 20];
        k[..4].copy_from_slice(&n.to_be_bytes());
        k
    }

    /// A source's BitTorrent ids, oldest first.
    fn bt_ids(store: &Store, source: SourceId) -> Vec<i64> {
        let mut stmt = store
            .conn
            .prepare(
                "SELECT id FROM unverified_items WHERE network = 0 AND source_id = ?1 ORDER BY id",
            )
            .unwrap();
        stmt.query_map([source.get()], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    fn held(store: &Store, k: &[u8; 20]) -> bool {
        store.unverified(Network::Bt, k).unwrap().is_some()
    }

    fn journalled(store: &Store, k: &[u8; 20]) -> bool {
        store
            .conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM snapshot_deletions WHERE hash = ?1)",
                [&k[..]],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// Kept per-source counts that differ from the rows, either way round.
    fn source_count_drift(store: &Store) -> i64 {
        store
            .conn
            .query_row(
                "SELECT (SELECT count(*) FROM unverified_source_counts c WHERE n != (
                             SELECT count(*) FROM unverified_items u
                             WHERE u.network = c.network AND u.source_id = c.source_id))
                      + (SELECT count(*) FROM (
                             SELECT network, source_id FROM unverified_items
                             GROUP BY network, source_id) g
                         WHERE NOT EXISTS (SELECT 1 FROM unverified_source_counts c
                             WHERE c.network = g.network AND c.source_id = g.source_id))",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn caps(bt: u64, bt_source: u64) -> Caps {
        Caps {
            usenet: USENET_CAP,
            bt,
            bt_source,
        }
    }

    /// Past its own cap, a source loses its oldest items, unjournalled, and
    /// no other source's; past the network's cap, the network loses its
    /// oldest, whoever's; a usenet item counts for neither.
    #[test]
    fn the_bt_caps_evict_the_oldest_first() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let a = store.register_source("feed", "1", T).unwrap();
        let b = store.register_source("rss", "1", T).unwrap();
        let p = store.register_source("prowlarr", "1", T).unwrap();
        let c = claims();
        let keys: Vec<[u8; 20]> = (0..20).map(key).collect();
        let g = UsenetKey::new("1", "g").unwrap();
        // b first, so it holds the network's oldest.
        let (_, e) = store
            .put_unverified_with(&[bt(&keys[0], b, &c, T), usenet(&g, p, &c, T)], caps(5, 3))
            .unwrap();
        assert_eq!(e, Evicted::default());
        let items: Vec<_> = (1..5).map(|n| bt(&keys[n], a, &c, T)).collect();
        let (_, e) = store.put_unverified_with(&items, caps(5, 3)).unwrap();
        assert_eq!(e.cap_source, 1);
        assert_eq!(e.cap_total, 0);
        assert_eq!(bt_ids(&store, a).len(), 3);
        assert!(!held(&store, &keys[1]), "a's oldest went");
        assert!(held(&store, &keys[0]));
        assert!(!journalled(&store, &keys[1]));
        assert_eq!(bt_ids(&store, b).len(), 1);
        // Two more of b's: six in all, one past the network's cap. The
        // network's oldest is b's first.
        let items: Vec<_> = (5..7).map(|n| bt(&keys[n], b, &c, T)).collect();
        let (_, e) = store.put_unverified_with(&items, caps(5, 3)).unwrap();
        assert_eq!(
            e,
            Evicted {
                cap_source: 0,
                cap_total: 1,
                aged: 0
            }
        );
        assert!(!held(&store, &keys[0]));
        assert!(!journalled(&store, &keys[0]));
        assert_eq!(store.unverified_count(Network::Bt).unwrap(), 5);
        assert_eq!(store.unverified_count(Network::Usenet).unwrap(), 1);
        assert_eq!(
            store.unverified_source_counts(Network::Bt).unwrap(),
            vec![(a, 3), (b, 2)]
        );
        assert_eq!(
            store.unverified_source_counts(Network::Usenet).unwrap(),
            vec![(p, 1)]
        );
        // Seen again, nothing new: the source's cap runs, the network's
        // doesn't.
        let (_, e) = store
            .put_unverified_with(&[bt(&keys[6], b, &c, T)], caps(1, 1))
            .unwrap();
        assert_eq!(
            e,
            Evicted {
                cap_source: 1,
                cap_total: 0,
                aged: 0
            }
        );
        assert_eq!(bt_ids(&store, b).len(), 1);
        assert_eq!(store.unverified_count(Network::Bt).unwrap(), 4);
        assert_eq!(source_count_drift(&store), 0);
    }

    /// A source adding more than one eviction step a write, or a store
    /// already past a cap, ends at or under it.
    #[test]
    fn the_bt_caps_hold_however_fast_a_source_adds() {
        let step = MAX_PURGE_STEP as u32;
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let a = store.register_source("feed", "1", T).unwrap();
        let c = claims();
        // Per source: at the cap, then one write of more than a step.
        let keys: Vec<[u8; 20]> = (0..2 * step + 200).map(key).collect();
        let items: Vec<_> = keys[..10].iter().map(|k| bt(k, a, &c, T)).collect();
        store
            .put_unverified_with(&items, caps(u64::MAX, 10))
            .unwrap();
        let items: Vec<_> = keys[10..(step as usize + 110)]
            .iter()
            .map(|k| bt(k, a, &c, T))
            .collect();
        let (_, e) = store
            .put_unverified_with(&items, caps(u64::MAX, 10))
            .unwrap();
        assert_eq!(e.cap_source, u64::from(step) + 100);
        assert_eq!(bt_ids(&store, a).len(), 10);
        // Per network, the same way.
        let items: Vec<_> = keys[(step as usize + 110)..]
            .iter()
            .map(|k| bt(k, a, &c, T))
            .collect();
        let (_, e) = store
            .put_unverified_with(&items, caps(10, u64::MAX))
            .unwrap();
        assert_eq!(e.cap_total, u64::from(step) + 90);
        assert_eq!(store.unverified_count(Network::Bt).unwrap(), 10);

        // Already past the cap: each write takes it a step closer.
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let a = store.register_source("feed", "1", T).unwrap();
        let items: Vec<_> = keys[..(2 * step as usize + 100)]
            .iter()
            .map(|k| bt(k, a, &c, T))
            .collect();
        store
            .put_unverified_with(&items, caps(u64::MAX, u64::MAX))
            .unwrap();
        let more: Vec<[u8; 20]> = (0..3).map(|n| key(10_000_000 + n)).collect();
        for k in &more {
            store
                .put_unverified_with(&[bt(k, a, &c, T)], caps(u64::MAX, 50))
                .unwrap();
        }
        assert_eq!(bt_ids(&store, a).len(), 50);
        assert_eq!(source_count_drift(&store), 0);

        // The same for the network's cap.
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let a = store.register_source("feed", "1", T).unwrap();
        let items: Vec<_> = keys[..(2 * step as usize + 100)]
            .iter()
            .map(|k| bt(k, a, &c, T))
            .collect();
        store
            .put_unverified_with(&items, caps(u64::MAX, u64::MAX))
            .unwrap();
        for k in &more {
            store
                .put_unverified_with(&[bt(k, a, &c, T)], caps(50, u64::MAX))
                .unwrap();
        }
        assert_eq!(store.unverified_count(Network::Bt).unwrap(), 50);
        assert_eq!(source_count_drift(&store), 0);
    }

    /// A source a purge hands items past its cap is trimmed back to it by
    /// its next write, even one of a key it already holds.
    #[test]
    fn a_source_handed_items_past_its_cap_is_trimmed_by_its_next_write() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let a = store.register_source("feed", "1", T).unwrap();
        let b = store.register_source("rss", "1", T).unwrap();
        let c = claims();
        let keys: Vec<[u8; 20]> = (0..6).map(key).collect();
        let items: Vec<_> = keys[..3].iter().map(|k| bt(k, b, &c, T)).collect();
        store
            .put_unverified_with(&items, caps(u64::MAX, 3))
            .unwrap();
        let items: Vec<_> = keys[3..].iter().map(|k| bt(k, a, &c, T)).collect();
        store
            .put_unverified_with(&items, caps(u64::MAX, 3))
            .unwrap();
        // b sees a's keys too, with no claims of its own: they stay a's.
        let bare: Vec<_> = keys[3..]
            .iter()
            .map(|k| NewUnverified {
                claims: None,
                ..bt(k, b, &c, T)
            })
            .collect();
        store.put_unverified_with(&bare, caps(u64::MAX, 3)).unwrap();
        store
            .set_source_state(a, crate::sources::SourceState::Disabled)
            .unwrap();
        let mut cursor = PurgeCursor::START;
        while let Some(next) = store.purge_source(a, cursor, 16).unwrap().next {
            cursor = next;
        }
        assert_eq!(bt_ids(&store, b).len(), 6, "handed a's three");
        let (_, e) = store
            .put_unverified_with(&[bt(&keys[5], b, &c, T + 1)], caps(u64::MAX, 3))
            .unwrap();
        assert_eq!(e.cap_source, 3);
        assert_eq!(bt_ids(&store, b).len(), 3);
        assert_eq!(source_count_drift(&store), 0);
    }

    /// A purge's step out of time takes a few claims, or one torrent, and
    /// the next goes on from there: a purge in such steps leaves what one
    /// in whole steps does.
    #[test]
    fn a_purge_step_out_of_time_goes_on_in_the_next() {
        let n = PURGE_CLAIMS as i64 * 2 + 3;
        let mut left = Vec::new();
        for time in [Duration::MAX, Duration::ZERO] {
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            store.register_source("dht", "1", T).unwrap();
            let a = store.register_source("feed", "1", T).unwrap();
            let b = store.register_source("rss", "1", T).unwrap();
            for id in 1..=n {
                // Every third is only this source's.
                let sources = a.bit() | if id % 3 == 0 { 0 } else { b.bit() };
                store
                    .conn
                    .execute(
                        "INSERT INTO torrents (id, info_hash, name, size, piece_len, piece_count,
                             file_count, info_size, flags, discovered_at, metadata_at,
                             last_seen_at, sources)
                         VALUES (?1, ?2, 'x', 1, 1, 1, 1, 1, 0, 0, 0, 0, ?3)",
                        params![id, key(id as u32), sources],
                    )
                    .unwrap();
                for from in [a, b] {
                    store.put_claims(id, from, &claims(), false).unwrap();
                }
            }
            store
                .set_source_state(a, crate::sources::SourceState::Disabled)
                .unwrap();
            let (mut cursor, mut claims, mut torrents) = (Some(PurgeCursor::START), vec![], vec![]);
            while let Some(from) = cursor {
                let step = store.purge_source_within(a, from, 4096, time).unwrap();
                cursor = step.next;
                match from.stage {
                    Stage::Claims => claims.push(step.claims_deleted as i64),
                    Stage::Torrents => {
                        torrents.push((step.torrents_deleted.len() + step.torrents_kept) as i64)
                    }
                    _ => {}
                }
            }
            assert_eq!(claims.iter().sum::<i64>(), n);
            assert_eq!(torrents.iter().sum::<i64>(), n);
            if time.is_zero() {
                assert_eq!(claims, [8, 8, 3]);
                assert!(torrents.iter().all(|t| *t == 1), "{torrents:?}");
            } else {
                assert_eq!((claims.len(), torrents.len()), (1, 1));
            }
            let rows: Vec<(i64, i64)> = store
                .conn
                .prepare(
                    "SELECT t.id, t.sources FROM torrents t JOIN torrent_claims c
                     ON c.torrent_id = t.id ORDER BY t.id",
                )
                .unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            left.push(rows);
        }
        assert_eq!(left[0].len() as i64, n - n / 3);
        assert_eq!(left[0], left[1]);
    }

    /// Items a source last reported more than `BT_MAX_AGE` ago go, least
    /// recently reported first, a bounded step at a time, unjournalled; a
    /// usenet item never ages out here.
    #[test]
    fn old_bt_items_age_out_oldest_first() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let a = store.register_source("feed", "1", T).unwrap();
        let p = store.register_source("prowlarr", "1", T).unwrap();
        let c = claims();
        let keys: Vec<[u8; 20]> = (0..4).map(key).collect();
        let g = UsenetKey::new("1", "g").unwrap();
        // Found in this order; the first reported again later, so the
        // oldest id is not the least recently reported.
        store
            .put_unverified(&[
                bt(&keys[0], a, &c, T),
                bt(&keys[1], a, &c, T + 1),
                bt(&keys[2], a, &c, T + 10),
                bt(&keys[3], a, &c, T + BT_MAX_AGE),
                usenet(&g, p, &c, T),
            ])
            .unwrap();
        store.put_unverified(&[bt(&keys[0], a, &c, T + 2)]).unwrap();
        let now = T + BT_MAX_AGE + 3;
        assert_eq!(store.age_out_unverified(now, 1).unwrap(), 1);
        assert!(!held(&store, &keys[1]), "least recently reported first");
        assert!(held(&store, &keys[0]));
        assert_eq!(store.age_out_unverified(now, 10).unwrap(), 1);
        assert!(!held(&store, &keys[0]));
        assert_eq!(store.age_out_unverified(now, 10).unwrap(), 0);
        assert_eq!(store.unverified_count(Network::Bt).unwrap(), 2);
        assert_eq!(store.unverified_count(Network::Usenet).unwrap(), 1);
        assert_eq!(store.age_out_unverified(now + 8, 10).unwrap(), 1);
        assert!(!held(&store, &keys[2]));
        assert!(
            keys.iter().all(|k| !journalled(&store, k)),
            "an age-out isn't journalled"
        );
        // A content-safety delete of an unverified item still is.
        store.put_unverified(&[bt(&keys[1], a, &c, now)]).unwrap();
        store
            .conn
            .execute(
                "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'CS-2', 0)",
                [&keys[1][..]],
            )
            .unwrap();
        assert!(!held(&store, &keys[1]));
        assert!(journalled(&store, &keys[1]));
        assert_eq!(source_count_drift(&store), 0);
    }

    /// The caps and the age-out read through their indexes, with no scan
    /// of the tier and no sort.
    #[test]
    fn the_bt_caps_and_age_out_use_their_indexes() {
        let store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let plan = |sql: &str| -> Vec<String> {
            let mut stmt = store
                .conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap();
            let n = stmt.parameter_count();
            let args = rusqlite::params_from_iter(std::iter::repeat_n(0i64, n));
            stmt.query_map(args, |r| r.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        for (sql, index) in [
            (EVICT_SOURCE_OLDEST, "unverified_items_source"),
            (EVICT_NETWORK_OLDEST, "unverified_items_network"),
            (AGED_DUE, "unverified_items_last"),
            (AGED_PAGE, "unverified_items_last"),
        ] {
            let plan = plan(sql);
            assert!(
                plan.iter().any(|s| s.contains(index))
                    && plan.iter().all(|s| !s.contains("TEMP B-TREE")),
                "{sql}: {plan:?}"
            );
        }
    }

    /// The BitTorrent kept counts a cap reads: the network's, or one
    /// source's (X-bt-count-heal).
    fn bt_tiers(source: SourceId) -> [Tier; 2] {
        [
            Tier::Network(Network::Bt),
            Tier::BtSource(i64::from(source.get())),
        ]
    }

    /// Caps that bound only `tier`, at `cap`.
    fn caps_on(tier: Tier, cap: u64) -> Caps {
        match tier {
            Tier::Network(_) => caps(cap, u64::MAX),
            Tier::BtSource(_) => caps(u64::MAX, cap),
        }
    }

    /// Sets `tier`'s kept count as a write the triggers missed would leave
    /// it: `Some(n)` for `n`, `None` for no row.
    fn force_tier(store: &Store, tier: Tier, n: Option<i64>) {
        let (table, key) = match tier {
            Tier::Network(network) => ("unverified_counts WHERE network = ?1", network as i64),
            Tier::BtSource(source) => (
                "unverified_source_counts WHERE network = 0 AND source_id = ?1",
                source,
            ),
        };
        store
            .conn
            .execute(&format!("DELETE FROM {table}"), [key])
            .unwrap();
        if let Some(n) = n {
            let sql = match tier {
                Tier::Network(_) => "INSERT INTO unverified_counts (network, n) VALUES (?1, ?2)",
                Tier::BtSource(_) => {
                    "INSERT INTO unverified_source_counts (network, source_id, n) VALUES (0, ?1, ?2)"
                }
            };
            store.conn.execute(sql, params![key, n]).unwrap();
        }
    }

    fn kept_tier(store: &Store, tier: Tier) -> Option<i64> {
        tier.kept(&store.conn).unwrap()
    }

    /// Every BitTorrent id, oldest first.
    fn bt_all(store: &Store) -> Vec<i64> {
        let mut stmt = store
            .conn
            .prepare("SELECT id FROM unverified_items WHERE network = 0 ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// A BitTorrent count (the network's or a source's) that drifted over
    /// its cap is recounted before the write that would trust it evicts
    /// anything; at the cap again, the cap evicts exactly the oldest
    /// (X-bt-count-heal).
    #[test]
    fn a_bt_count_forced_over_the_cap_heals_before_it_evicts() {
        for per_source in [false, true] {
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let a = store.register_source("feed", "1", T).unwrap();
            let tier = bt_tiers(a)[usize::from(per_source)];
            let cap = caps_on(tier, 5);
            let c = claims();
            let keys: Vec<[u8; 20]> = (0..7).map(key).collect();
            let items: Vec<_> = keys[..3].iter().map(|k| bt(k, a, &c, T)).collect();
            store.put_unverified_with(&items, cap).unwrap();
            let before = bt_all(&store);
            for forced in [7, 100, i64::MAX / 2] {
                force_tier(&store, tier, Some(forced));
                // Seen again: nothing added. The network's cap doesn't run;
                // the source's does, and a count over the cap plus what the
                // write put is recounted before it evicts.
                let (_, e) = store
                    .put_unverified_with(&[bt(&keys[0], a, &c, T)], cap)
                    .unwrap();
                assert_eq!(e, Evicted::default(), "{tier:?} {forced}");
                assert_eq!(bt_all(&store), before, "{tier:?} {forced}");
                let want = if per_source { 3 } else { forced };
                assert_eq!(kept_tier(&store, tier), Some(want), "{tier:?} {forced}");
            }
            force_tier(&store, tier, Some(6));
            // The next write that adds an item: trusted, the count would
            // have evicted two, the oldest and the next.
            let (put, e) = store
                .put_unverified_with(&[bt(&keys[3], a, &c, T)], cap)
                .unwrap();
            let Put::New(new) = put[0] else {
                panic!("{put:?}")
            };
            assert_eq!(e, Evicted::default(), "{tier:?}");
            let mut want = before.clone();
            want.push(new);
            assert_eq!(bt_all(&store), want, "{tier:?}");
            assert_eq!(kept_tier(&store, tier), Some(4), "{tier:?}");
            // At the cap again, the count is exact: the next item evicts
            // exactly the oldest.
            for k in &keys[4..6] {
                store.put_unverified_with(&[bt(k, a, &c, T)], cap).unwrap();
            }
            assert_eq!(bt_all(&store).len(), 5, "{tier:?}");
            assert_eq!(bt_all(&store)[0], want[1], "{tier:?}");
            assert_eq!(kept_tier(&store, tier), Some(5), "{tier:?}");
            // A full tier, the count over the cap by less than the tier:
            // trusted, it would take two more of the oldest.
            force_tier(&store, tier, Some(7));
            let full = bt_all(&store);
            let (_, e) = store
                .put_unverified_with(&[bt(&keys[6], a, &c, T)], cap)
                .unwrap();
            assert_eq!(e.cap_source + e.cap_total, 1, "{tier:?}");
            let now = bt_all(&store);
            assert_eq!(now.len(), 5, "{tier:?}");
            assert_eq!(now[..4], full[1..], "{tier:?}");
            assert_eq!(kept_tier(&store, tier), Some(5), "{tier:?}");
            assert_eq!(source_count_drift(&store), 0, "{tier:?}");
        }
    }

    /// A BitTorrent drift that doesn't put the count over the cap (high or
    /// low, negative, a missing row) heals on the write whose new items
    /// pass a multiple of [`RECOUNT_EVERY`] in the tier: the network's
    /// newest, or the source's own. Until then it's left as it is
    /// (X-bt-count-heal).
    #[test]
    fn a_bt_drift_under_the_cap_heals_at_the_next_recount_mark() {
        // The forced count, and the kept count and tier the write that
        // passes no mark leaves: a high count evicts below the cap, a low
        // one would let the tier grow, and neither is corrected yet.
        for per_source in [false, true] {
            for (forced, kept_after, tier_after) in [
                (Some(4), 5, 3),
                (Some(5), 5, 2),
                (Some(0), 1, 3),
                (Some(-3), -2, 3),
                (None, 1, 3),
            ] {
                let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
                let a = store.register_source("feed", "1", T).unwrap();
                let b = store.register_source("rss", "1", T).unwrap();
                let tier = bt_tiers(a)[usize::from(per_source)];
                let cap = caps_on(tier, 5);
                let c = claims();
                let keys: Vec<[u8; 20]> = (0..8).map(key).collect();
                let items: Vec<_> = keys[..2].iter().map(|k| bt(k, a, &c, T)).collect();
                store.put_unverified_with(&items, cap).unwrap();
                force_tier(&store, tier, forced);
                let case = format!("{tier:?} {forced:?}");
                store
                    .put_unverified_with(&[bt(&keys[2], a, &c, T)], cap)
                    .unwrap();
                assert_eq!(kept_tier(&store, tier), Some(kept_after), "{case}");
                let tier_rows = bt_ids(&store, a).len();
                assert_eq!(tier_rows, tier_after, "{case}");
                jump_to_a_recount_mark(&store);
                if per_source {
                    // Another source's items pass the mark: the network's
                    // count is checked, this source's isn't.
                    store
                        .put_unverified_with(&[bt(&keys[7], b, &c, T)], cap)
                        .unwrap();
                    assert_eq!(kept_tier(&store, tier), Some(kept_after), "{case}");
                }
                // This source's next new item passes the mark: its count
                // is the rows, and the cap holds exactly.
                store
                    .put_unverified_with(&[bt(&keys[3], a, &c, T)], cap)
                    .unwrap();
                let rows = if per_source {
                    bt_ids(&store, a).len()
                } else {
                    bt_all(&store).len()
                };
                assert_eq!(kept_tier(&store, tier), Some(rows as i64), "{case}");
                assert_eq!(bt_ids(&store, a).len(), (tier_rows + 1).min(5), "{case}");
            }
        }
    }

    /// A BitTorrent count too high that still reads at or under the cap
    /// plus what the write put is recounted before its eviction would
    /// reach the write's own new items, or empty the tier
    /// (X-bt-count-heal).
    #[test]
    fn a_bt_drift_never_evicts_the_writes_own_items() {
        for per_source in [false, true] {
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let a = store.register_source("feed", "1", T).unwrap();
            let tier = bt_tiers(a)[usize::from(per_source)];
            let cap = caps_on(tier, 5);
            let c = claims();
            let keys: Vec<[u8; 20]> = (0..4).map(key).collect();
            store
                .put_unverified_with(&[bt(&keys[0], a, &c, T)], cap)
                .unwrap();
            force_tier(&store, tier, Some(5));
            // Trusted, the count says 8 after the write: three to evict,
            // the old item and two of the three new ones.
            let items: Vec<_> = keys[1..].iter().map(|k| bt(k, a, &c, T)).collect();
            let (_, e) = store.put_unverified_with(&items, cap).unwrap();
            assert_eq!(e, Evicted::default(), "{tier:?}");
            assert_eq!(bt_all(&store).len(), 4, "{tier:?}");
            assert_eq!(kept_tier(&store, tier), Some(4), "{tier:?}");
            // All four seen again, nothing added, the count too high but
            // no more than the cap plus what the write put: trusted, the
            // source's cap would evict all four. It would empty the tier,
            // so it recounts first. (The network's cap doesn't run on a
            // write that adds nothing.)
            force_tier(&store, tier, Some(9));
            let again: Vec<_> = keys.iter().map(|k| bt(k, a, &c, T)).collect();
            let (_, e) = store.put_unverified_with(&again, cap).unwrap();
            assert_eq!(e, Evicted::default(), "{tier:?}");
            assert_eq!(bt_all(&store).len(), 4, "{tier:?}");
            let want = if per_source { 4 } else { 9 };
            assert_eq!(kept_tier(&store, tier), Some(want), "{tier:?}");
        }
    }

    /// A tier that held nothing recounts on its first new items: a stale
    /// count with no rows behind it can't evict them (X-bt-count-heal).
    #[test]
    fn a_stale_bt_count_on_an_empty_tier_heals_on_the_first_write() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let a = store.register_source("feed", "1", T).unwrap();
        let c = claims();
        let keys: Vec<[u8; 20]> = (0..2).map(key).collect();
        for tier in bt_tiers(a) {
            force_tier(&store, tier, Some(5));
        }
        let items: Vec<_> = keys.iter().map(|k| bt(k, a, &c, T)).collect();
        let (_, e) = store.put_unverified_with(&items, caps(5, 5)).unwrap();
        assert_eq!(e, Evicted::default());
        assert_eq!(bt_all(&store).len(), 2);
        for tier in bt_tiers(a) {
            assert_eq!(kept_tier(&store, tier), Some(2), "{tier:?}");
        }
    }

    /// A recount of an exact BitTorrent count writes nothing, one with no
    /// rows and no count row adds none, and a drifted one is set to the
    /// rows; a write that passes a mark with exact counts leaves them as
    /// they are (X-bt-count-heal).
    #[test]
    fn a_bt_recount_leaves_a_correct_count_untouched() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let a = store.register_source("feed", "1", T).unwrap();
        let b = store.register_source("rss", "1", T).unwrap();
        let c = claims();
        for tier in bt_tiers(a) {
            let tx = begin_write(&mut store.conn).unwrap();
            let changes = tx.total_changes();
            assert_eq!(tier.recount(&tx).unwrap(), 0, "{tier:?}");
            assert_eq!(tx.total_changes(), changes, "{tier:?}");
            drop(tx);
            assert_eq!(kept_tier(&store, tier), None, "{tier:?}");
        }
        let keys: Vec<[u8; 20]> = (0..5).map(key).collect();
        let items: Vec<_> = keys[..3].iter().map(|k| bt(k, a, &c, T)).collect();
        store.put_unverified_with(&items, caps(5, 5)).unwrap();
        for (tier, other) in bt_tiers(a).into_iter().zip(bt_tiers(b)) {
            let tx = begin_write(&mut store.conn).unwrap();
            let changes = tx.total_changes();
            assert_eq!(tier.recount(&tx).unwrap(), 3, "{tier:?}");
            assert_eq!(tx.total_changes(), changes, "{tier:?}: nothing written");
            tx.execute("UPDATE unverified_counts SET n = 9", [])
                .unwrap();
            tx.execute("UPDATE unverified_source_counts SET n = 9", [])
                .unwrap();
            assert_eq!(tier.recount(&tx).unwrap(), 3, "{tier:?}");
            assert_eq!(tier.kept(&tx).unwrap(), Some(3), "{tier:?}");
            // Only the tier recounted: the other kept count is as it was.
            let untouched = if tier == Tier::Network(Network::Bt) {
                Tier::BtSource(i64::from(a.get()))
            } else {
                Tier::Network(Network::Bt)
            };
            assert_eq!(untouched.kept(&tx).unwrap(), Some(9), "{tier:?}");
            // b has no rows and no count row: none added.
            if let Tier::BtSource(_) = other {
                let changes = tx.total_changes();
                assert_eq!(other.recount(&tx).unwrap(), 0);
                assert_eq!(tx.total_changes(), changes);
                assert_eq!(other.kept(&tx).unwrap(), None);
            }
        }
        jump_to_a_recount_mark(&store);
        store
            .put_unverified_with(&[bt(&keys[3], a, &c, T)], caps(5, 5))
            .unwrap();
        for tier in bt_tiers(a) {
            assert_eq!(kept_tier(&store, tier), Some(4), "{tier:?}");
        }
        assert_eq!(source_count_drift(&store), 0);
    }

    /// The BitTorrent recounts read only their tier's index entries, and
    /// their mark checks are one seek (X-bt-count-heal).
    #[test]
    fn the_bt_recount_and_its_check_use_an_index() {
        let store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let plan = |sql: &str| -> Vec<String> {
            let mut stmt = store
                .conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap();
            let ones = vec![1i64; stmt.parameter_count()];
            stmt.query_map(rusqlite::params_from_iter(ones), |r| r.get(3))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        assert_eq!(
            plan(COUNT_BT_SOURCE),
            [
                "SEARCH unverified_items USING COVERING INDEX unverified_items_source (network=? AND source_id=?)"
            ],
        );
        assert_eq!(
            plan(LAST_BEFORE_BT_SOURCE),
            [
                "SEARCH unverified_items USING COVERING INDEX unverified_items_source (network=? AND source_id=? AND id<?)"
            ],
        );
    }

    /// The BitTorrent recounts' cost on a store at the caps (four sources
    /// at [`BT_SOURCE_CAP`], [`BT_CAP`] in all, their items interleaved as
    /// several feeds' are), and what they add to a write at the caps, in
    /// memory and on a file (X-bt-count-heal). Run with
    /// `--release --ignored --nocapture`; the decisions file has the
    /// numbers.
    #[test]
    #[ignore = "measurement: builds a 2M-item tier"]
    fn bt_recount_cost_at_the_cap() {
        use std::time::{Duration, Instant};
        let median = |mut v: Vec<Duration>| {
            v.sort_unstable();
            v[v.len() / 2]
        };
        let dir = tempfile::tempdir().unwrap();
        for file in [false, true] {
            let mut store = if file {
                Store::open(dir.path().join("s.db"), StoreConfig::default()).unwrap()
            } else {
                Store::open_in_memory(StoreConfig::default()).unwrap()
            };
            let sources: Vec<SourceId> = ["feed", "rss", "nyaa", "torznab"]
                .iter()
                .map(|p| store.register_source(p, "1", T).unwrap())
                .collect();
            let ids: Vec<i64> = sources.iter().map(|s| i64::from(s.get())).collect();
            let fill = BT_CAP as i64;
            store
                .conn
                .execute(
                    "WITH RECURSIVE i(n) AS (SELECT 0 UNION ALL SELECT n + 1 FROM i WHERE n < ?1 - 1)
                     INSERT INTO unverified_items
                         (id, network, key, source_id, sources, flags, first_at, last_at)
                     SELECT (SELECT next FROM id_seq) + n, 0, randomblob(20),
                         CASE n % 4 WHEN 0 THEN ?2 WHEN 1 THEN ?3 WHEN 2 THEN ?4 ELSE ?5 END,
                         1 << CASE n % 4 WHEN 0 THEN ?2 WHEN 1 THEN ?3 WHEN 2 THEN ?4 ELSE ?5 END,
                         0, ?6, ?6 FROM i",
                    params![fill, ids[0], ids[1], ids[2], ids[3], T],
                )
                .unwrap();
            store
                .conn
                .execute("UPDATE id_seq SET next = next + ?1", [fill])
                .unwrap();
            let a = sources[0];
            let c = claims();
            let mut batch = 0u32;
            let mut write = |store: &mut Store, mark: bool| {
                if mark {
                    jump_to_a_recount_mark(store);
                }
                let keys: Vec<[u8; 20]> = (0..256).map(|n| key(batch * 256 + n)).collect();
                batch += 1;
                let items: Vec<_> = keys.iter().map(|k| bt(k, a, &c, T)).collect();
                let t = Instant::now();
                let (_, e) = store.put_unverified_counted(&items).unwrap();
                let took = t.elapsed();
                assert_eq!((e.cap_source, e.cap_total), (256, 0));
                took
            };
            // Warm the cache, as a running store's is.
            for _ in 0..4 {
                write(&mut store, false);
            }
            let mut recount = |tier: Tier, want: u64| {
                (0..5)
                    .map(|_| {
                        let tx = begin_write(&mut store.conn).unwrap();
                        let t = Instant::now();
                        assert_eq!(tier.recount(&tx).unwrap(), want);
                        t.elapsed()
                    })
                    .collect::<Vec<_>>()
            };
            let network = recount(Tier::Network(Network::Bt), BT_CAP);
            let source = recount(Tier::BtSource(ids[0]), BT_SOURCE_CAP);
            let plain: Vec<_> = (0..9).map(|_| write(&mut store, false)).collect();
            let marked: Vec<_> = (0..5).map(|_| write(&mut store, true)).collect();
            assert_eq!(store.unverified_count(Network::Bt).unwrap(), BT_CAP);
            eprintln!(
                "file {file}: network recount ({BT_CAP} entries) median {:?} {network:?}; \
                 source recount ({BT_SOURCE_CAP} entries) median {:?} {source:?}; \
                 write of 256 at the caps median {:?} {plain:?}; \
                 the same passing a mark median {:?} {marked:?}",
                median(network.clone()),
                median(source.clone()),
                median(plain.clone()),
                median(marked.clone()),
            );
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]

        /// Under any cap and any run of batches, new and seen-again keys
        /// mixed: after each write the kept count is the tier's rows, and
        /// a write that added an item leaves the newest `cap` (highest
        /// ids) of what was there and what it added.
        #[test]
        fn the_capped_tier_keeps_its_count_and_its_newest(
            cap in 1u64..8,
            batches in proptest::collection::vec(
                proptest::collection::vec(0u16..40, 1..6), 1..12),
        ) {
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let src = store.register_source("prowlarr", "1", T).unwrap();
            let c = claims();
            let keys: Vec<UsenetKey> = (0..40)
                .map(|n| UsenetKey::new("1", &format!("g{n}")).unwrap())
                .collect();
            for batch in batches {
                let items: Vec<_> = batch
                    .iter()
                    .map(|&n| usenet(&keys[n as usize], src, &c, T))
                    .collect();
                let before = ids(&store);
                let puts = store.put_unverified_capped(&items, cap).unwrap();
                let now = ids(&store);
                proptest::prop_assert_eq!(
                    store.unverified_count(Network::Usenet).unwrap(),
                    now.len() as u64
                );
                let mut expect = before.clone();
                expect.extend(puts.iter().filter_map(|p| match p {
                    Put::New(id) => Some(*id),
                    _ => None,
                }));
                expect.sort_unstable();
                if expect.len() > before.len() {
                    let keep = expect.len().saturating_sub(cap as usize);
                    expect.drain(..keep);
                }
                proptest::prop_assert_eq!(now, expect);
            }
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]

        /// Under any cap and run of batches, with the kept count forced
        /// anywhere between them (a write the triggers missed) and the id
        /// sequence moved to a recount mark at random (X-unverified-count-heal):
        /// - every write keeps the newest of its own new items, up to the
        ///   cap, and evicts only the oldest of what was there;
        /// - a write that adds nothing evicts nothing;
        /// - every write that adds an item after a drift that put the count
        ///   over the cap, or that passes a mark, leaves exactly what an
        ///   exact count leaves (the newest `cap` items, never fewer), with
        ///   the count the rows again, and so does every write after it
        ///   until the next drift.
        #[test]
        fn a_drifted_count_heals_and_never_evicts_below_the_cap(
            cap in 1u64..8,
            steps in proptest::collection::vec(
                (
                    proptest::collection::vec(0u16..40, 1..6),
                    proptest::option::of((-3i64..40, 0u8..3)),
                    proptest::bool::ANY,
                ),
                1..16,
            ),
        ) {
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let src = store.register_source("prowlarr", "1", T).unwrap();
            let c = claims();
            let keys: Vec<UsenetKey> = (0..40)
                .map(|n| UsenetKey::new("1", &format!("g{n}")).unwrap())
                .collect();
            // A drift no rule is sure to heal yet (at or under the cap,
            // no mark pending), and a mark the next new item passes.
            let mut hidden = false;
            let mut marked = false;
            for (batch, drift, jump) in steps {
                if let Some((v, mode)) = drift {
                    // 0: over the cap; 1: anywhere, a mark pending; 2:
                    // anywhere at or under the cap (-3: no row).
                    let v = match mode {
                        0 => cap as i64 + 1 + v.abs(),
                        _ => v.min(cap as i64),
                    };
                    force_count(&store, (v != -3).then_some(v));
                    hidden = mode == 2;
                    if mode == 1 {
                        jump_to_a_recount_mark(&store);
                        marked = true;
                    }
                }
                if jump {
                    jump_to_a_recount_mark(&store);
                    marked = true;
                }
                let items: Vec<_> = batch
                    .iter()
                    .map(|&n| usenet(&keys[n as usize], src, &c, T))
                    .collect();
                let before = ids(&store);
                let puts = store.put_unverified_capped(&items, cap).unwrap();
                let now = ids(&store);
                let new: Vec<i64> = puts
                    .iter()
                    .filter_map(|p| match p {
                        Put::New(id) => Some(*id),
                        _ => None,
                    })
                    .collect();
                // Always: the newest new items up to the cap stay, and only
                // the oldest of the rest go.
                let keep_new = &new[new.len().saturating_sub(cap as usize)..];
                proptest::prop_assert!(keep_new.iter().all(|id| now.contains(id)));
                let old: Vec<i64> = now.iter().copied().filter(|id| !new.contains(id)).collect();
                proptest::prop_assert!(before.ends_with(&old), "{:?} {:?}", before, now);
                if new.is_empty() {
                    proptest::prop_assert_eq!(&now, &before);
                    continue;
                }
                if marked {
                    hidden = false;
                    marked = false;
                }
                if !hidden {
                    let mut expect = before.clone();
                    expect.extend(&new);
                    expect.sort_unstable();
                    let drop = expect.len().saturating_sub(cap as usize);
                    expect.drain(..drop);
                    proptest::prop_assert_eq!(&now, &expect);
                    proptest::prop_assert_eq!(kept(&store), Some(now.len() as i64));
                }
            }
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(48))]

        /// Whatever runs of writes from several sources, holds, age-outs
        /// and a purge that hands items to the sources that also found
        /// them: each source's kept count is its rows, and every cap holds.
        #[test]
        fn each_sources_count_is_its_rows(
            ops in proptest::collection::vec((0u8..5, 0u8..3, 0u32..30, 0i64..4), 1..40),
            purge in proptest::bool::ANY,
        ) {
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let sources = [
                store.register_source("feed", "1", T).unwrap(),
                store.register_source("rss", "1", T).unwrap(),
                store.register_source("prowlarr", "1", T).unwrap(),
            ];
            let c = claims();
            let mut now = T;
            for (op, s, k, dt) in ops {
                now += dt * BT_MAX_AGE / 2;
                let k = key(k);
                match op {
                    0..=2 => {
                        store
                            .put_unverified_with(&[bt(&k, sources[s as usize], &c, now)], caps(12, 6))
                            .unwrap();
                    }
                    3 => {
                        store
                            .conn
                            .execute(
                                "INSERT OR IGNORE INTO tombstones (hash, rule, at) VALUES (?1, 'CS-2', 0)",
                                [&k[..]],
                            )
                            .unwrap();
                    }
                    _ => {
                        store.age_out_unverified(now, 3).unwrap();
                    }
                }
                proptest::prop_assert_eq!(source_count_drift(&store), 0);
                proptest::prop_assert!(store.unverified_count(Network::Bt).unwrap() <= 12);
                for (_, n) in store.unverified_source_counts(Network::Bt).unwrap() {
                    proptest::prop_assert!(n <= 6);
                }
            }
            if purge {
                store
                    .set_source_state(sources[0], crate::sources::SourceState::Disabled)
                    .unwrap();
                let mut cursor = PurgeCursor::START;
                loop {
                    let step = store.purge_source(sources[0], cursor, 4).unwrap();
                    proptest::prop_assert_eq!(source_count_drift(&store), 0);
                    match step.next {
                        Some(next) => cursor = next,
                        None => break,
                    }
                }
            }
        }
    }

    /// Every BitTorrent item, oldest first, with its `source_id`.
    fn bt_owned(store: &Store) -> Vec<(i64, i64)> {
        let mut stmt = store
            .conn
            .prepare("SELECT id, source_id FROM unverified_items WHERE network = 0 ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(96))]

        /// Under any caps and run of BitTorrent batches from three sources
        /// (new keys, and keys seen again by their own source or another),
        /// with the network's kept count or a source's forced anywhere
        /// between them (a write the triggers missed) and the id sequence
        /// moved to a recount mark at random (X-bt-count-heal):
        /// - a write that adds no more than either cap keeps all its own
        ///   new items, and each source loses only its oldest;
        /// - a write whose caps read only counts that agree with the rows,
        ///   or that a rule is sure to recount first (over the cap plus
        ///   what the write put, a mark the tier's new items pass, or a
        ///   tier that held nothing), leaves exactly what exact counts
        ///   leave, and those counts are the rows after it.
        #[test]
        fn drifted_bt_counts_heal_and_the_caps_hold(
            cap_bt in 1u64..9,
            cap_source in 1u64..6,
            steps in proptest::collection::vec(
                (
                    proptest::collection::vec((0usize..3, 0u32..24), 1..6),
                    proptest::option::of((0usize..4, proptest::option::of(-3i64..16))),
                    proptest::bool::ANY,
                ),
                1..20,
            ),
        ) {
            let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
            let sources = [
                store.register_source("feed", "1", T).unwrap(),
                store.register_source("rss", "1", T).unwrap(),
                store.register_source("nyaa", "1", T).unwrap(),
            ];
            let source_ids = sources.map(|s| i64::from(s.get()));
            // The network's tier, then each source's.
            let tiers = [
                Tier::Network(Network::Bt),
                Tier::BtSource(source_ids[0]),
                Tier::BtSource(source_ids[1]),
                Tier::BtSource(source_ids[2]),
            ];
            let tier_cap = |t: usize| if t == 0 { cap_bt } else { cap_source };
            let rows_of = |items: &[(i64, i64)], t: usize| -> i64 {
                items
                    .iter()
                    .filter(|&&(_, s)| t == 0 || s == source_ids[t - 1])
                    .count() as i64
            };
            let c = claims();
            let keys: Vec<[u8; 20]> = (0..24).map(key).collect();
            // A recount mark each tier's next new items pass.
            let mut marked = [false; 4];
            for (batch, drift, jump) in steps {
                if let Some((t, v)) = drift {
                    force_tier(&store, tiers[t], v);
                }
                if jump {
                    jump_to_a_recount_mark(&store);
                    marked = [true; 4];
                }
                let before = bt_owned(&store);
                let kept_before = tiers.map(|t| kept_tier(&store, t));
                let items: Vec<_> = batch
                    .iter()
                    .map(|&(s, k)| bt(&keys[k as usize], sources[s], &c, T))
                    .collect();
                let (puts, _) = store.put_unverified_with(&items, caps(cap_bt, cap_source)).unwrap();
                let after = bt_owned(&store);
                // What the write put in each tier, and added.
                let mut put = [0u64; 4];
                let mut new = [0u64; 4];
                let mut new_items = Vec::new();
                for (p, &(s, _)) in puts.iter().zip(&batch) {
                    match p {
                        Put::New(id) => {
                            new[0] += 1;
                            new[s + 1] += 1;
                            put[0] += 1;
                            put[s + 1] += 1;
                            new_items.push((*id, source_ids[s]));
                        }
                        Put::Existing(_) => put[s + 1] += 1,
                        other => proptest::prop_assert!(false, "{:?}", other),
                    }
                }
                // Always: a write within the caps keeps its own new items,
                // and each source loses only its oldest.
                if new[0] <= cap_bt.min(cap_source) {
                    proptest::prop_assert!(
                        new_items.iter().all(|i| after.contains(i)),
                        "{:?} {:?}", new_items, after
                    );
                }
                for &s in &source_ids {
                    let had: Vec<i64> = before.iter().filter(|i| i.1 == s).map(|i| i.0).collect();
                    let kept: Vec<i64> = after
                        .iter()
                        .filter(|i| i.1 == s && before.contains(i))
                        .map(|i| i.0)
                        .collect();
                    proptest::prop_assert!(had.ends_with(&kept), "{:?} {:?}", had, kept);
                }
                // What exact counts leave: each source that put anything
                // brought back to its cap, then the network, if the write
                // added to it, oldest first.
                let mut model = before.clone();
                model.extend(&new_items);
                model.sort_unstable();
                let step = MAX_PURGE_STEP as u64;
                let mut evicted_by_sources = 0i64;
                for t in 1..4 {
                    if put[t] == 0 {
                        continue;
                    }
                    let n = rows_of(&model, t) as u64;
                    let mut excess = n.saturating_sub(cap_source).min(put[t] + step);
                    evicted_by_sources += excess as i64;
                    model.retain(|&(_, s)| {
                        if s == source_ids[t - 1] && excess > 0 {
                            excess -= 1;
                            false
                        } else {
                            true
                        }
                    });
                }
                if new[0] > 0 {
                    let excess = (model.len() as u64).saturating_sub(cap_bt).min(new[0] + step);
                    model.drain(..excess as usize);
                }
                // The tiers this write's caps read, and whether each was
                // exact or sure to be recounted before it evicts.
                let reads = |t: usize| if t == 0 { new[0] > 0 } else { put[t] > 0 };
                let sure = |t: usize| {
                    let rows = rows_of(&before, t);
                    let exact =
                        kept_before[t] == Some(rows) || (kept_before[t].is_none() && rows == 0);
                    // The kept count the cap reads: the network's after
                    // the sources' caps evicted.
                    let gone = if t == 0 { evicted_by_sources } else { 0 };
                    let n = (kept_before[t].unwrap_or(0) + new[t] as i64 - gone).max(0) as u64;
                    exact
                        || n > tier_cap(t) + put[t]
                        || (new[t] > 0 && (marked[t] || rows == 0))
                };
                if (0..4).all(|t| !reads(t) || sure(t)) {
                    proptest::prop_assert_eq!(&after, &model);
                    for t in (0..4).filter(|&t| reads(t)) {
                        let (kept, rows) = (kept_tier(&store, tiers[t]), rows_of(&after, t));
                        proptest::prop_assert!(
                            kept == Some(rows) || (kept.is_none() && rows == 0),
                            "{:?}: {:?} {}", tiers[t], kept, rows
                        );
                    }
                }
                for t in 0..4 {
                    if new[t] > 0 {
                        marked[t] = false;
                    }
                }
            }
        }
    }
}
