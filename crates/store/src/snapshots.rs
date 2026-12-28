//! Store snapshots (architecture §7, §12): the copies of the store that
//! `lodestar rollback` restores or keeps.
//!
//! - `<db>.pre-v<N>[.<k>].db`, taken by [`schema`](crate::schema) with
//!   `VACUUM INTO` before each migration;
//! - `<db>.before-rollback-<time>.db`, the copy of the store a rollback
//!   keeps before restoring a snapshot over it;
//! - `backups/lodestar-backup-<time>/lodestar.db`, the copy of the store
//!   in each backup `lodestar backup` writes to its default folder
//!   ([`backups`]), purged and expired like the rest, and deleted as a
//!   whole folder.
//!
//! A migration takes its snapshot only with room for it on the store's
//! disk ([`SNAPSHOT_MARGIN`](crate::SNAPSHOT_MARGIN)), and once it
//! has committed leaves at most [`KEEP_PRE_MIGRATION`] pre-migration
//! snapshots, the one it took always among them ([`cap_pre_migration`]).
//!
//! Each is a full copy of the store, so it would keep what the live store
//! later purges: sealed quarantine names, deleted torrents (owner
//! decisions §2.16, §2.17). On the writer's hourly purge tick,
//! [`Store::purge_snapshots`]:
//!
//! - **deletes snapshots older than [`RETAIN_SECS`]** (90 days, the
//!   rollback window), going by the file's modification time, which
//!   `VACUUM INTO` sets when it writes the snapshot and this module puts
//!   back after each purge. A snapshot whose time can't be read is
//!   deleted too: nothing shows it's inside the window. One dated ahead
//!   of the clock is redated to now, so it goes 90 days after it's first
//!   seen;
//! - **applies the live purge to the others**, matched to the schema the
//!   snapshot holds ([`Plan::for_version`]): expired quarantine (adult
//!   holds become tombstones, as live), sealed names the live store no
//!   longer holds, filter hits past their retention, and torrents the live
//!   store has deleted since the snapshot was taken (by hash: every
//!   deletion records its hash and time in `snapshot_deletions`,
//!   independently of temporary fetch holds). A snapshot of a schema this
//!   build doesn't know is left alone, with a warning.
//! - **applies source, network tier and worker purges** recorded since the
//!   snapshot was taken, in chunks within their own time budget
//!   ([`purges`]);
//! - **drops identify claims past their source's retention** (V15+), by
//!   the rules of the live retention sweep or stricter ([`claims`]), so a
//!   lookup service's claim never outlives its terms inside a snapshot.
//!
//! **The deletion journal is bounded.** A journal row is looked up only in
//! snapshots taken up to [`TAKEN_MARGIN`] after it, so a hash deleted and
//! fetched again stays in snapshots taken since. Rows older than
//! [`RETAIN_SECS`] plus that margin are dropped on every pass: every
//! snapshot they could match has expired. A pass that scrubbed every
//! snapshot it could also drops the rows it read. A snapshot of an unknown
//! schema doesn't hold them back (this build can never purge it, and it
//! expires at 90 days like the rest); a failed unlink does, and one whose
//! purge failed, or whose pair records a pass had no time for, holds back
//! the rows since its last whole pass. A row that turns up dated before the
//! last pass, as after the clock was set back, is dated again ([`Kept`]),
//! so it's looked up like a new one. A snapshot's own journal, copied with
//! it and added to by its purge, follows: a row goes once the live store
//! has let go of it.
//!
//! Writes use `secure_delete` and the WAL, then a TRUNCATE checkpoint and
//! a switch back to the rollback journal, so no pre-image of a purged page
//! is ever written and the snapshot ends as one file again.
//!
//! **A running rollback never loses its snapshot.** Only a writable store
//! connection runs this, and `lodestar rollback` (M6-cli's store lock)
//! refuses while any connection has the store open, and keeps the server
//! from opening it while the rollback runs.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

use crate::pair_use::Unnamed;
use crate::{InfoHash, Store};

pub mod backups;
pub mod claims;
mod follow;
mod imports;
pub(crate) use follow::Raw;
pub use follow::unreadable_choices;
mod purges;

pub(crate) use imports::{JobKey, record_removal};
pub(crate) use purges::{PURGED_NETWORK_KEY, PURGED_WORKER_KEY, record_purge};

/// Snapshots are kept this many days after they were taken.
pub const RETAIN_DAYS: i64 = 90;
/// [`RETAIN_DAYS`] in seconds.
pub const RETAIN_SECS: i64 = RETAIN_DAYS * 86_400;

/// Held and deleted hashes are looked for in a snapshot if they were
/// recorded up to this long before it was taken: a big store's `VACUUM
/// INTO` takes a while, and the modification time is set when it ends.
const TAKEN_MARGIN: i64 = 86_400;

/// Deletion journal rows older than this are dropped: they match only
/// snapshots taken before `now - RETAIN_SECS`, which have expired.
const JOURNAL_SECS: i64 = RETAIN_SECS + TAKEN_MARGIN;

/// After a pass over a snapshot, the next one looks up only holds
/// recorded since, less this much: a hold written on another connection
/// just before the pass may commit just after it.
const RECHECK_MARGIN: i64 = 600;

/// A full pass runs at least this often, and whenever the clock went back
/// since the last pass: a hold recorded with a time older than the last
/// pass less [`RECHECK_MARGIN`] (the clock stepped back, or the machine
/// slept between reading the time and committing) is still found. For a
/// deletion journalled so, the next pass does ([`Kept`]).
const FULL_EVERY: i64 = 86_400;

/// How long opening a snapshot waits for a lock. Nothing else should hold
/// one (see the module docs); this only keeps a stray `sqlite3` shell from
/// stalling the writer.
const SNAPSHOT_BUSY: Duration = Duration::from_millis(200);

/// Mirrors `filter::ADULT_HOLD`; the purge-equivalence test keeps them in
/// step.
const ADULT_HOLD: &str = "+adult";

/// `cs_hashes.origin` of a list import. Confirmed (0) and reported (1)
/// entries come from your own actions.
const IMPORTED: i64 = 2;

/// Which copy of the store a snapshot is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// `<db>.pre-v<version>[.<repeat>].db`: taken before migrating to
    /// `version`, so it holds `version - 1`. `repeat` is the `k` of a
    /// repeat snapshot of the same migration (0 for the first).
    PreMigration { version: i64, repeat: u32 },
    /// `<db>.before-rollback-<time>.db`: the store as it was before a
    /// rollback replaced it.
    BeforeRollback,
    /// `backups/lodestar-backup-<time>/lodestar.db`: the copy of the store
    /// in a backup in the default folder ([`backups::list`]). Never listed
    /// by [`list`], so never a rollback's.
    Backup,
}

/// One snapshot file of the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub path: PathBuf,
    pub name: String,
    pub kind: Kind,
    /// When it was taken (Unix seconds): its modification time.
    pub taken_at: Option<i64>,
}

impl Kind {
    /// What it is, for the log.
    pub fn describe(self) -> &'static str {
        match self {
            Kind::PreMigration { .. } => "migration snapshot",
            Kind::BeforeRollback => "rollback copy",
            Kind::Backup => "backup",
        }
    }
}

impl Snapshot {
    /// When it's deleted (Unix seconds), if its time is known.
    pub fn expires_at(&self) -> Option<i64> {
        self.taken_at.map(expires_at)
    }

    /// The migration it was taken before, for a pre-migration snapshot.
    pub fn version(&self) -> Option<i64> {
        match self.kind {
            Kind::PreMigration { version, .. } => Some(version),
            Kind::BeforeRollback | Kind::Backup => None,
        }
    }
}

/// Whether this build can purge a snapshot holding schema `version`, as
/// [`purge_for_restore`] must before `lodestar rollback` restores it.
pub fn can_purge(version: i64) -> bool {
    Plan::for_version(version).is_some()
}

/// When a snapshot taken at `taken_at` is deleted.
pub fn expires_at(taken_at: i64) -> i64 {
    taken_at.saturating_add(RETAIN_SECS)
}

/// The snapshots of the store at `db`: pre-migration ones oldest
/// migration first, then the copies rollbacks kept, oldest first. Only
/// regular files count: a symlink or folder with a snapshot's name isn't
/// one this build wrote.
pub fn list(db: &Path) -> std::io::Result<Vec<Snapshot>> {
    let dir = match db.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    let Some(stem) = db.file_stem().and_then(|s| s.to_str()) else {
        return Ok(Vec::new());
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Some(kind) = parse_name(stem, &name) else {
            continue;
        };
        if !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        out.push(Snapshot {
            taken_at: modified(&path),
            path,
            name,
            kind,
        });
    }
    // The rollback copies' names sort by time.
    out.sort_by(|a, b| (a.kind, &a.name).cmp(&(b.kind, &b.name)));
    Ok(out)
}

/// The kind of snapshot `name` is, for the store `<stem>.db`:
/// `<stem>.pre-v<N>[.<k>].db` (the names `schema::snapshot_path` gives)
/// or `<stem>.before-rollback-<YYYYMMDD>-<HHMMSS>.db` (rollback's).
pub fn parse_name(stem: &str, name: &str) -> Option<Kind> {
    let rest = name.strip_prefix(stem)?.strip_suffix(".db")?;
    let digits = |s: &str| !s.is_empty() && s.len() <= 9 && s.bytes().all(|b| b.is_ascii_digit());
    if let Some(stamp) = rest.strip_prefix(".before-rollback-") {
        let (day, time) = stamp.split_once('-')?;
        return (day.len() == 8 && time.len() == 6 && digits(day) && digits(time))
            .then_some(Kind::BeforeRollback);
    }
    let rest = rest.strip_prefix(".pre-v")?;
    let (n, k) = match rest.split_once('.') {
        Some((n, k)) => (n, Some(k)),
        None => (rest, None),
    };
    if !digits(n) || !k.is_none_or(digits) {
        return None;
    }
    Some(Kind::PreMigration {
        version: n.parse().ok()?,
        repeat: k.map_or(Some(0), |k| k.parse().ok())?,
    })
}

/// Deletes the copies `lodestar rollback` staged beside the store at `db`
/// and never renamed into place (it was interrupted):
/// `<stem>.rollback-<YYYYMMDD>-<HHMMSS>.tmp` and SQLite's side files. Each
/// may be a snapshot copy the store's deletions weren't applied to yet.
/// Run only while no rollback holds the store. The files that couldn't be
/// deleted.
pub fn remove_stale_stages(db: &Path) -> Vec<(PathBuf, std::io::Error)> {
    let dir = match db.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    let Some(stem) = db.file_stem().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => return vec![(dir.to_path_buf(), e)],
    };
    let mut failed = Vec::new();
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !is_stage(stem, &name) || !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        match std::fs::remove_file(entry.path()) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => failed.push((entry.path(), e)),
        }
    }
    failed
}

/// How many pre-migration snapshots a migration leaves (X-aud-snapshot-space,
/// a runner's call under owner decisions §2.26): the one it just took,
/// which a rollback of the version that migrated restores, and the two
/// newest before it, for `lodestar rollback` further back. Each is a full
/// copy of the store.
pub const KEEP_PRE_MIGRATION: usize = 3;

/// After a migration took the snapshot named `taken` (a file name, as
/// [`list`] gives it): deletes the oldest pre-migration snapshots of the
/// store at `db` until at most `keep` are left, `taken` counted. `taken`
/// is never deleted, whatever its time.
///
/// Only what [`list`] returns as [`Kind::PreMigration`] is a candidate:
/// a regular file named exactly `<stem>.pre-v<N>[.<k>].db` for this
/// store's stem, beside it. Rollback copies, `.tmp` files, folders,
/// symlinks and every other name are left alone.
///
/// A snapshot that a later one of the same migration supersedes goes
/// first, so a pile of failed tries can't push out the snapshots of older
/// versions: the updater's rollback on Unix restores the newest
/// `pre-v<N>` taken since the install, the Windows ones the earliest
/// (which, before a success, a failed try's repeat duplicates), and
/// `lodestar rollback v<N>` asks for a file name while there are several.
/// Later means taken later (its modification time, the repeat number on a
/// tie), with `taken` the latest of its migration: a repeat's number
/// isn't its age, since a new snapshot takes the first free number.
/// Then the oldest by when it was taken (as for the 90-day expiry), an
/// unreadable time first, then by migration and repeat.
///
/// Best effort: the files that couldn't be deleted (a deleted snapshot's
/// side files included, as [`remove_snapshot`] does), or the listing's
/// error. The next migration tries again.
pub(crate) fn cap_pre_migration(
    db: &Path,
    taken: &str,
    keep: usize,
) -> Vec<(PathBuf, std::io::Error)> {
    let all = match list(db) {
        Ok(all) => all,
        Err(e) => return vec![(db.to_path_buf(), e)],
    };
    let pre: Vec<Snapshot> = all
        .into_iter()
        .filter(|s| matches!(s.kind, Kind::PreMigration { .. }))
        .collect();
    // The latest snapshot of each migration: `taken` for its own, else
    // by time and then repeat.
    let latest = |version: i64| {
        pre.iter()
            .filter(|s| matches!(s.kind, Kind::PreMigration { version: v, .. } if v == version))
            .max_by_key(|s| (s.name == taken, s.taken_at, s.kind))
            .map(|s| s.name.as_str())
    };
    let superseded = |s: &Snapshot| match s.kind {
        Kind::PreMigration { version, .. } => latest(version) != Some(s.name.as_str()),
        Kind::BeforeRollback | Kind::Backup => false,
    };
    let mut older: Vec<(bool, &Snapshot)> = pre
        .iter()
        .filter(|s| s.name != taken)
        .map(|s| (superseded(s), s))
        .collect();
    // `taken` is kept and counts toward `keep`.
    let excess = (older.len() + 1).saturating_sub(keep.max(1));
    older.sort_by_key(|(superseded, s)| (!superseded, s.taken_at, s.kind));
    let mut failed = Vec::new();
    for (_, snap) in older.into_iter().take(excess) {
        failed.extend(remove_snapshot(&snap.path).1);
    }
    failed
}

/// Whether `name` is a rollback's staged copy of the store `<stem>.db`, or
/// a side file of one.
fn is_stage(stem: &str, name: &str) -> bool {
    let Some((stamp, side)) = name
        .strip_prefix(stem)
        .and_then(|r| r.strip_prefix(".rollback-"))
        .and_then(|r| r.split_once(".tmp"))
    else {
        return false;
    };
    let b = stamp.as_bytes();
    b.len() == 15
        && b[8] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 8 || c.is_ascii_digit())
        && ["", "-wal", "-shm", "-journal"].contains(&side)
}

/// The oldest held hash that can matter to a snapshot taken at `taken_at`.
fn held_since(taken_at: i64) -> i64 {
    taken_at.saturating_sub(TAKEN_MARGIN)
}

fn modified(path: &Path) -> Option<i64> {
    let t = std::fs::metadata(path).ok()?.modified().ok()?;
    i64::try_from(t.duration_since(UNIX_EPOCH).ok()?.as_secs()).ok()
}

/// What to purge in a snapshot holding a given schema version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Plan {
    /// Delete torrents the live store deleted (`torrents`, v1+; child
    /// rows go by `ON DELETE CASCADE`).
    torrents: bool,
    /// Expire quarantine, clear sealed names and old filter hits
    /// (`quarantine`, `tombstones`, `filter_hits`, v4+).
    filter: bool,
    /// Drop logged searches the live store pruned or cleared
    /// (`query_log`, v10+).
    query_log: bool,
    /// Drop API keys, feed tokens, saved searches and collections the
    /// live store deleted, and revoke the keys it revoked (v10+).
    user_data: bool,
    /// Drop import candidates whose hash the live store deleted or holds
    /// (`import_candidates`, v13+).
    candidates: bool,
    /// Drop unverified items whose hash the live store deleted or holds
    /// (`unverified_items`, v14+). Torrent claims go with their torrents.
    unverified: bool,
    /// Drop identify claims past their source's retention
    /// (`torrent_claims.stored_at`, v15+; [`claims`]).
    claims: bool,
}

impl Plan {
    /// The newest schema version this table knows. A new migration must
    /// say here what its schema means for the purge.
    pub(crate) const KNOWN_THROUGH: i64 = 30;

    /// Per schema version (see the PR's table and `docs/decisions`):
    ///
    /// | version | torrents | quarantine, tombstones, filter hits | query log |
    /// |---|---|---|---|
    /// | 1–3 | purged | absent | absent |
    /// | 4–9 | purged | purged | absent |
    /// | 10–12 | purged | purged | purged |
    /// | 13 | purged, and import candidates | purged | purged |
    /// | 14 | purged, with candidates and unverified items | purged | purged |
    /// | 15–17 | as 14, and identify claims past their retention | purged | purged |
    /// | other | skipped with a warning | skipped | skipped |
    pub(crate) fn for_version(version: i64) -> Option<Plan> {
        match version {
            // V1 torrents; V2 provenance, Insights, fetch queue; V3
            // reindex log. No filter tables.
            1..=3 => Some(Plan {
                torrents: true,
                filter: false,
                query_log: false,
                user_data: false,
                candidates: false,
                unverified: false,
                claims: false,
            }),
            // V4 adds cs_hashes, tombstones, quarantine (hash, rule,
            // sealed, at, expires_at) and filter_hits (at), unchanged
            // since but for V10's indexes. V5–V9 add swarm, subscription,
            // rule and classification tables; the swarm and correction
            // rows cascade from torrents.
            4..=9 => Some(Plan {
                torrents: true,
                filter: true,
                query_log: false,
                user_data: false,
                candidates: false,
                unverified: false,
                claims: false,
            }),
            // V10 adds your data (saved searches, alerts, marks,
            // collections), API keys and the query log. Alerts, marks and
            // collection entries cascade from torrents. The query log is
            // pruned oldest first, so what the live store pruned is what's
            // older than its oldest row. `api_keys`, `saved_searches` and
            // `collections` have AUTOINCREMENT ids, so a snapshot row
            // whose id the live store has issued but no longer holds was
            // deleted there. Edited searches, marks and notes leave no
            // trace: they go with the snapshot at 90 days. V11 adds
            // Insights' day tables, its state and the removal trigger: a
            // torrent the purge deletes is counted as removed in the
            // snapshot, and its import comes off the total, as it did
            // live (B11b's decisions). V12 adds the live store's deletion
            // journal and its trigger: a V12 snapshot's own journal gains
            // the rows the purge deletes, which a rollback to it keeps.
            10..=12 => Some(Plan {
                torrents: true,
                filter: true,
                query_log: true,
                user_data: true,
                candidates: false,
                unverified: false,
                claims: false,
            }),
            // V13 adds imports (IMP-1). Candidates hold hashes and names
            // that aren't torrents, so they go by hash; the other import
            // tables cascade from torrents or hold no names.
            13 => Some(Plan {
                torrents: true,
                filter: true,
                query_log: true,
                user_data: true,
                candidates: true,
                unverified: false,
                claims: false,
            }),
            // V14 adds Sources (SRC-1). Unverified items hold keys and
            // claim names that aren't torrents, so they go by hash, as
            // candidates do. Torrent claims cascade from torrents; plugin
            // state holds no names. No identify plugin ran on a V14 store
            // (V15's notes), so it holds no claims with a retention.
            14 => Some(Plan {
                torrents: true,
                filter: true,
                query_log: true,
                user_data: true,
                candidates: true,
                unverified: true,
                claims: false,
            }),
            // V15 (ENR-terms) stamps claims with when they were written:
            // identify claims go at their source's retention ([`claims`]).
            // V16 (X-unverified-cap-index) adds an index and the kept
            // per-network counts of unverified items: its triggers count
            // the purge's deletes, so nothing else changes here.
            // V17 (WK-12) adds `torrent_worker`, which holds no names and
            // goes with its torrents (`ON DELETE CASCADE`), so a worker's
            // purged torrents leave every snapshot by the journal.
            // V18 (X-filter03-fix-b) adds `list_pending`, ids only, which
            // goes with its torrents the same way.
            // V19 (X-filter03-fix-c) adds `swarm_pairs` and
            // `floor_lists_delta`, hashes only: a hash deleted from the
            // store is journalled as any other, and a snapshot loses what's
            // under a held hash's partner as under the hash.
            // V20 (X-filter02-fix) adds a quarantine row's payload
            // signature, which the purge clears with its sealed name, and
            // `cs_sig_hashes`, hashes and signatures of the floor's own
            // entries, which nothing purges (as `cs_hashes`).
            // V21 (X-sec-cr-sources-r3) adds each source's unverified
            // count, kept by triggers through the purge's deletes, and two
            // indexes: nothing more to purge.
            // V22 (X-sec-S4-lists-api) adds a subscription's gate window,
            // no hashes or names: nothing more to purge.
            // V23 (X-sec-S1-46b) adds each torrent's legacy encoding id.
            // V24 (X-notify-dispatch) adds notification delivery rows:
            // keys, ids and states, no names or hashes (a re-send builds
            // its items again from the store): nothing more to purge.
            // V25 (X-cluster-reconcile-keys) adds a saved key's remote
            // holder id and lease token, fencing numbers beside a row
            // already there: nothing more to purge.
            // V26 (X-pair-keys) keeps the pairs in a keyed format
            // (`swarm_pair_keys`), read with the install's key: a snapshot
            // loses what's under a held hash's partner.
            // V27 (X-filter06-07-09-fix) adds counts to each list version and
            // a mark to each list, no hashes or names: nothing more to purge.
            // V28 (X-claims-index) adds the signatures of claims' file
            // lists, which its triggers take out with the claims.
            // V29 (X-filter17-fix) adds why CS-8a dropped a hash, hashes
            // and signatures only, kept as the tombstones are, and the
            // sizes beside a hold's signature, which go with it.
            // V30 (X-claim-origin-shown) adds a mark to each hold, no hashes
            // or names: nothing more to purge.
            15..=Self::KNOWN_THROUGH => Some(Plan {
                torrents: true,
                filter: true,
                query_log: true,
                user_data: true,
                candidates: true,
                unverified: true,
                claims: true,
            }),
            _ => None,
        }
    }
}

/// What [`Store::purge_snapshots`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PurgeReport {
    /// Snapshots deleted for age.
    pub expired: Vec<Snapshot>,
    /// Snapshots that had something purged.
    pub purged: Vec<PathBuf>,
    /// Snapshots deleted because their identify claims couldn't be checked
    /// against their terms, on two passes at least an hour apart (failing
    /// closed).
    pub unchecked: Vec<PathBuf>,
    /// Snapshots whose purge failed with an error the pass retries (never
    /// a reason to delete one), with the kind of error: each reported when
    /// it first fails and then at most once a day while it keeps failing.
    pub stuck: Vec<(PathBuf, &'static str)>,
    /// Torrents deleted from snapshots.
    pub torrents: usize,
    /// Quarantine rows ended (expired) or sealed names cleared.
    pub quarantine: usize,
    /// Logged searches deleted.
    pub query_log: usize,
    /// API keys, saved searches and collections deleted, and keys
    /// revoked.
    pub user_data: usize,
    /// Import candidates deleted from snapshots.
    pub candidates: usize,
    /// Unverified items deleted from snapshots.
    pub unverified: usize,
    /// Identify claims deleted from snapshots past their source's
    /// retention ([`claims`]).
    pub claims: usize,
    /// Purged sources whose consent record, credentials and settings were
    /// dropped from a snapshot, counted once per snapshot (SRC-14b).
    pub sources: usize,
    /// Snapshots whose pair records the pass's time ran out on: the next
    /// goes on.
    pub pairs_left: usize,
    /// Snapshots skipped or failed, and why; for the log.
    pub warnings: Vec<String>,
}

impl PurgeReport {
    /// Everything the pass met or left for the next one: its warnings, and
    /// the snapshots whose pair records it had no time for.
    pub fn unfinished(&self) -> usize {
        self.warnings.len() + self.pairs_left
    }
}

/// How far each snapshot has been checked against the live store's holds,
/// kept on the writer's [`Store`] for the life of the process. The first
/// pass after a start (or over a new or replaced file) looks up every hold
/// since the snapshot was taken; later ones only those since the last.
///
/// The second map holds, for a snapshot whose purge keeps failing with an
/// error it retries, when that was last reported and the kind reported
/// ([`PurgeReport::stuck`]). The third, for a snapshot whose claims every
/// pass that looked since found uncheckable for a lasting reason, when that
/// was first seen ([`CONFIRM_SECS`]). A pass that returns before looking
/// at any snapshot clears it. The fourth, for the one snapshot (with when
/// it was taken) a pass's time ran out on, how far the walk over what its pair
/// records are used for got ([`crate::pair_use::Follow`]): it holds them
/// all, so there's one at a time. Last, what the last pass left of the
/// deletion journal's older rows ([`Kept`]), and whether the store does one
/// pass alone ([`Store::purge_snapshots_once`]).
#[derive(Debug, Default)]
pub(crate) struct Marks(
    HashMap<PathBuf, Mark>,
    HashMap<PathBuf, (i64, &'static str)>,
    HashMap<PathBuf, Sighting>,
    Option<(PathBuf, Option<i64>, crate::pair_use::Walk)>,
    Option<Kept>,
    bool,
);

/// What a pass knew of the deletion journal's rows from before `before` that
/// it left there: a row from before it that isn't among these came after the
/// pass, from a clock set back since.
#[derive(Debug)]
pub(crate) struct Kept {
    before: i64,
    hasher: std::hash::RandomState,
    /// Hashed, as there can be many: `(hash, at)`.
    deleted: HashSet<u64>,
    gone: HashSet<String>,
}

impl Kept {
    /// After a pass that left no row from before `before`.
    fn nothing(before: i64) -> Kept {
        Kept {
            before,
            hasher: std::hash::RandomState::new(),
            deleted: HashSet::new(),
            gone: HashSet::new(),
        }
    }

    /// Dates the rows of `live` the pass didn't know `now`, there and in the
    /// journal of `conn`: every snapshot then looks them up in this pass,
    /// whenever it was taken, and none goes before the next.
    fn redate(&self, conn: &mut Connection, live: &mut Live, now: i64) -> rusqlite::Result<()> {
        let deleted: Vec<usize> = (live.deleted.iter().enumerate())
            .filter(|(_, row)| row.1 < self.before && !self.knows(row))
            .map(|(i, _)| i)
            .collect();
        let gone: Vec<String> = (live.gone_keys.iter())
            .filter(|k| crate::pair_use::gone_at(k) < self.before && !self.gone.contains(*k))
            .cloned()
            .collect();
        if deleted.is_empty() && gone.is_empty() {
            return Ok(());
        }
        let tx = crate::begin_write(conn)?;
        for &i in &deleted {
            let (hash, at) = &live.deleted[i];
            tx.prepare_cached("UPDATE snapshot_deletions SET at = ?3 WHERE hash = ?1 AND at = ?2")?
                .execute(params![&hash[..], at, now])?;
        }
        let mut dated = Vec::new();
        for k in &gone {
            dated.push(crate::pair_use::redate_gone(&tx, k, now)?);
        }
        let values = crate::pair_use::gone(&tx)?;
        tx.commit()?;
        for i in deleted {
            live.deleted[i].1 = now;
        }
        for k in &gone {
            live.gone_keys.remove(k);
        }
        live.gone_keys.extend(dated);
        live.gone = values;
        Ok(())
    }

    /// Deletes the journal's rows from before `before` in `conn`, but for
    /// those the pass didn't know.
    fn let_go(&self, conn: &mut Connection, before: i64) -> rusqlite::Result<()> {
        let tx = crate::begin_write(conn)?;
        {
            let mut old = tx.prepare("SELECT hash, at FROM snapshot_deletions WHERE at < ?1")?;
            let rows: Vec<([u8; 20], i64)> = old
                .query_map([before], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let mut delete = tx.prepare("DELETE FROM snapshot_deletions WHERE hash = ?1")?;
            for row in rows.iter().filter(|row| self.settled(row)) {
                delete.execute([&row.0[..]])?;
            }
        }
        let keys = crate::pair_use::gone_keys(&tx, before)?;
        let settled = keys.iter().filter(|k| self.settled_gone(k));
        crate::pair_use::drop_gone_keys(&tx, settled, before)?;
        tx.commit()
    }

    fn knows(&self, row: &([u8; 20], i64)) -> bool {
        use std::hash::BuildHasher;
        self.deleted.contains(&self.hasher.hash_one(row))
    }

    /// Whether the pass knew a row, or it's dated since.
    fn settled(&self, row: &([u8; 20], i64)) -> bool {
        row.1 >= self.before || self.knows(row)
    }

    fn settled_gone(&self, key: &String) -> bool {
        crate::pair_use::gone_at(key) >= self.before || self.gone.contains(key)
    }
}

/// When a lasting error was first seen: the wall clock, which can step,
/// and the monotonic clock the one-hour wait is measured on.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Sighting {
    at: i64,
    mono: Instant,
}

#[derive(Debug, Clone, Copy)]
struct Mark {
    /// The file it was for: another time means another file.
    taken_at: Option<i64>,
    /// The `now` of the last complete pass.
    through: i64,
    /// The `now` of the last full pass.
    full_at: i64,
}

impl Marks {
    /// The `now` of `snap`'s last complete pass; the lowest there is for
    /// none, or one ahead of the clock, which says nothing.
    fn through(&self, snap: &Snapshot, now: i64) -> i64 {
        (self.0.get(&snap.path))
            .filter(|m| m.taken_at == snap.taken_at && m.through <= now)
            .map_or(i64::MIN, |m| m.through)
    }

    /// The oldest hold recorded at or after which `snap` still needs a
    /// lookup at `now`, and whether that's a full pass.
    fn since(&self, snap: &Snapshot, now: i64) -> (i64, bool) {
        // A time ahead of the clock says nothing of when it was taken:
        // look up everything, as for an unknown one.
        let taken = snap
            .taken_at
            .filter(|t| *t <= now)
            .map_or(i64::MIN, held_since);
        match self.0.get(&snap.path) {
            Some(m)
                if m.taken_at == snap.taken_at
                    && now >= m.through
                    && now.saturating_sub(m.full_at) < FULL_EVERY =>
            {
                (taken.max(m.through.saturating_sub(RECHECK_MARGIN)), false)
            }
            _ => (taken, true),
        }
    }
}

/// What the live store holds, read once per tick.
struct Live {
    /// The deletion journal: hashes the store deleted, with when.
    deleted: Vec<([u8; 20], i64)>,
    /// Quarantined hashes that have a sealed name.
    sealed: HashSet<[u8; 20]>,
    /// Quarantined hashes, with a sealed name or without.
    quarantined: HashSet<[u8; 20]>,
    /// Hashes you confirmed or reported as CS-1: looked up in every pass,
    /// whenever they were recorded. Few, and `add_cs_hashes` keeps an
    /// imported entry's old time when you report it.
    reported: Vec<[u8; 20]>,
    /// The other holds (imported CS-1 entries, tombstones, quarantine)
    /// with when they were recorded.
    held: Vec<([u8; 20], i64)>,
    /// The oldest logged search, `(at, id)`; `None` when the log is
    /// empty (cleared, or never on).
    oldest_query: Option<(i64, i64)>,
    /// Per table in [`USER_TABLES`]: the highest id it has issued
    /// (`sqlite_sequence`) and the ids it holds.
    user_ids: Vec<(i64, HashSet<i64>)>,
    /// Revoked API keys and feed tokens, by the key's own prefix and hash,
    /// and when.
    revoked: HashMap<(Raw, Raw), i64>,
    /// Purged sources (SRC-14b): the plugin and when its purge ended
    /// (`sources.purged.<plugin>`). Few, so every pass reads them all.
    purged_sources: Vec<(String, i64)>,
    /// Purged network tiers and remote workers' Insights rows ([`purges`]).
    records: purges::Records,
    /// Identify sources' recorded terms and the retention clock.
    terms: claims::LiveTerms,
    /// When the store last came from a restore
    /// ([`crate::pair_use::RESTORED_KEY`]).
    restored: Option<i64>,
    /// The lookup values of pair records its sweeps dropped, with when
    /// ([`crate::pair_use::gone`]): the journal's too, but never hashes.
    gone: Vec<([u8; 20], i64)>,
    gone_keys: HashSet<String>,
    /// Its pair records' key at work, if it can use them.
    lookups: Option<crate::pair_key::Lookups>,
}

/// V10 tables with AUTOINCREMENT ids whose deleted rows a snapshot loses.
/// Deleting a saved search also takes its alerts and feed tokens
/// (`ON DELETE CASCADE`).
const USER_TABLES: [&str; 3] = ["api_keys", "saved_searches", "collections"];

impl Live {
    /// Holds recorded before `since` (other than `reported`) aren't read.
    ///
    /// The writer's store has the newest schema; a rollback's may be older
    /// (one rolled back already). A table its schema lacks reads as empty,
    /// as it never recorded anything there, except the query log: one the
    /// store never had says nothing of what a snapshot's should lose.
    ///
    /// `own` is the store's own pair key, if it was given one.
    fn read(
        conn: &Connection,
        since: i64,
        own: Option<&crate::pair_key::PairKey>,
    ) -> rusqlite::Result<Live> {
        let hash = |h: Vec<u8>| <[u8; 20]>::try_from(h).ok();
        let mut deleted = Vec::new();
        if has_table(conn, "snapshot_deletions")? {
            let mut stmt = conn.prepare("SELECT hash, at FROM snapshot_deletions")?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, i64>(1)?)))?;
            for row in rows {
                let (h, at) = row?;
                deleted.extend(hash(h).map(|h| (h, at)));
            }
        }
        let mut sealed = HashSet::new();
        let mut quarantined = HashSet::new();
        let mut reported = Vec::new();
        let mut held = Vec::new();
        // V4 adds cs_hashes, tombstones and quarantine together.
        if has_table(conn, "cs_hashes")? {
            Self::read_holds(
                conn,
                since,
                (&mut sealed, &mut quarantined),
                &mut reported,
                &mut held,
            )?;
        }
        let oldest_query = if has_table(conn, "query_log")? {
            conn.query_row(
                "SELECT at, id FROM query_log ORDER BY at, id LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
        } else {
            // Before every row: nothing goes.
            Some((i64::MIN, i64::MIN))
        };
        let mut user_ids = Vec::with_capacity(USER_TABLES.len());
        // V10 adds them together; without them none goes (see `purge_one`).
        if has_table(conn, "api_keys")? {
            for table in USER_TABLES {
                let seq: i64 = conn
                    .query_row(
                        "SELECT seq FROM sqlite_sequence WHERE name = ?1",
                        [table],
                        |r| r.get(0),
                    )
                    .optional()?
                    .unwrap_or(0);
                let mut stmt = conn.prepare(&format!("SELECT id FROM {table}"))?;
                let ids = stmt
                    .query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<HashSet<i64>>>()?;
                user_ids.push((seq, ids));
            }
        }
        let revoked = if has_table(conn, "api_keys")? {
            let mut stmt = conn.prepare(
                "SELECT prefix, hash, revoked_at FROM api_keys WHERE revoked_at IS NOT NULL",
            )?;
            stmt.query_map([], |r| {
                let key = (r.get_ref(0)?.into(), r.get_ref(1)?.into());
                Ok((key, r.get(2)?))
            })?
            .collect::<rusqlite::Result<_>>()?
        } else {
            HashMap::new()
        };
        let purged_sources = purged_sources(conn)?;
        let records = purges::Records::read(conn)?;
        let terms = claims::LiveTerms::read(conn)?;
        let restored = if has_table(conn, "settings")? {
            purges::integer_setting(conn, crate::pair_use::RESTORED_KEY)?
        } else {
            None
        };
        let (gone, gone_keys) = if has_table(conn, "settings")? {
            let keys = crate::pair_use::gone_keys(conn, i64::MAX)?;
            (crate::pair_use::gone(conn)?, keys.into_iter().collect())
        } else {
            Default::default()
        };
        Ok(Live {
            deleted,
            sealed,
            quarantined,
            reported,
            held,
            oldest_query,
            user_ids,
            revoked,
            purged_sources,
            records,
            terms,
            restored,
            gone,
            gone_keys,
            lookups: crate::pair_key::lookups_of(conn, own)?,
        })
    }

    /// Deletes the journal's rows from before `before` in `conn`: those
    /// read, so none that came since.
    fn let_go(&self, conn: &mut Connection, before: i64) -> rusqlite::Result<()> {
        let old = |at: i64| at < before;
        if !(self.deleted.iter().any(|(_, at)| old(*at))
            || (self.gone_keys.iter()).any(|k| old(crate::pair_use::gone_at(k))))
        {
            return Ok(());
        }
        let tx = crate::begin_write(conn)?;
        {
            let mut delete =
                tx.prepare_cached("DELETE FROM snapshot_deletions WHERE hash = ?1 AND at = ?2")?;
            for (hash, at) in self.deleted.iter().filter(|(_, at)| old(*at)) {
                delete.execute(params![&hash[..], at])?;
            }
        }
        crate::pair_use::drop_gone_keys(&tx, self.gone_keys.iter(), before)?;
        tx.commit()
    }

    fn read_holds(
        conn: &Connection,
        since: i64,
        (sealed, quarantined): (&mut HashSet<[u8; 20]>, &mut HashSet<[u8; 20]>),
        reported: &mut Vec<[u8; 20]>,
        held: &mut Vec<([u8; 20], i64)>,
    ) -> rusqlite::Result<()> {
        let hash = |h: Vec<u8>| <[u8; 20]>::try_from(h).ok();
        let mut stmt = conn.prepare("SELECT hash, sealed IS NOT NULL FROM quarantine")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, bool>(1)?)))?;
        for row in rows {
            let (h, named) = row?;
            if let Some(h) = hash(h) {
                quarantined.insert(h);
                if named {
                    sealed.insert(h);
                }
            }
        }
        let mut stmt = conn.prepare("SELECT hash FROM cs_hashes WHERE origin != ?1")?;
        for h in stmt.query_map([IMPORTED], |r| r.get::<_, Vec<u8>>(0))? {
            reported.extend(hash(h?));
        }
        let mut stmt = conn.prepare(
            "SELECT hash, added_at FROM cs_hashes WHERE origin = ?2 AND added_at >= ?1
             UNION ALL SELECT hash, at FROM tombstones WHERE at >= ?1
             UNION ALL SELECT hash, at FROM quarantine WHERE at >= ?1",
        )?;
        let rows = stmt.query_map(params![since, IMPORTED], |r| {
            Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (h, at) = row?;
            held.extend(hash(h).map(|h| (h, at)));
        }
        // What's under a held hash's partner goes as what's under the hash.
        // V26 keeps the pairs keyed (`swarm_pair_keys`, the install's key);
        // V19 to V25, `swarm_pairs`.
        let sql = if has_table(conn, "swarm_pair_keys")? {
            Some("SELECT pair_open(?1, sealed) FROM swarm_pair_keys WHERE k = pair_k(?1)")
        } else if has_table(conn, "swarm_pairs")? {
            Some(
                "SELECT v2 FROM swarm_pairs WHERE v1 = ?1
                 UNION SELECT v1 FROM swarm_pairs WHERE v2 = ?1",
            )
        } else {
            None
        };
        if let Some(sql) = sql {
            let mut stmt = conn.prepare_cached(sql)?;
            let mut partners = |h: &[u8; 20]| -> rusqlite::Result<Vec<[u8; 20]>> {
                let rows = stmt.query_map([&h[..]], |r| r.get::<_, Vec<u8>>(0))?;
                let mut out = Vec::new();
                for p in rows {
                    out.extend(hash(p?));
                }
                Ok(out)
            };
            for i in 0..reported.len() {
                let h = reported[i];
                reported.extend(partners(&h)?);
            }
            for i in 0..held.len() {
                let (h, at) = held[i];
                held.extend(partners(&h)?.into_iter().map(|p| (p, at)));
            }
        }
        Ok(())
    }
}

impl Store {
    /// Deletes snapshots past [`RETAIN_SECS`] and purges the rest the way
    /// [`purge_filter`](Store::purge_filter) and
    /// [`delete_torrents`](Store::delete_torrents) purged the live store
    /// (see the module docs). Run it on the purge tick, with the same
    /// `now` and `hits_before`.
    ///
    /// Best effort: a snapshot that can't be read or purged is left as it
    /// was and named in the report's warnings. A no-op for an in-memory
    /// store or a read-only connection.
    pub fn purge_snapshots(&mut self, now: i64, hits_before: i64) -> PurgeReport {
        self.purge_snapshots_at(now, hits_before, Instant::now())
    }

    /// One pass by a store opened for it, beside the writer's: it looks up
    /// everything, but lets nothing of the deletion journal go. Only the
    /// writer's passes know which of its rows came late ([`Kept`]).
    pub fn purge_snapshots_once(&mut self, now: i64, hits_before: i64) -> PurgeReport {
        self.snapshot_marks.5 = true;
        let report = self.purge_snapshots(now, hits_before);
        self.snapshot_marks.5 = false;
        report
    }

    /// [`purge_snapshots`](Store::purge_snapshots) with the monotonic clock
    /// given: what a lasting error's one-hour wait is measured on, so a
    /// wall clock that steps forward can't shorten it. Tests set it.
    pub(crate) fn purge_snapshots_at(
        &mut self,
        now: i64,
        hits_before: i64,
        mono: Instant,
    ) -> PurgeReport {
        let mut report = PurgeReport::default();
        let Some(db) = self.path.clone() else {
            return report;
        };
        // This pass's own failed time restores, reported per snapshot.
        let restore_failed = RestoreFailed::new(None);
        // Whether a snapshot may hold a deletion this pass didn't
        // scrub: then the journal rows it read stay.
        let mut blocked = false;
        // A backup can begin after the scan below, holding the store as it
        // was then: a deletion recorded since may be in it, so only rows
        // older than this are acknowledged.
        let cutoff = now.saturating_sub(RECHECK_MARGIN);
        // A backup being written holds the store as it was when it began,
        // and is purged once finished: the journal stays meanwhile. One a
        // backup left part-way is deleted. Scanned before the listing, so
        // one finished meanwhile is listed.
        // Held for the pass on Windows, so the folder the backups are
        // listed in stays the one they're purged and deleted in.
        let pinned = backups::pin(&backups::folder(&db));
        let backups_listed = match pinned
            .as_ref()
            .map_err(io_copy)
            .and_then(|_| backups::clear_partials(&db))
        {
            Ok(partials) => {
                for partial in partials {
                    match partial {
                        backups::Partial::Busy => blocked = true,
                        backups::Partial::Removed(path) => report.warnings.push(format!(
                            "deleted {}, left by a backup that stopped part-way",
                            path.display()
                        )),
                        backups::Partial::Failed(path, e) => {
                            blocked = true;
                            report.warnings.push(format!(
                                "deleting {}, left by a backup that stopped part-way, \
                                 failed: {e}",
                                path.display()
                            ));
                        }
                    }
                }
                true
            }
            Err(e) => {
                blocked = true;
                report.warnings.push(format!(
                    "listing the backups in {} failed: {e}",
                    backups::folder(&db).display()
                ));
                false
            }
        };
        #[cfg(test)]
        if let Some(hook) = AFTER_SCAN.take() {
            hook();
        }
        let all = match list(&db) {
            Ok(mut all) => {
                // The backups in the default folder go with them; one that
                // can't be listed may hold a deletion, so the journal stays.
                if backups_listed {
                    match backups::list_all(&db) {
                        Ok((b, unread)) => {
                            all.extend(b);
                            for (path, e) in unread {
                                blocked = true;
                                report.warnings.push(format!(
                                    "reading the backup {} failed: {e}",
                                    path.display()
                                ));
                            }
                        }
                        Err(e) => {
                            blocked = true;
                            report.warnings.push(format!(
                                "listing the backups in {} failed: {e}",
                                backups::folder(&db).display()
                            ));
                        }
                    }
                }
                all
            }
            Err(e) => {
                report
                    .warnings
                    .push(format!("listing the store's snapshots failed: {e}"));
                // Looked at no snapshot: forget every sighting (as below).
                self.snapshot_marks.2.clear();
                return report;
            }
        };
        // One ahead of the clock says nothing, now or once the clock has
        // caught up with it: what's journalled until then may be dated
        // before it.
        self.snapshot_marks
            .0
            .retain(|path, m| m.through <= now && all.iter().any(|s| &s.path == path));
        self.snapshot_marks
            .1
            .retain(|path, _| all.iter().any(|s| &s.path == path));
        self.snapshot_marks
            .2
            .retain(|path, _| all.iter().any(|s| &s.path == path));
        // An unpurged copy an interrupted rollback left: no rollback runs
        // while the store is open.
        for (path, e) in remove_stale_stages(&db) {
            blocked = true;
            report.warnings.push(format!(
                "deleting {}, left by an interrupted rollback, failed: {e}",
                path.display()
            ));
        }
        let mut keep = Vec::new();
        // Snapshots dated ahead of the clock, redated to now this pass.
        let mut redated = HashSet::new();
        for mut snap in all {
            // A time ahead of the clock (taken while it ran fast, say before
            // NTP synced) would keep the file past 90 days: it's redated to
            // now, so it expires 90 days after it was first seen.
            if snap.taken_at.is_some_and(|t| t > now) && set_modified(&snap.path, now).is_ok() {
                self.snapshot_marks.0.remove(&snap.path);
                snap.taken_at = Some(now);
                redated.insert(snap.path.clone());
            }
            if snap.expires_at().is_some_and(|at| now < at) {
                keep.push(snap);
                continue;
            }
            if snap.taken_at.is_none() {
                match std::fs::metadata(&snap.path) {
                    // Can't be looked at now (or gone): next pass, which
                    // must then see a lasting error afresh.
                    Err(e) => {
                        self.snapshot_marks.2.remove(&snap.path);
                        if e.kind() != std::io::ErrorKind::NotFound {
                            blocked = true;
                            report.warnings.push(format!(
                                "reading the snapshot {} failed: {e}",
                                snap.path.display()
                            ));
                        }
                        continue;
                    }
                    // The safe bound for a time that can't be read: the
                    // file can't be shown to be inside the window, and
                    // keeping it would keep what it holds past the
                    // journal's 91 days.
                    Ok(_) => report.warnings.push(format!(
                        "the snapshot {} has no readable modification time, so its age is \
                         unknown; it's deleted as if {RETAIN_DAYS} days old",
                        snap.path.display()
                    )),
                }
            }
            self.snapshot_marks.0.remove(&snap.path);
            let (gone, failed) = remove_any(&snap);
            for (path, e) in failed {
                blocked = true;
                report.warnings.push(format!(
                    "deleting the expired snapshot file {} failed: {e}",
                    path.display()
                ));
            }
            if gone {
                report.expired.push(snap);
            }
        }
        // A purge older than every snapshot it could match is done with.
        for prefix in [crate::sources::PURGED_KEY, imports::REMOVED_KEY] {
            if let Err(e) = self.conn.execute(
                "DELETE FROM settings
                 WHERE key LIKE ?1 AND typeof(value) = 'integer' AND value < ?2",
                params![format!("{prefix}%"), now.saturating_sub(JOURNAL_SECS)],
            ) {
                report
                    .warnings
                    .push(format!("dropping old purge records failed: {e}"));
            }
        }
        // A walk left for a snapshot that's gone, or replaced, is dropped.
        if let Some((path, taken_at, _)) = &self.snapshot_marks.3
            && !(keep.iter()).any(|s| s.path == *path && s.taken_at == *taken_at)
        {
            self.snapshot_marks.3 = None;
        }
        // A redated snapshot's real time is unknown: everything is looked
        // up in it this pass.
        let since_for = |marks: &Marks, s: &Snapshot| {
            if redated.contains(&s.path) {
                (i64::MIN, true)
            } else {
                marks.since(s, now)
            }
        };
        let Some(since) = keep
            .iter()
            .map(|s| since_for(&self.snapshot_marks, s).0)
            .min()
        else {
            // No snapshot left to hold a deletion, unless an unlink failed.
            self.snapshot_marks.2.clear();
            if self.snapshot_marks.5 {
                return report;
            }
            let before = if blocked {
                now.saturating_sub(JOURNAL_SECS)
            } else {
                cutoff
            };
            let cleared = match &self.snapshot_marks.4 {
                // A backup under way may need what came late.
                Some(known) if blocked => known.let_go(&mut self.conn, before),
                _ => self
                    .conn
                    .execute("DELETE FROM snapshot_deletions WHERE at < ?1", [before])
                    .and_then(|_| crate::pair_use::drop_gone(&self.conn, before)),
            };
            match cleared {
                Ok(()) if !blocked => self.snapshot_marks.4 = Some(Kept::nothing(before)),
                Ok(()) => {}
                Err(e) => report
                    .warnings
                    .push(format!("clearing snapshot deletion evidence failed: {e}")),
            }
            return report;
        };
        let mut live = match Live::read(&self.conn, since, self.config.pair_key.as_ref()) {
            Ok(l) => l,
            Err(e) => {
                report.warnings.push(format!(
                    "reading held hashes for the snapshot purge failed: {e}"
                ));
                // This pass looked at no snapshot: a lasting error must be
                // seen again by passes that do (failing toward keeping).
                self.snapshot_marks.2.clear();
                return report;
            }
        };
        // A row dated before the last pass that it didn't know may have been
        // looked up in no snapshot. Before the journal's old rows go, as it
        // can be dated as old as those. If it can't be dated again, nothing
        // goes this pass.
        let known = self.snapshot_marks.4.take();
        if let Some(known) = &known
            && let Err(e) = known.redate(&mut self.conn, &mut live, now)
        {
            blocked = true;
            (report.warnings).push(format!("dating late deletion evidence failed: {e}"));
        } else if !self.snapshot_marks.5 {
            // Those no snapshot can match any more.
            let old = now.saturating_sub(JOURNAL_SECS);
            if let Err(e) = live.let_go(&mut self.conn, old) {
                report.warnings.push(format!(
                    "dropping old snapshot deletion evidence failed: {e}"
                ));
            }
        }
        // One time budget for the claims deletes across the pass, drawn down
        // only by them (the other purges have their own, below); and a
        // different snapshot first each hour, so a backlog in one can't
        // starve the rest.
        let budget = std::cell::Cell::new(claims::PASS_BUDGET);
        let limit = claims::Limit {
            rows: claims::MAX_PER_PASS,
            budget: &budget,
        };
        // The source, tier and worker purges have a budget of their own,
        // so they never take the claims' time.
        let purge_budget = std::cell::Cell::new(purges::budget());
        let first = first_index(now, keep.len());
        keep.rotate_left(first);
        // Then the one whose walk is kept, for the others wait for it, and
        // the one checked longest ago; one that keeps failing goes last.
        keep.sort_by_key(|s| {
            let marks = &self.snapshot_marks;
            let rank = match &marks.3 {
                Some((path, ..)) if *path == s.path => 0,
                _ if marks.1.contains_key(&s.path) => 2,
                _ => 1,
            };
            (rank, marks.through(s, now))
        });
        // Those whose time decides how far the journal is let go.
        let mut holding: Vec<Snapshot> = keep.clone();
        for snap in keep {
            let (since, full) = since_for(&self.snapshot_marks, &snap);
            // When this snapshot's claims were first found uncheckable, if
            // every pass that looked since found them so: any other
            // outcome now resets it.
            let lasting = self.snapshot_marks.2.remove(&snap.path);
            let failed = Some(&restore_failed);
            // Taken before anything can pass this snapshot over: the others
            // wait while a walk is kept.
            let own = (self.snapshot_marks.3.as_ref()).is_some_and(|(p, ..)| *p == snap.path);
            let kept = if own {
                self.snapshot_marks.3.take()
            } else {
                None
            };
            // On Windows, a backup's folder is held while it's purged.
            let _held = match snap.kind {
                Kind::Backup => match backups::pin(snap.path.parent().unwrap_or(&snap.path)) {
                    Ok(held) => held,
                    Err(e) => {
                        report.warnings.push(format!(
                            "reading the backup {} failed: {e}",
                            snap.path.display()
                        ));
                        continue;
                    }
                },
                Kind::PreMigration { .. } | Kind::BeforeRollback => None,
            };
            let walk = std::cell::RefCell::new(kept.map(|(.., walk)| walk));
            let outcome = purge_one(
                &snap,
                &live,
                since,
                now,
                hits_before,
                None,
                Some(&self.conn),
                Some(Hourly {
                    limit,
                    failed: &restore_failed,
                    purges: &purge_budget,
                    walk: &walk,
                    wait: self.snapshot_marks.3.is_some(),
                }),
            );
            note_restore(&snap.path, &restore_failed, &mut report);
            match outcome {
                // Not purged, so no mark; and never purged by this build,
                // so it doesn't hold the journal back (see the module docs).
                Ok(Outcome::Skipped(why, newer)) => {
                    holding.retain(|s| s.path != snap.path);
                    report.warnings.push(why);
                    // A newer schema this build can't purge may still hold
                    // stamped claims: they go by their retention all the
                    // same, or, when they can't be checked, the snapshot
                    // goes. Any other error is tried again next pass.
                    if newer {
                        let checked = purge_claims_only(
                            &snap.path,
                            &live.terms,
                            now,
                            Some(limit),
                            false,
                            failed,
                        );
                        note_restore(&snap.path, &restore_failed, &mut report);
                        match checked {
                            Ok(Some((n, left))) => {
                                self.snapshot_marks.1.remove(&snap.path);
                                report.claims += n;
                                if n > 0 {
                                    report.purged.push(snap.path.clone());
                                }
                                if left {
                                    report.warnings.push(claims_left(&snap.path));
                                }
                            }
                            Ok(None) => {
                                self.snapshot_marks.1.remove(&snap.path);
                            }
                            Err(e) if claims::persistent(&e) => {
                                // A newer schema never holds the journal.
                                let why = e.to_string();
                                let marks = &mut self.snapshot_marks;
                                let at = (lasting, now, mono);
                                let why = (why.as_str(), Lasting::of(&snap));
                                blocked |= unchecked(marks, &snap, at, why, false, &mut report);
                            }
                            Err(e) => {
                                report.warnings.push(format!(
                                    "dropping expired identify claims from the snapshot {} \
                                     failed (it's tried again next pass): {e}",
                                    snap.path.display()
                                ));
                                let kind = error_kind(&e);
                                stuck(
                                    &mut self.snapshot_marks.1,
                                    &snap.path,
                                    kind,
                                    now,
                                    &mut report,
                                );
                            }
                        }
                    } else {
                        self.snapshot_marks.1.remove(&snap.path);
                    }
                    continue;
                }
                Ok(Outcome::ClaimsUnchecked(why)) => {
                    self.snapshot_marks.0.remove(&snap.path);
                    let marks = &mut self.snapshot_marks;
                    let at = (lasting, now, mono);
                    let why = (why.as_str(), Lasting::of(&snap));
                    match unchecked(marks, &snap, at, why, true, &mut report) {
                        true => blocked = true,
                        // Deleted.
                        false => holding.retain(|s| s.path != snap.path),
                    }
                    continue;
                }
                Ok(Outcome::Unopenable(why)) => {
                    self.snapshot_marks.0.remove(&snap.path);
                    let marks = &mut self.snapshot_marks;
                    let at = (lasting, now, mono);
                    let why = (why.as_str(), Lasting::Key);
                    match unchecked(marks, &snap, at, why, true, &mut report) {
                        true => blocked = true,
                        // Deleted.
                        false => holding.retain(|s| s.path != snap.path),
                    }
                    continue;
                }
                Ok(Outcome::Unchanged) => {}
                Ok(Outcome::Purged(n)) => {
                    report.torrents += n.torrents;
                    report.quarantine += n.quarantine;
                    report.query_log += n.query_log;
                    report.user_data += n.user_data;
                    report.candidates += n.candidates;
                    report.unverified += n.unverified;
                    report.claims += n.claims;
                    report.sources += n.sources;
                    if n.claims_left {
                        report.warnings.push(claims_left(&snap.path));
                    }
                    if n.purges_left {
                        report.warnings.push(format!(
                            "the snapshot {} holds records of a purge this pass's time ran out \
                             on ({} s); the next pass goes on",
                            snap.path.display(),
                            purges::PASS_BUDGET.as_secs()
                        ));
                    }
                    if !n.pairs_only {
                        report.purged.push(snap.path.clone());
                    }
                    if n.pairs_left {
                        // Its mark stays, so the journal keeps what it still
                        // needs, and its walk goes on in the next pass.
                        report.pairs_left += 1;
                        if let Some(walk) = walk.into_inner() {
                            self.snapshot_marks.3 = Some((snap.path.clone(), snap.taken_at, walk));
                        }
                        self.snapshot_marks.1.remove(&snap.path);
                        continue;
                    }
                }
                Err(e) => {
                    report.warnings.push(format!(
                        "purging the snapshot {} failed (it was left as it was): {e}",
                        snap.path.display()
                    ));
                    let kind = error_kind(&e);
                    stuck(
                        &mut self.snapshot_marks.1,
                        &snap.path,
                        kind,
                        now,
                        &mut report,
                    );
                    continue;
                }
            }
            self.snapshot_marks.1.remove(&snap.path);
            let full_at = match self.snapshot_marks.0.get(&snap.path) {
                Some(m) if !full => m.full_at,
                _ => now,
            };
            self.snapshot_marks.0.insert(
                snap.path,
                Mark {
                    taken_at: snap.taken_at,
                    through: now,
                    full_at,
                },
            );
        }
        // Every snapshot that could hold them has lost the rows from before
        // its last whole pass (a late row is dated again above). One that
        // failed, or ran out of time, holds those since. A row added or
        // moved forward meanwhile (by time), or recorded since the cutoff,
        // stays.
        let cutoff = holding
            .iter()
            .map(|s| self.snapshot_marks.through(s, now))
            .fold(cutoff, |to, through| {
                to.min(through.saturating_sub(RECHECK_MARGIN))
            });
        let mut let_go = i64::MIN;
        if !blocked && !self.snapshot_marks.5 {
            match live.let_go(&mut self.conn, cutoff) {
                Ok(()) => let_go = cutoff,
                Err(e) => report.warnings.push(format!(
                    "acknowledging snapshot deletion evidence failed: {e}"
                )),
            }
        }
        // Rows a pass read but couldn't date again stay unknown.
        let before = now.saturating_sub(RECHECK_MARGIN);
        let hasher = std::hash::RandomState::new();
        let knew = known.as_ref();
        self.snapshot_marks.4 = Some(Kept {
            before,
            deleted: (live.deleted.iter())
                .filter(|row| (let_go..before).contains(&row.1))
                .filter(|row| knew.is_none_or(|k| k.settled(row)))
                .map(|row| std::hash::BuildHasher::hash_one(&hasher, row))
                .collect(),
            hasher,
            gone: (live.gone_keys.iter())
                .filter(|k| (let_go..before).contains(&crate::pair_use::gone_at(k)))
                .filter(|k| knew.is_none_or(|n| n.settled_gone(k)))
                .cloned()
                .collect(),
        });
        report
    }
}

/// The warning for a snapshot the pass's limits (its time budget, or the
/// row cap) left expired claims in.
fn claims_left(path: &Path) -> String {
    format!(
        "the snapshot {} still holds expired identify claims when this pass's limits ran \
         out ({} s of deletes, or {} rows); the next pass goes on",
        path.display(),
        claims::PASS_BUDGET.as_secs(),
        claims::MAX_PER_PASS
    )
}

/// The snapshot a pass starts at, of `n`: a different one each hour, so
/// every snapshot goes first at least once every `n` passes and a backlog
/// in one can't starve the rest of the claims budget.
fn first_index(now: i64, n: usize) -> usize {
    let n = i64::try_from(n).unwrap_or(i64::MAX).max(1);
    usize::try_from(now.div_euclid(3_600).rem_euclid(n)).unwrap_or(0)
}

/// How long a lasting error must persist, seen again on a later pass,
/// before a snapshot fails closed: a torn read on a filesystem with weak
/// locking (a share, Unraid's user shares), or two purges meeting on one
/// snapshot, can report damage that isn't there.
const CONFIRM_SECS: i64 = 3_600;

/// A snapshot whose identify claims couldn't be checked for a lasting
/// reason (`why`). Deleted only when every pass that looked found the
/// same since a first sighting at least [`CONFIRM_SECS`] earlier
/// (`lasting`, when it first did); otherwise kept, recorded and reported
/// as stuck, so the next pass decides. `at` is
/// `(lasting, now, mono)`: the wait is measured on the monotonic clock, so
/// a wall clock stepping forward can't shorten it, and a wall clock that
/// stepped back behind the first sighting starts the wait again. Whether
/// the journal must stay: a file couldn't be deleted, or `holds_journal`
/// and the snapshot was kept unscrubbed.
fn unchecked(
    marks: &mut Marks,
    snap: &Snapshot,
    (lasting, now, mono): (Option<Sighting>, i64, Instant),
    (why, what): (&str, Lasting),
    holds_journal: bool,
    report: &mut PurgeReport,
) -> bool {
    let lasting = lasting.filter(|f| f.at <= now);
    let waited = |f: &Sighting| mono.saturating_duration_since(f.mono).as_secs();
    if lasting.is_some_and(|f| waited(&f) >= CONFIRM_SECS.unsigned_abs()) {
        marks.1.remove(&snap.path);
        return drop_unchecked(snap, (why, what), report);
    }
    let first = lasting.unwrap_or(Sighting { at: now, mono });
    marks.2.insert(snap.path.clone(), first);
    let path = snap.path.display();
    report.warnings.push(match what {
        Lasting::Claims => format!(
            "the identify claims in the snapshot {path} couldn't be checked against their terms \
             ({why}); it's kept for now, and deleted if a pass an hour or more on finds the same"
        ),
        Lasting::Key => format!(
            "the backup {path} can't be opened with any key it holds ({why}); it's kept for \
             now, and deleted if a pass an hour or more on finds the same"
        ),
        Lasting::Backup => format!(
            "the backup {path} can't be purged ({why}); it's kept for now, and deleted if a \
             pass an hour or more on finds the same"
        ),
    });
    stuck(&mut marks.1, &snap.path, UNCHECKED, now, report);
    holds_journal
}

/// Why a snapshot can't be purged for a lasting reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lasting {
    /// Its identify claims can't be checked against their terms.
    Claims,
    /// A backup that no key it can reach opens ([`open_rw`]).
    Key,
    /// A backup that can't be purged for any other lasting reason.
    Backup,
}

impl Lasting {
    /// The reason a snapshot's claims can't be checked gives, for its kind.
    fn of(snap: &Snapshot) -> Lasting {
        match snap.kind {
            Kind::Backup => Lasting::Backup,
            Kind::PreMigration { .. } | Kind::BeforeRollback => Lasting::Claims,
        }
    }
}

/// The kind [`PurgeReport::stuck`] names for claims that couldn't be
/// checked.
const UNCHECKED: &str = "can't be checked";

/// Records that the purge of the snapshot at `path` failed with an error
/// of `kind` it retries, and reports it in [`PurgeReport::stuck`] at most
/// once a day while it keeps failing, so a snapshot stuck on a retried
/// error is seen by path, not only counted. A different kind from the last
/// one reported is reported at once. `warned` holds when each was last
/// reported, and its kind.
fn stuck(
    warned: &mut HashMap<PathBuf, (i64, &'static str)>,
    path: &Path,
    kind: &'static str,
    now: i64,
    report: &mut PurgeReport,
) {
    let due = warned
        .get(path)
        .is_none_or(|(at, last)| *last != kind || now < *at || now.saturating_sub(*at) >= 86_400);
    if due {
        warned.insert(path.to_path_buf(), (now, kind));
        report.stuck.push((path.to_path_buf(), kind));
    }
}

/// A short, fixed name for the kind of error, for the log.
fn error_kind(e: &crate::Error) -> &'static str {
    use rusqlite::ErrorCode as C;
    let crate::Error::Sqlite(e) = e else {
        return "other";
    };
    match e.sqlite_error_code() {
        Some(C::DatabaseBusy) => "busy",
        Some(C::DatabaseLocked) => "locked",
        Some(C::SystemIoFailure) => "I/O error",
        Some(C::DiskFull) => "disk full",
        Some(C::OutOfMemory) => "out of memory",
        Some(C::OperationInterrupted) => "interrupted",
        Some(C::CannotOpen) => "can't open",
        Some(C::ReadOnly) => "read-only",
        Some(C::PermissionDenied) => "permission denied",
        Some(C::DatabaseCorrupt | C::NotADatabase) => "damaged",
        _ => "database error",
    }
}

/// Fails closed on a snapshot whose identify claims couldn't be checked
/// or purged: it's deleted, as an expired one is, so it can't keep a claim
/// past its terms. Whether a file couldn't be deleted (the journal then
/// stays).
fn drop_unchecked(snap: &Snapshot, (why, what): (&str, Lasting), report: &mut PurgeReport) -> bool {
    let path = snap.path.display();
    report.warnings.push(match what {
        Lasting::Claims => format!(
            "the identify claims in the snapshot {path} couldn't be checked against their terms \
             ({why}); it's deleted, so it can't keep them past their retention"
        ),
        Lasting::Key => format!(
            "the backup {path} can't be opened with any key it holds ({why}); it's deleted, so \
             it can't keep what it holds past the store's purges"
        ),
        Lasting::Backup => format!(
            "the backup {path} can't be purged ({why}); it's deleted, so it can't keep what it \
             holds past the store's purges"
        ),
    });
    let (gone, failed) = remove_any(snap);
    for (path, e) in &failed {
        report.warnings.push(format!(
            "deleting the snapshot file {} failed: {e}",
            path.display()
        ));
    }
    if gone {
        report.unchecked.push(snap.path.clone());
    }
    !failed.is_empty()
}

enum Outcome {
    /// Not purged, and why; whether its schema is newer than this build's.
    Skipped(String, bool),
    /// Its identify claims couldn't be checked or purged, and why.
    ClaimsUnchecked(String),
    /// A backup no key it can reach opens, and why.
    Unopenable(String),
    Unchanged,
    Purged(Counts),
}

#[derive(Debug, Default)]
struct Counts {
    /// Purged sources whose records were dropped (SRC-14b).
    sources: usize,
    torrents: usize,
    quarantine: usize,
    query_log: usize,
    user_data: usize,
    candidates: usize,
    unverified: usize,
    claims: usize,
    /// The pass's limits (its time budget, or the row cap) stopped the
    /// claims purge with some still due.
    claims_left: bool,
    /// The pass's time budget stopped a source, tier or worker purge before
    /// its end ([`purges`]).
    purges_left: bool,
    /// It stopped the walk over what its pair records are used for.
    pairs_left: bool,
    /// Nothing was written.
    pairs_only: bool,
}

/// Deletes a snapshot and any side file SQLite left beside it: whether
/// the snapshot itself is gone, and the files that couldn't be deleted. A
/// plain unlink: overwriting first doesn't reach the old blocks on
/// copy-on-write filesystems or SSDs, so it would only cost a write of the
/// whole file.
fn remove_snapshot(path: &Path) -> (bool, Vec<(PathBuf, std::io::Error)>) {
    let mut failed = Vec::new();
    let mut remove = |p: PathBuf| match std::fs::remove_file(&p) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(e) => {
            failed.push((p, e));
            false
        }
    };
    let gone = remove(path.to_path_buf());
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut side = path.as_os_str().to_os_string();
        side.push(suffix);
        remove(PathBuf::from(side));
    }
    (gone, failed)
}

/// The same error again, for a second report of it.
fn io_copy(e: &std::io::Error) -> std::io::Error {
    std::io::Error::new(e.kind(), e.to_string())
}

/// Deletes a snapshot as [`remove_snapshot`] does, or a backup's whole
/// folder ([`backups::remove`]).
fn remove_any(snap: &Snapshot) -> (bool, Vec<(PathBuf, std::io::Error)>) {
    match snap.kind {
        Kind::Backup => backups::remove(&snap.path),
        Kind::PreMigration { .. } | Kind::BeforeRollback => remove_snapshot(&snap.path),
    }
}

/// Opens a snapshot for writing, with the store's settings and its schema
/// checked ([`crate::open::open_file`]); never creates one, so a
/// snapshot that vanished meanwhile is an error, not a new empty file.
///
/// A backup whose pair records the folder's key refuses (written under
/// another key, as after a `lodestar reset-pair-records`) opens with the key beside it in its own
/// folder ([`backups::own_key`]), which wrote them.
fn open_rw(path: &Path) -> crate::Result<Connection> {
    use crate::open::{Access, open_file, open_file_with};
    match open_file(path, Access::ReadWrite, SNAPSHOT_BUSY) {
        Err(e) if crate::pair_key::is_key_refusal(&e) => match backups::own_key(path) {
            Some(key) => open_file_with(path, Access::ReadWrite, SNAPSHOT_BUSY, Some(&key)),
            None => Err(e),
        },
        r => r,
    }
}

/// Puts a snapshot's modification time back to `at` when dropped. The
/// expiry goes by that time, and folding a WAL or purging writes the file,
/// which moves it to now: kept, the snapshot would outlive its 90 days.
/// Declared before the snapshot's connection, it runs after that closes,
/// on every way out, an early `?` included. A restore that fails is
/// recorded in `failed`, when given, for the hourly pass to report.
struct KeepTime<'a> {
    path: &'a Path,
    at: Option<i64>,
    failed: Option<&'a RestoreFailed>,
}

/// Where a [`KeepTime`] records why it couldn't put a snapshot's time
/// back; owned by the hourly pass, which reports it ([`note_restore`]).
type RestoreFailed = std::cell::Cell<Option<std::io::ErrorKind>>;

/// What only the hourly pass gives [`purge_one`]: its claims budget, and
/// where a failed time restore is recorded. A rollback's copy has neither.
#[derive(Clone, Copy)]
struct Hourly<'a> {
    limit: claims::Limit<'a>,
    failed: &'a RestoreFailed,
    /// The source, tier and worker purges' own time budget for the pass
    /// ([`purges::PASS_BUDGET`]), apart from the claims'.
    purges: &'a std::cell::Cell<Duration>,
    /// The walk over what its pair records are used for: where the last
    /// pass left it, and where this one does.
    walk: &'a std::cell::RefCell<Option<crate::pair_use::Walk>>,
    /// Another snapshot's walk is kept.
    wait: bool,
}

impl Drop for KeepTime<'_> {
    fn drop(&mut self) {
        let Some(at) = self.at else {
            return;
        };
        // Already right (nothing was written): no write, so a pass with
        // nothing to do doesn't rewrite every kept snapshot's time.
        if modified(self.path) == Some(at) {
            return;
        }
        #[cfg(test)]
        let result = if FAIL_RESTORE.get() {
            Err(std::io::Error::other("injected"))
        } else {
            set_modified(self.path, at)
        };
        #[cfg(not(test))]
        let result = set_modified(self.path, at);
        match result {
            Ok(()) => {}
            // Gone meanwhile: nothing left to keep.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                if let Some(failed) = self.failed {
                    failed.set(Some(e.kind()));
                }
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Tests: run once in the next pass on this thread, between its scan
    /// of the backups being written and its listing.
    static AFTER_SCAN: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// Tests: every [`KeepTime`] on this thread fails to restore.
    static FAIL_RESTORE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Adds a warning to `report` when restoring `path`'s time just failed:
/// the snapshot could then be kept past its 90 days, so it's said, by
/// name.
fn note_restore(path: &Path, failed: &RestoreFailed, report: &mut PurgeReport) {
    if let Some(kind) = failed.take() {
        report.warnings.push(format!(
            "the date of the snapshot {} couldn't be put back after Lodestar wrote to it \
             ({kind}); it may be kept longer than its {RETAIN_DAYS} days",
            path.display()
        ));
    }
}

/// Folds a WAL left beside a snapshot (a purge interrupted between its
/// commit and checkpoint) into the file and goes back to the rollback
/// journal, keeping the file's modification time. `lodestar rollback`
/// calls it before checking and copying a snapshot, so the copy holds the
/// purge. Whether there was a WAL to fold.
pub fn settle(path: &Path) -> crate::Result<bool> {
    let _time = KeepTime {
        path,
        at: modified(path),
        failed: None,
    };
    let conn = open_rw(path)?;
    Ok(settle_conn(&conn)?)
}

fn settle_conn(conn: &Connection) -> rusqlite::Result<bool> {
    let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Ok(false);
    }
    conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    conn.pragma_update(None, "journal_mode", "DELETE")?;
    Ok(true)
}

/// What a rollback carries into its copy from the store it replaces.
struct Carry<'a> {
    /// Deletion journal rows, merged into the copy's own journal when it
    /// has one.
    journal: &'a [([u8; 20], i64)],
    /// The store, whose holds are merged into the copy's when both have
    /// hold tables (V4+): see [`carry_holds`]. Its settings that a restore
    /// keeps as they are now go in too ([`follow`]).
    holds: &'a Connection,
}

/// Applies the live purge to one snapshot, and for a rollback's copy
/// merges `carry` into it, in one transaction.
#[allow(clippy::too_many_arguments)]
fn purge_one(
    snap: &Snapshot,
    live: &Live,
    since: i64,
    now: i64,
    hits_before: i64,
    carry: Option<&Carry<'_>>,
    store: Option<&Connection>,
    hourly: Option<Hourly<'_>>,
) -> crate::Result<Outcome> {
    let limit = hourly.map(|h| h.limit);
    // The expiry goes by the modification time: whatever happens below,
    // it stays the time the snapshot was taken.
    let _time = KeepTime {
        path: &snap.path,
        at: snap.taken_at,
        failed: hourly.map(|h| h.failed),
    };
    let mut conn = match open_rw(&snap.path) {
        // A schema this build doesn't define can't be checked: it fails
        // closed, as a damaged one does.
        Err(e @ crate::Error::SchemaMismatch(_)) => {
            return Ok(Outcome::ClaimsUnchecked(e.to_string()));
        }
        // A backup that no key it can reach opens can never be purged:
        // it fails closed too.
        Err(e) if snap.kind == Kind::Backup && crate::pair_key::is_key_refusal(&e) => {
            return Ok(Outcome::Unopenable(e.to_string()));
        }
        conn => conn?,
    };
    // A WAL left by an interrupted purge goes first, so it's either
    // folded in or nothing is written.
    settle_conn(&conn)?;
    let has_migrations = has_table(&conn, "schema_migrations")?;
    let version: Option<i64> = if has_migrations {
        conn.query_row("SELECT max(version) FROM schema_migrations", [], |r| {
            r.get(0)
        })?
    } else {
        None
    };
    let Some(plan) = version.and_then(Plan::for_version) else {
        let held = version.map_or_else(|| "no schema version".into(), |v| format!("schema v{v}"));
        return Ok(Outcome::Skipped(
            format!(
                "the snapshot {} holds {held}, which this version doesn't know how to purge; \
                 it's left as it is, but for identify claims past their retention, and deleted \
                 when it's {RETAIN_DAYS} days old",
                snap.path.display()
            ),
            version.is_some_and(|v| v > Plan::KNOWN_THROUGH),
        ));
    };

    // Look first, so a snapshot with nothing to purge isn't written (nor
    // its modification time touched).
    let mut ids = BTreeSet::new();
    let mut candidates = BTreeSet::new();
    let mut unverified = BTreeSet::new();
    if plan.torrents {
        // `since` is no earlier than a day before the snapshot was taken:
        // a hash deleted before that and fetched again stays in it.
        let recent = (live.held.iter().chain(&live.deleted)).filter(|(_, at)| *at >= since);
        let mut find = plan
            .candidates
            .then(|| conn.prepare(CANDIDATE_BY_HASH))
            .transpose()?;
        let mut find_unverified = plan
            .unverified
            .then(|| conn.prepare(UNVERIFIED_BY_HASH))
            .transpose()?;
        for h in live.reported.iter().chain(recent.map(|(h, _)| h)) {
            ids.extend(crate::find_any(&conn, std::iter::once(InfoHash(*h)))?);
            if let Some(stmt) = &mut find {
                for c in stmt.query_map([&h[..]], |r| r.get::<_, Vec<u8>>(0))? {
                    candidates.insert(c?);
                }
            }
            if let Some(stmt) = &mut find_unverified {
                for id in stmt.query_map([&h[..]], |r| r.get::<_, i64>(0))? {
                    unverified.insert(id?);
                }
            }
        }
    }
    let mut unsealed = Vec::new();
    let (mut expiring, mut hits) = (0i64, 0i64);
    if plan.filter {
        let mut stmt = conn.prepare("SELECT hash FROM quarantine WHERE sealed IS NOT NULL")?;
        for h in stmt.query_map([], |r| r.get::<_, Vec<u8>>(0))? {
            let h = h?;
            let h20 = <[u8; 20]>::try_from(h.as_slice()).ok();
            if !h20.is_some_and(|h| live.sealed.contains(&h)) {
                let held = h20.is_some_and(|h| live.quarantined.contains(&h));
                unsealed.push((h, held));
            }
        }
        drop(stmt);
        // A kept hold's signature stays only while the store holds its
        // hash (`hold_sig`): one the store doesn't hold loses it.
        if crate::hold_sig::has_column(&conn)? {
            let mut stmt = conn.prepare(&format!(
                "SELECT hash FROM quarantine
                 WHERE sealed IS NULL AND sig IS NOT NULL AND {}",
                crate::filter::kept_hold_sql("rule")
            ))?;
            for h in stmt.query_map([], |r| r.get::<_, Vec<u8>>(0))? {
                let h = h?;
                let h20 = <[u8; 20]>::try_from(h.as_slice()).ok();
                if !h20.is_some_and(|h| live.quarantined.contains(&h)) {
                    unsealed.push((h, false));
                }
            }
        }
        expiring = conn.query_row(
            &format!(
                "SELECT count(*) FROM quarantine WHERE expires_at <= ?1
                 AND (NOT {} OR sealed IS NOT NULL)",
                crate::filter::kept_hold_sql("rule")
            ),
            [now],
            |r| r.get(0),
        )?;
        hits = conn.query_row(
            "SELECT count(*) FROM filter_hits WHERE at < ?1",
            [hits_before],
            |r| r.get(0),
        )?;
    }
    // Rows before the live log's oldest (all of them if it's empty).
    let (log_at, log_id) = live.oldest_query.unwrap_or((i64::MAX, i64::MAX));
    let logged = if plan.query_log {
        conn.query_row(
            "SELECT count(*) FROM query_log WHERE (at, id) < (?1, ?2)",
            [log_at, log_id],
            |r| r.get::<_, i64>(0),
        )?
    } else {
        0
    };
    // Deleted by id, and revoked since.
    let mut gone_user: Vec<(&str, i64)> = Vec::new();
    let mut revoke = Vec::new();
    if plan.user_data {
        for (table, (seq, held)) in USER_TABLES.iter().zip(&live.user_ids) {
            let mut stmt = conn.prepare(&format!("SELECT id FROM {table} WHERE id <= ?1"))?;
            for id in stmt.query_map([seq], |r| r.get::<_, i64>(0))? {
                let id = id?;
                if !held.contains(&id) {
                    gone_user.push((table, id));
                }
            }
        }
        let mut stmt =
            conn.prepare("SELECT id, prefix, hash FROM api_keys WHERE revoked_at IS NULL")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let key = (r.get_ref(1)?.into(), r.get_ref(2)?.into());
            if let Some(at) = live.revoked.get(&key) {
                revoke.push((r.get::<_, i64>(0)?, *at));
            }
        }
    }
    // Revoked keys a rollback's copy never held: it takes their rows, so a
    // later rollback to a copy that does hold one still revokes it.
    let revoked_rows = match carry {
        Some(c) if plan.user_data && has_table(c.holds, "api_keys")? => {
            revoked_rows(&conn, c.holds)?
        }
        _ => Vec::new(),
    };
    // The alerts both hold whose settings differ.
    let alerts = match carry {
        Some(c) if plan.user_data && has_table(c.holds, "saved_searches")? => changed_alerts(
            &conn,
            c.holds,
            version.is_some_and(|v| v < crate::settings_class::V0_6_0),
        )?,
        _ => Vec::new(),
    };
    // Journal rows the snapshot lacks, or holds at an older time.
    let mut journal = Vec::new();
    let carried = carry.map_or(&[][..], |c| c.journal);
    if !carried.is_empty() && has_table(&conn, "snapshot_deletions")? {
        let mut stmt = conn.prepare("SELECT at FROM snapshot_deletions WHERE hash = ?1")?;
        for (h, at) in carried {
            let held: Option<i64> = stmt.query_row([&h[..]], |r| r.get(0)).optional()?;
            if held.is_none_or(|held| held < *at) {
                journal.push((h, *at));
            }
        }
    }
    // The store's holds, for a copy with hold tables from a store that
    // has them (both V4+, which adds all three).
    let holds = match carry {
        Some(c) if plan.filter && has_table(c.holds, "cs_hashes")? => Some(c.holds),
        _ => None,
    };
    // Purged sources whose records this snapshot still holds: every purge
    // since it was taken (all of them for a rollback's copy, whose time
    // isn't known), as `Store::finish_source_purge` dropped them. A
    // snapshot taken after a purge (less the margin) is left out of it:
    // the records it holds were saved after that purge.
    let mut sources = Vec::new();
    if !live.purged_sources.is_empty() && has_table(&conn, "settings")? {
        for (plugin, at) in &live.purged_sources {
            let before = snap
                .taken_at
                .is_none_or(|t| *at >= t.saturating_sub(TAKEN_MARGIN));
            // A rollback's copy takes every purge's record, whatever it
            // holds, so the restored store goes on scrubbing the others.
            if before && (carry.is_some() || holds_source_records(&conn, plugin)?) {
                sources.push((plugin.as_str(), *at));
            }
        }
    }
    // Identify claims past their retention, and for a rollback's copy the
    // retention marks to raise to the clock used.
    let due = if plan.claims {
        match claims::due(&conn, &live.terms, now) {
            Ok(due) => due,
            Err(e) => {
                // Only a snapshot that can't be checked however often the
                // pass tries fails closed; anything else, next pass.
                if claims::persistent_sqlite(&e) {
                    return Ok(Outcome::ClaimsUnchecked(e.to_string()));
                }
                return Err(e.into());
            }
        }
    } else {
        Vec::new()
    };
    let claims_due = due.iter().any(claims::Due::any);
    let raise = carry.is_some() && due.iter().any(claims::Due::mark_behind);
    // Source, tier and worker purges it has no done marker for ([`purges`]):
    // a rollback's copy, whose time isn't known, every one.
    let purges_due = purges::due(
        &conn,
        store,
        &live.purged_sources,
        &live.records,
        snap.taken_at,
    )?;
    let carry_records =
        carry.is_some() && (live.records.next_floor.is_some() || !live.records.begun.is_empty());
    // Pair records in the plain form (V19 to V25): trimmed only against
    // the live store's own records, so with no live store, not at all.
    let plain = match store {
        Some(store) if crate::pairs::trims_plain() && has_table(&conn, "swarm_pairs")? => {
            Some(store)
        }
        _ => None,
    };
    // The settings a rollback's copy takes from the store as they are now
    // ([`follow`]).
    let follows = match carry {
        Some(c) => !follow::changes(&conn, c.holds, &live.records)?.is_empty(),
        None => false,
    };
    // What the live store's journal names, and the holds that end here now:
    // the pairs of those go where the snapshot doesn't use them.
    let mut unpaired: HashSet<[u8; 20]> = (live.deleted.iter())
        .filter(|(_, at)| *at >= since)
        .map(|(h, _)| *h)
        .collect();
    if plan.filter && has_table(&conn, "subscriptions")? {
        let mut stmt = conn.prepare(&crate::filter::expiring_sql())?;
        let rows = stmt.query_map([now], |r| {
            Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (h, rule) = row?;
            if let Ok(h) = <[u8; 20]>::try_from(h)
                && crate::pair_use::lets_go(&conn, &rule).map_err(crate::pairs::as_sqlite)?
            {
                unpaired.insert(h);
            }
        }
    }
    let gone: HashSet<[u8; 20]> = (live.gone.iter())
        .filter(|(_, at)| *at >= since)
        .map(|(k, _)| *k)
        .collect();
    let plain_unused = match plain {
        Some(store) => crate::pairs::any_plain_outside(
            &conn,
            &crate::pairs::plain_reach(&conn)?,
            store,
            [&unpaired, &gone],
        )?,
        None => false,
    };
    // A snapshot from before a restore can store what this store never had.
    // A rollback's copy is looked at whole, once.
    let unnamed = match (snap.taken_at, live.restored) {
        _ if carry.is_some() => Unnamed::Looked,
        (Some(taken), Some(at)) if taken >= at.saturating_add(TAKEN_MARGIN) => Unnamed::Looked,
        _ => Unnamed::Stays,
    };
    let follow = crate::pair_use::Follow {
        live: store,
        lookups: live.lookups.as_ref(),
        entries: &unpaired,
        gone: &gone,
        unnamed,
        wait: hourly.is_some_and(|h| h.wait),
    };
    // Within what's left of the source purges' budget for the pass.
    let going = |conn: &Connection| {
        let Some(h) = hourly else {
            return follow.going(conn, &mut None, &|| false);
        };
        let start = Instant::now();
        let budget = h.purges.get();
        let going = follow.going(conn, &mut h.walk.borrow_mut(), &|| {
            start.elapsed() >= budget
        });
        h.purges.set(h.purges.get().saturating_sub(start.elapsed()));
        going
    };
    // The snapshot's own journal: its rows serve the store's other snapshots
    // once it's restored, so one goes when the live store has let go of it
    // (every snapshot has lost what it names). A rollback's copy keeps
    // them, with the live store's.
    let mut let_go: Vec<Vec<u8>> = Vec::new();
    if carry.is_none() && journal_dated(&conn)? {
        let kept: HashSet<&[u8]> = live.deleted.iter().map(|(h, _)| &h[..]).collect();
        let mut stmt = conn.prepare("SELECT hash FROM snapshot_deletions WHERE at < ?1")?;
        for h in stmt.query_map([now.saturating_sub(RECHECK_MARGIN)], |r| {
            r.get::<_, Vec<u8>>(0)
        })? {
            let h = h?;
            if !kept.contains(&h[..]) {
                let_go.push(h);
            }
        }
    }
    let mut gone_let_go = Vec::new();
    if carry.is_none() && has_table(&conn, "settings")? {
        gone_let_go = crate::pair_use::gone_keys(&conn, now.saturating_sub(RECHECK_MARGIN))?;
        gone_let_go.retain(|k| !live.gone_keys.contains(k));
    }
    let quiet = purges_due.is_empty()
        && !carry_records
        && !follows
        && ids.is_empty()
        && !claims_due
        && !raise
        && sources.is_empty()
        && holds.is_none()
        && journal.is_empty()
        && candidates.is_empty()
        && unverified.is_empty()
        && unsealed.is_empty()
        && expiring == 0
        && hits == 0
        && logged == 0
        && gone_user.is_empty()
        && revoke.is_empty()
        && revoked_rows.is_empty()
        && alerts.is_empty()
        && !plain_unused
        && let_go.is_empty()
        && gone_let_go.is_empty();
    // With nothing else to purge, what goes with the journal is known now;
    // else once the rest is done.
    let mut unpairs = if quiet { Some(going(&conn)?) } else { None };
    if let Some(going) = &unpairs
        && going.is_empty()
    {
        return Ok(match going.left {
            false => Outcome::Unchanged,
            true => Outcome::Purged(Counts {
                pairs_left: true,
                pairs_only: true,
                ..Counts::default()
            }),
        });
    }

    // The WAL holds only the new pages, where the rollback journal would
    // hold copies of the old ones, sealed names included.
    conn.pragma_update(None, "secure_delete", true)?;
    conn.pragma_update(None, "foreign_keys", true)?;
    let mode: String = conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0))?;
    let wal = mode.eq_ignore_ascii_case("wal");
    let result = (|| -> rusqlite::Result<Counts> {
        let tx = crate::begin_write(&mut conn)?;
        let mut torrents = 0;
        {
            // Cached: the delete carries Insights' trigger (V11).
            let mut delete = tx.prepare_cached("DELETE FROM torrents WHERE id = ?1")?;
            for id in &ids {
                torrents += delete.execute([id])?;
            }
        }
        let mut candidates_gone = 0;
        for h in &candidates {
            candidates_gone += tx.execute("DELETE FROM import_candidates WHERE hash = ?1", [h])?;
        }
        let mut unverified_gone = 0;
        for id in &unverified {
            unverified_gone += tx.execute("DELETE FROM unverified_items WHERE id = ?1", [id])?;
        }
        // Before the quarantine purge below, which then expires and
        // unseals the merged rows as the store's own tick would.
        if let Some(live) = holds {
            // Gated as a change that makes the core hold more is
            // (`crate::filter::gate_core`) where the live store is, or
            // where its core switches or override list differ from the
            // copy's: the copy's torrents weren't judged by them.
            let gate = crate::filter::gate_differs(&tx, live)?;
            let lists = ListPlan::read(&tx, live)?;
            crate::size_drops::clear_reports(&tx, live)?;
            release_off(&tx, live, &lists)?;
            carry_holds(&tx, live, &lists)?;
            carry_lists(&tx, live, &lists)?;
            carry_packs(&tx, live)?;
            carry_rules(&tx, live, &lists.ids)?;
            // The copy now holds the live core's switches, signatures and
            // floor lists, which its torrents weren't judged by: its core
            // re-judge is due from the start, and its floor lists'
            // generation moves past both stores', so no connection's copy
            // of them is taken for current.
            if gate {
                crate::filter::gate_core(&tx)?;
            } else {
                crate::filter::core_due_from_start(&tx)?;
            }
            let generation = |c: &Connection| -> rusqlite::Result<i64> {
                Ok(c.query_row(
                    "SELECT value FROM settings WHERE key = ?1 AND typeof(value) = 'integer'",
                    [crate::LISTS_GEN_KEY],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0))
            };
            let next = generation(&tx)?.max(generation(live)?) + 1;
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![crate::LISTS_GEN_KEY, next],
            )?;
            // A library scan's generation moves past both stores' too, so
            // no scan from either goes on in the copy.
            let scan_gen = |c: &Connection| -> rusqlite::Result<i64> {
                Ok(c.query_row(
                    "SELECT value FROM settings WHERE key = ?1 AND typeof(value) = 'integer'",
                    [crate::PACK_SCAN_GEN_KEY],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0))
            };
            let next = scan_gen(&tx)?.max(scan_gen(live)?).saturating_add(1);
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![crate::PACK_SCAN_GEN_KEY, next],
            )?;
            // The other dropping lists the copy takes weren't the ones its
            // torrents were judged by: what's stored under them is put
            // aside until today's filter judges it (in an older copy, whose
            // build doesn't know the put-aside, held as the list holds),
            // and the lists epoch moves past both stores', so an engine
            // loaded from either judges nothing written under them.
            // A copy that knows the pairs takes the live store's first, so
            // the lists' put-aside reaches what's under a listed hash's
            // partner; an older one has them applied after, to the holds
            // the lists left too.
            let paired = has_table(&tx, "swarm_pairs")? || has_table(&tx, "swarm_pair_keys")?;
            if paired {
                crate::pairs::carry_to_copy(&tx, live, now)?;
            }
            torrents += crate::list_pending::hide_under_lists(&tx, live, now)?;
            if !paired {
                torrents += crate::pairs::carry_to_copy(&tx, live, now)?;
            }
            let epoch = |c: &Connection| -> rusqlite::Result<i64> {
                Ok(c.query_row(
                    "SELECT value FROM settings WHERE key = ?1 AND typeof(value) = 'integer'",
                    [crate::LISTS_EPOCH_KEY],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0))
            };
            let next = epoch(&tx)?.max(epoch(live)?) + 1;
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![crate::LISTS_EPOCH_KEY, next],
            )?;
        }
        let mut quarantine = 0;
        if plan.filter {
            let sig_column = crate::hold_sig::has_column(&tx)?;
            let sizes = crate::size_drops::has_schema(&tx)?;
            for (h, held) in &unsealed {
                // A kept hold's name is cleared here whatever its expiry.
                // The signature goes with the name (V20), except a kept
                // hold's while the store holds its hash: it stays for as
                // long as the hold stands (`hold_sig`).
                let mut sig = String::new();
                let columns: &[&str] = if sizes {
                    &["sig", "files", "bytes"]
                } else {
                    &["sig"]
                };
                for c in columns.iter().filter(|_| sig_column) {
                    sig += &format!(
                        ", {c} = CASE WHEN ?3 AND {} THEN {c} END",
                        crate::filter::kept_hold_sql("rule")
                    );
                }
                let sql = format!(
                    "UPDATE quarantine SET sealed = NULL{sig}
                     WHERE hash = ?1 AND (expires_at > ?2 OR {})",
                    crate::filter::kept_hold_sql("rule")
                );
                quarantine += if sig_column {
                    tx.execute(&sql, params![h, now, held])?
                } else {
                    tx.execute(&sql, params![h, now])?
                };
            }
            // As `Store::purge_filter`: an expired adult hold becomes a
            // tombstone, replacing any but a local floor row that isn't a
            // drop by sizes with its cause recorded (a worker's floor
            // report gives way: it lasts only its hold time).
            let (column, take) = if crate::filter::has_listed(&tx)? {
                (", listed", ", listed = excluded.listed")
            } else {
                ("", "")
            };
            tx.execute(
                &format!(
                    "INSERT INTO tombstones (hash, rule, at{column})
                     SELECT hash, rule, at{column} FROM quarantine
                     WHERE expires_at <= ?1 AND substr(rule, -length(?2)) = ?2 AND NOT {}
                     ON CONFLICT (hash) DO UPDATE SET rule = excluded.rule, at = excluded.at{take}
                     WHERE NOT {} OR {}",
                    crate::filter::kept_hold_sql("rule"),
                    crate::filter::local_floor_sql("tombstones.rule"),
                    crate::filter::adult_over_drop_sql(
                        "excluded.rule",
                        "tombstones.rule",
                        "tombstones.hash",
                        crate::size_drops::has_schema(&tx)?
                    )
                ),
                params![now, ADULT_HOLD],
            )?;
            quarantine += tx.execute(
                &format!(
                    "DELETE FROM quarantine WHERE expires_at <= ?1 AND NOT {}",
                    crate::filter::kept_hold_sql("rule")
                ),
                [now],
            )?;
            // A kept hold stays, past its expiry too; its sealed name goes
            // then, as live (`Store::purge_filter`).
            quarantine += tx.execute(&crate::filter::expire_kept_names_sql(), [now])?;
            tx.execute("DELETE FROM filter_hits WHERE at < ?1", [hits_before])?;
        }
        let mut query_log = 0;
        if plan.query_log {
            query_log = tx.execute(
                "DELETE FROM query_log WHERE (at, id) < (?1, ?2)",
                [log_at, log_id],
            )?;
        }
        let mut user_data = 0;
        for (table, id) in &gone_user {
            user_data += tx.execute(&format!("DELETE FROM {table} WHERE id = ?1"), [id])?;
        }
        for (id, at) in &revoke {
            user_data += tx.execute(
                "UPDATE api_keys SET revoked_at = ?2 WHERE id = ?1 AND revoked_at IS NULL",
                [id, at],
            )?;
        }
        if !revoked_rows.is_empty() {
            add_revoked(&tx, &revoked_rows)?;
        }
        set_alerts(&tx, &alerts)?;
        for (h, at) in &journal {
            tx.execute(
                "INSERT INTO snapshot_deletions (hash, at) VALUES (?1, ?2)
                 ON CONFLICT (hash) DO UPDATE SET at = max(at, excluded.at)",
                params![&h[..], at],
            )?;
        }
        // In this transaction with the rest: the snapshot is either
        // unchanged (and found again next pass) or holds none of them.
        for (plugin, at) in &sources {
            scrub_source(&tx, plugin, *at)?;
        }
        if raise {
            claims::raise_marks(&tx, &due)?;
        }
        // A rollback's copy keeps a begun source purge going, and its next
        // worker id goes past every id the live store issued ([`purges::carry`]).
        if carry.is_some() {
            purges::carry(&tx, &live.records)?;
        }
        // Last, on what the snapshot holds and lists once the rest is done:
        // its plain pair records keep only the pairs those use, with, for
        // a rollback's copy, the live store's floor-marked lists the
        // carry follows ([`crate::pairs::carry_to_copy`]).
        if let Some(store) = plain {
            let mut reach = crate::pairs::plain_reach(&tx)?;
            // The live store's floor-marked lists, which the carry followed:
            // the copy's lists hold them (`carry_lists`), counted here too
            // so the two sets can't part.
            if let Some(live) = holds {
                reach.extend(crate::floor::list_hashes(live).map_err(crate::pairs::as_sqlite)?);
            }
            crate::pairs::trim_plain(&tx, &reach, store, [&unpaired, &gone])?;
        }
        for h in &let_go {
            tx.prepare_cached("DELETE FROM snapshot_deletions WHERE hash = ?1")?
                .execute([h])?;
        }
        for key in &gone_let_go {
            tx.execute("DELETE FROM settings WHERE key = ?1", [key])?;
        }
        if let Some(c) = carry {
            crate::pair_use::carry_gone(&tx, c.holds)?;
        }
        if carry.is_some() && has_table(&tx, "swarm_pair_keys")? {
            // It took the live store's records whole: its own sweep goes
            // over them.
            tx.execute(
                "DELETE FROM settings WHERE key = ?1",
                [crate::pair_use::SWEPT_KEY],
            )?;
            crate::pair_use::restored(&tx, now.max(live.restored.unwrap_or(now)))?;
        }
        tx.commit()?;
        Ok(Counts {
            sources: sources.len(),
            torrents,
            quarantine,
            query_log,
            user_data,
            candidates: candidates_gone,
            unverified: unverified_gone,
            claims: 0,
            claims_left: false,
            purges_left: false,
            pairs_left: false,
            pairs_only: false,
        })
    })();
    // Chunked, after the rest: each chunk commits on its own, and a pass
    // stopped partway finds the rest due on the next. A rollback's copy is
    // purged of every one.
    let mut failed = None;
    let result = result.map(|mut n| {
        if claims_due {
            match claims::purge(&mut conn, &due, limit) {
                Ok(done) => (n.claims, n.claims_left) = done,
                Err(e) => failed = Some(e),
            }
        }
        n
    });
    // Then the source, tier and worker purges, in chunks within what's
    // left of their budget for the pass: one cut short goes on next pass.
    let mut purge_failed = None;
    let result = result.map(|mut n| {
        if failed.is_none() && !purges_due.is_empty() {
            let budget = hourly.map(|h| h.purges);
            let start = Instant::now();
            let stop = purges::Stop {
                chunks: None,
                deadline: budget.map(|b| start + b.get()),
            };
            match purges::apply(&mut conn, store, &purges_due, purges::CHUNK, stop) {
                Ok(left) => n.purges_left = left,
                Err(e) => purge_failed = Some(e),
            }
            if let Some(b) = budget {
                b.set(b.get().saturating_sub(start.elapsed()));
            }
        }
        n
    });
    // Then the keyed pair records that go with the live store's, on what the
    // snapshot uses by now.
    let result = result.map(|mut n| {
        if failed.is_none() && purge_failed.is_none() {
            let dropped = (|| -> crate::Result<bool> {
                let going = match unpairs.take() {
                    Some(going) => going,
                    None => going(&conn)?,
                };
                if !going.is_empty() {
                    let tx = crate::begin_write(&mut conn)?;
                    going.drop_from(&tx)?;
                    tx.commit()?;
                }
                Ok(going.left)
            })();
            match dropped {
                Ok(left) => n.pairs_left = left,
                Err(e) => purge_failed = Some(e),
            }
        }
        n
    });
    // Last, for a rollback's copy: the settings that follow the store it
    // replaces, after the source purges above.
    if let Some(c) = carry
        && result.is_ok()
        && failed.is_none()
        && purge_failed.is_none()
        && let Err(e) = follow::apply(&mut conn, c.holds, &live.records)
    {
        purge_failed = Some(e);
    }
    if wal {
        // Copies the new pages into the file and empties the WAL, then
        // goes back to a single file, as `VACUUM INTO` wrote it.
        let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        let _ = conn.pragma_update(None, "journal_mode", "DELETE");
    }
    // `conn` closes before `_time` puts the time back: declared after it.
    drop(conn);
    let n = result?;
    if let Some(e) = purge_failed {
        return Err(e);
    }
    Ok(match failed {
        Some(e) if claims::persistent_sqlite(&e) => Outcome::ClaimsUnchecked(e.to_string()),
        Some(e) => return Err(e.into()),
        None => Outcome::Purged(n),
    })
}

/// Drops the identify claims past their retention from the snapshot at
/// `path`, on their own ([`claims`]): for a schema newer than this build's
/// plans, and before an update rollback restores a snapshot. With `raise`,
/// each identify source's retention mark goes up to the clock used, as for
/// a rollback's copy. `None` when it holds no stamped claims (before V15);
/// an error when a schema with them can't be read for it. The snapshot
/// ends as one file with its modification time kept. The rows deleted,
/// and whether `limit` left any due.
///
/// A schema with stamped claims but without what the check reads
/// (`sources`, `source_state`, `torrent_parsed.parser_ver`) is
/// [`Error::Corrupt`](crate::Error::Corrupt): it can't be checked, so the
/// caller fails closed.
fn purge_claims_only(
    path: &Path,
    terms: &claims::LiveTerms,
    now: i64,
    limit: Option<claims::Limit<'_>>,
    raise: bool,
    failed: Option<&RestoreFailed>,
) -> crate::Result<Option<(usize, bool)>> {
    let _time = KeepTime {
        path,
        at: modified(path),
        failed,
    };
    let mut conn = open_rw(path)?;
    settle_conn(&conn)?;
    let version: Option<i64> = if has_table(&conn, "schema_migrations")? {
        conn.query_row("SELECT max(version) FROM schema_migrations", [], |r| {
            r.get(0)
        })?
    } else {
        None
    };
    if !claims::stamped(&conn)? {
        // V15 added the stamps: a schema this build knows since then
        // without them is damaged. A newer one may have moved them.
        return match version {
            Some(v) if (15..=Plan::KNOWN_THROUGH).contains(&v) => Err(crate::Error::Corrupt(
                "the snapshot's claims have no stamps to check",
            )),
            _ => Ok(None),
        };
    }
    if !claims::checkable(&conn)? {
        return Err(crate::Error::Corrupt(
            "the snapshot holds stamped claims but not the tables to check them",
        ));
    }
    let due = claims::due(&conn, terms, now)?;
    let raise = raise && due.iter().any(claims::Due::mark_behind);
    if !raise && !due.iter().any(claims::Due::any) {
        return Ok(Some((0, false)));
    }
    conn.pragma_update(None, "secure_delete", true)?;
    // A newer schema's cascades go too, leaving no orphan rows of claims.
    conn.pragma_update(None, "foreign_keys", true)?;
    let mode: String = conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get(0))?;
    let result = (|| -> rusqlite::Result<(usize, bool)> {
        if raise {
            let tx = crate::begin_write(&mut conn)?;
            claims::raise_marks(&tx, &due)?;
            tx.commit()?;
        }
        claims::purge(&mut conn, &due, limit)
    })();
    if mode.eq_ignore_ascii_case("wal") {
        let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        let _ = conn.pragma_update(None, "journal_mode", "DELETE");
    }
    // `conn` closes before `_time` puts the time back: declared after it.
    drop(conn);
    Ok(Some(result?))
}

#[cfg(test)]
fn side_exists(path: &Path, suffix: &str) -> bool {
    let mut p = path.as_os_str().to_os_string();
    p.push(suffix);
    Path::new(&p).exists()
}

/// The purged sources a store records, with when (`sources.purged.*`).
fn purged_sources(conn: &Connection) -> rusqlite::Result<Vec<(String, i64)>> {
    if !has_table(conn, "settings")? {
        return Ok(Vec::new());
    }
    let prefix = crate::sources::PURGED_KEY;
    let mut stmt = conn.prepare(
        "SELECT substr(key, ?2 + 1), value FROM settings
         WHERE substr(key, 1, ?2) = ?1 AND typeof(value) = 'integer'",
    )?;
    let rows = stmt.query_map(params![prefix, prefix.chars().count() as i64], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
    })?;
    rows.collect()
}

/// Whether a snapshot still holds anything of `plugin`'s that its purge
/// dropped: a consent record, a credential, its own settings, a purge
/// under way, or its row in a state other than Purged.
fn holds_source_records(conn: &Connection, plugin: &str) -> rusqlite::Result<bool> {
    // A schema older than the sources table: only `settings` can hold
    // anything of the source's.
    let not_purged = has_table(conn, "sources")?
        && conn
            .query_row(
                "SELECT state != 3 FROM sources WHERE plugin = ?1",
                [plugin],
                |r| r.get::<_, bool>(0),
            )
            .optional()?
            .unwrap_or(false);
    if not_purged {
        return Ok(true);
    }
    let mut exact = conn.prepare("SELECT 1 FROM settings WHERE key = ?1")?;
    for key in crate::sources::record_keys(plugin)
        .into_iter()
        .chain([format!("sources.purging.{plugin}")])
    {
        if exact.exists([key])? {
            return Ok(true);
        }
    }
    let prefix = crate::sources::secret_prefix(plugin);
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM settings WHERE substr(key, 1, ?2) = ?1)",
        params![prefix, prefix.chars().count() as i64],
        |r| r.get(0),
    )
}

/// Applies `plugin`'s purge (at `at`) to a snapshot, in `tx`: its row
/// Purged and its records dropped, as `Store::finish_source_purge` left
/// the live store. The purge's own record goes in too, so a store rolled
/// back to this snapshot goes on scrubbing the others, and asks for fresh
/// consent and credentials before the source runs again.
fn scrub_source(tx: &Connection, plugin: &str, at: i64) -> rusqlite::Result<()> {
    // A snapshot older than sources still takes the record, so a store
    // rolled back to it goes on scrubbing the newer ones.
    if has_table(tx, "sources")? {
        tx.execute("UPDATE sources SET state = 3 WHERE plugin = ?1", [plugin])?;
    }
    crate::sources::drop_records(tx, plugin)?;
    tx.execute(
        "DELETE FROM settings WHERE key = ?1",
        [format!("sources.purging.{plugin}")],
    )?;
    tx.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = max(value, excluded.value)",
        params![format!("{}{plugin}", crate::sources::PURGED_KEY), at],
    )?;
    Ok(())
}

/// How strong a tombstone or quarantine hold under `rule` is, in SQL:
/// [`hold_rank`](crate::hold_rank)'s order, but a worker's floor report
/// last: it lasts only its hold time, so any hold that doesn't expire wins
/// over it (a carry still never renames a local floor row to one).
fn carry_rank(rule: &str) -> String {
    format!(
        "(CASE WHEN {} THEN -1 ELSE {} END)",
        crate::filter::worker_floor_sql(rule),
        crate::filter::hold_rank_sql(rule)
    )
}

/// Merges the holds of `live` (the store a rollback replaces) into its
/// copy, in the copy's transaction, so the restored store goes on
/// refusing what was held after the snapshot (`docs/decisions`). Nothing
/// is loosened: a hold only the copy has stays (a release since the
/// snapshot is undone), and on a conflict
/// - a CS-1 entry is kept as `add_cs_hashes` keeps it: your own
///   confirmation or report outranks an import;
/// - a tombstone or quarantine row keeps the stronger hold
///   ([`carry_rank`]), then the later one, the store's on a tie. An adult
///   hold's row stands for a drop by sizes with its cause recorded
///   ([`crate::filter::adult_over_drop_sql`]).
///
/// Rows are copied as they are, but for a blocklist's, which name the list
/// by its id in the copy (`lists`): a sealed name stays sealed, and the
/// quarantine purge that follows expires or unseals them as the store did.
fn carry_holds(tx: &Connection, live: &Connection, lists: &ListPlan) -> rusqlite::Result<()> {
    crate::size_drops::carry_first(tx, live)?;
    let causes = crate::size_drops::has_schema(tx)?;
    let mut add = tx.prepare(
        "INSERT INTO cs_hashes (hash, origin, added_at) VALUES (?1, ?2, ?3)
         ON CONFLICT (hash) DO UPDATE SET origin = excluded.origin
         WHERE cs_hashes.origin = ?4",
    )?;
    let mut stmt = live.prepare("SELECT hash, origin, added_at FROM cs_hashes")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let (hash, origin, at): (Vec<u8>, i64, i64) = (r.get(0)?, r.get(1)?, r.get(2)?);
        add.execute(params![hash, origin, at, IMPORTED])?;
    }
    let adult_over = |adult: &str, drop: &str| {
        crate::filter::adult_over_drop_sql(adult, drop, "tombstones.hash", causes)
    };
    let mut add = tx.prepare(&format!(
        "INSERT INTO tombstones (hash, rule, at) VALUES (?1, ?2, ?3)
         ON CONFLICT (hash) DO UPDATE SET rule = excluded.rule, at = excluded.at
         WHERE (({}, excluded.at) >= ({}, tombstones.at) AND NOT {}) OR {}",
        carry_rank("excluded.rule"),
        carry_rank("tombstones.rule"),
        adult_over("tombstones.rule", "excluded.rule"),
        adult_over("excluded.rule", "tombstones.rule"),
    ))?;
    let mut stmt = live.prepare("SELECT hash, rule, at FROM tombstones")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let (hash, rule, at): (Vec<u8>, String, i64) = (r.get(0)?, r.get(1)?, r.get(2)?);
        add.execute(params![hash, lists.rule(rule), at])?;
    }
    let mut add = tx.prepare(&format!(
        "INSERT INTO quarantine (hash, rule, sealed, at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (hash) DO UPDATE SET rule = excluded.rule, sealed = excluded.sealed,
             at = excluded.at, expires_at = excluded.expires_at
         WHERE ({}, excluded.at) >= ({}, quarantine.at)",
        carry_rank("excluded.rule"),
        carry_rank("quarantine.rule"),
    ))?;
    // A hold's payload signature comes with it (V20, both stores): the
    // row the carry keeps takes the store's when it brings one.
    let sigs = crate::hold_sig::has_column(tx)? && crate::hold_sig::has_column(live)?;
    let mut put_sig = if sigs {
        Some(
            tx.prepare("UPDATE quarantine SET sig = ?2 WHERE hash = ?1 AND at = ?3 AND rule = ?4")?,
        )
    } else {
        None
    };
    let mut stmt = live.prepare(if sigs {
        "SELECT hash, rule, sealed, at, expires_at, sig FROM quarantine"
    } else {
        "SELECT hash, rule, sealed, at, expires_at, NULL FROM quarantine"
    })?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let (hash, rule, sealed, at, expires_at): (Vec<u8>, String, Option<Vec<u8>>, i64, i64) =
            (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
        let sig: Option<i64> = r.get(5)?;
        let rule = lists.rule(rule);
        add.execute(params![hash, rule, sealed, at, expires_at])?;
        if let (Some(put), Some(sig)) = (put_sig.as_mut(), sig) {
            put.execute(params![hash, sig, at, rule])?;
        }
    }
    // CS-8 payload signatures (the floor's CS-8a), and the CS-1 entries
    // that give them (V20).
    let mut add = tx.prepare("INSERT OR IGNORE INTO cs_sigs (sig, added_at) VALUES (?1, ?2)")?;
    let mut stmt = live.prepare("SELECT sig, added_at FROM cs_sigs")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        add.execute(params![r.get::<_, i64>(0)?, r.get::<_, i64>(1)?])?;
    }
    // A copy from before V20 keeps them as `settings` rows keyed
    // `filter.cs8.link.<hex hash>.<sig>`, which V20 moves into the table
    // when the copy is migrated again.
    if has_table(live, "cs_sig_hashes")? {
        let mut add = tx.prepare(if has_table(tx, "cs_sig_hashes")? {
            "INSERT OR IGNORE INTO cs_sig_hashes (hash, sig) VALUES (?1, ?2)"
        } else {
            "INSERT OR IGNORE INTO settings (key, value)
             VALUES ('filter.cs8.link.' || hex(?1) || '.' || ?2, ?2)"
        })?;
        let mut stmt = live.prepare("SELECT hash, sig FROM cs_sig_hashes")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            add.execute(params![r.get::<_, Vec<u8>>(0)?, r.get::<_, i64>(1)?])?;
        }
    }
    // The sizes, and workers' reports under a drop by sizes (V29).
    crate::size_drops::carry(tx, live)?;
    // Which of its holds read a source's listing (V30).
    crate::filter::carry_listed(tx, live, |rule| lists.rule(rule))?;
    // Core switches: a rule is on unless it's listed off, so one the copy
    // has off goes back on when the store has it on (listed or not).
    // Switching one off takes the warning and the password (§20.11); a
    // rollback mustn't do it for you.
    let mut live_off = HashSet::new();
    let mut stmt = live.prepare("SELECT rule FROM core_membership WHERE enabled = 0")?;
    for rule in stmt.query_map([], |r| r.get::<_, String>(0))? {
        live_off.insert(rule?);
    }
    let mut stmt = tx.prepare("SELECT rule FROM core_membership WHERE enabled = 0")?;
    let copy_off = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for rule in copy_off.iter().filter(|r| !live_off.contains(*r)) {
        tx.execute(
            "UPDATE core_membership SET enabled = 1 WHERE rule = ?1",
            [rule],
        )?;
    }
    Ok(())
}

/// The `settings` keys of the packs' state, by prefix: the applied
/// versions and their marker, the pending-version review, the pack
/// defaults and freshness rows, and the pack-rule overrides.
const PACK_PREFIXES: [&str; 3] = [
    "filter.packs.",
    crate::rules::PACK_OVERRIDE_PREFIX,
    "packs.",
];

/// Each pack and its rules, by the ids switches and holds have. A test of
/// the filter's keeps it equal to its own.
pub const PACK_RULES: [(&str, &[&str]); 6] = [
    ("malware", &["MW-1", "MW-2", "MW-3", "MW-4", "MW-5", "MW-6"]),
    ("lures", &["LU-1", "LU-2", "LU-3", "LU-4"]),
    ("fakes", &["FK-1", "FK-2", "FK-4", "FK-5"]),
    ("spam", &["SP-1", "SP-2", "SP-3", "SP-4"]),
    ("scams", &["SC-1", "SC-2"]),
    ("unauthorised-copy", &["UC-1", "UC-2", "UC-3"]),
];

/// Gives a rollback's copy the packs' state of `live` (the store the
/// rollback restores over), in the copy's transaction: the pack and
/// pack-rule switches, the overrides, and the applied versions with their
/// marker and review. The store's state is what you set last, its every
/// weakening behind the password, so it's the state the restored store
/// keeps.
///
/// Values are copied as they are. A release older than the store's reads
/// them as it reads any: a version newer than it ships is left as it is
/// and its own version applies, and a rule, pack or override it doesn't
/// know is kept and not read. A copy without pack tables (schema 6 or
/// lower) gets them in `settings` ([`crate::rules::PACKS_CARRIED_KEY`]),
/// for its upgrade's pack defaults; a store without pack tables has none
/// to carry.
fn carry_packs(tx: &Connection, live: &Connection) -> rusqlite::Result<()> {
    if !has_table(live, "pack_switches")? || !has_table(tx, "settings")? {
        return Ok(());
    }
    let switches: Vec<(String, i64)> = live
        .prepare("SELECT id, enabled FROM pack_switches ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    // A copy without pack tables keeps the switches in `settings`, where
    // its upgrade's pack defaults read them, and without the defaults'
    // markers, so that upgrade runs them.
    let tables = has_table(tx, "pack_switches")?;
    if tables {
        tx.execute("DELETE FROM pack_switches", [])?;
        let mut add = tx.prepare("INSERT INTO pack_switches (id, enabled) VALUES (?1, ?2)")?;
        for (id, on) in &switches {
            add.execute(params![id, on])?;
        }
    }
    let mut add = tx.prepare("INSERT INTO settings (key, value) VALUES (?1, ?2)")?;
    for prefix in PACK_PREFIXES {
        let len = prefix.chars().count() as i64;
        tx.execute(
            "DELETE FROM settings WHERE substr(key, 1, ?2) = ?1",
            params![prefix, len],
        )?;
        let mut stmt =
            live.prepare("SELECT key, value FROM settings WHERE substr(key, 1, ?2) = ?1")?;
        let mut rows = stmt.query(params![prefix, len])?;
        while let Some(r) = rows.next()? {
            // Not UTF-8: none of the program's.
            let Ok(key) = r.get_ref(0)?.as_str() else {
                continue;
            };
            let markers = [crate::PACKS_DEFAULTS_KEY, crate::PACKS_FRESH_KEY];
            // The store's own carried row, from a rollback it wasn't yet
            // upgraded past, is written below from its switches.
            if key == crate::rules::PACKS_CARRIED_KEY {
                continue;
            }
            if tables || !markers.contains(&key) {
                add.execute(params![key, Raw::from(r.get_ref(1)?)])?;
            }
        }
    }
    if !tables {
        let text: Vec<String> = switches
            .iter()
            .map(|(id, on)| format!("{id}={on}"))
            .collect();
        add.execute(params![crate::rules::PACKS_CARRIED_KEY, text.join("\n")])?;
    }
    Ok(())
}

/// Your filter rules, by table: each with every column, as V7 and V9
/// made them. An override keeps the end date it has.
const RULE_TABLES: [(&str, &str); 6] = [
    (
        "filter_rules",
        "id, position, query, action, enabled, shadow_until, unless_query",
    ),
    (
        "override_list",
        "id, kind, value, strength, scope, created_at, expires_at, shadow_until, hits",
    ),
    ("filter_exceptions", "id, rule, kind, value"),
    ("filter_allow", "id, query"),
    ("filter_fixtures", "id, rule, must_match, tokens"),
    (CLASS_RULES, "id, query, adult"),
];
const CLASS_RULES: &str = "class_rules";

/// Gives a rollback's copy the filter rules of `live` (the store the
/// rollback restores over), in the copy's transaction: your rules, the
/// override list, exceptions, *Always allow*, the examples kept for them
/// and the classification rules. They're what you set last, so they're
/// what the restored store keeps. The set kept for Undo goes: it's the
/// one from before a change the copy may not have had.
///
/// Rows are copied as they are, ids included, for what refers to one; but
/// an exception to a blocklist (`L-<id>`) names the list by its id in the
/// copy (`lists`, [`ListPlan`]'s), and one to a list that's gone stays
/// behind. Any
/// release reads a rule it can't read as one that holds more, and leaves
/// out an exception, an override or an *Always allow* it can't read. A
/// table either store lacks stays as it is.
///
/// The caller puts the stored torrents' re-judge due. The classification
/// rules' own is put due here, where they differ.
fn carry_rules(
    tx: &Connection,
    live: &Connection,
    lists: &HashMap<i64, i64>,
) -> rusqlite::Result<()> {
    for (table, columns) in RULE_TABLES {
        if !has_table(tx, table)? || !has_table(live, table)? {
            continue;
        }
        let sql = format!("SELECT {columns} FROM {table} ORDER BY id");
        let (mut now, then) = (raw_rows(live, &sql)?, raw_rows(tx, &sql)?);
        if let Some(rule) = columns.split(", ").position(|c| c == "rule") {
            now.retain_mut(|row| {
                let list = row[rule].text().and_then(|r| r.strip_prefix("L-"));
                let Some(list) = list.and_then(|id| id.parse::<i64>().ok()) else {
                    return true;
                };
                let id = lists.get(&list);
                if let Some(id) = id {
                    row[rule] = Raw::Text(format!("L-{id}").into_bytes());
                }
                id.is_some()
            });
        }
        if now != then {
            tx.execute(&format!("DELETE FROM {table}"), [])?;
            let slots = vec!["?"; columns.split(',').count()].join(", ");
            let mut add =
                tx.prepare(&format!("INSERT INTO {table} ({columns}) VALUES ({slots})"))?;
            for row in &now {
                add.execute(rusqlite::params_from_iter(row))?;
            }
            if table == CLASS_RULES {
                requeue_all(tx)?;
            }
        }
        // An id one of its rows had means no other row: a hold names the
        // rule that made it.
        if let Some(seq) = sequence(live, table)? {
            let seq = seq.max(sequence(tx, table)?.unwrap_or(0));
            set_sequence(tx, table, seq)?;
        }
        if table == CLASS_RULES {
            // Nothing judged by an engine loaded from either store counts
            // as judged by these.
            let read = |c| purges::integer_setting(c, crate::rules::CLASS_GEN);
            let next = read(tx)?.max(read(live)?).unwrap_or(0).saturating_add(1);
            put_setting(tx, crate::rules::CLASS_GEN, &next)?;
        }
    }
    if has_table(live, "rule_set_prev")? && has_table(tx, "rule_set_prev")? {
        tx.execute("DELETE FROM rule_set_prev", [])?;
    }
    Ok(())
}

/// Has the next start classify every stored torrent again
/// (`lodestar_api`'s keys, whose tests hold the two together). A release
/// before v0.6.0 ignores it.
fn requeue_all(tx: &Connection) -> rusqlite::Result<()> {
    put_setting(tx, "classify.requeue_all", &"1")?;
    tx.execute(
        "DELETE FROM settings WHERE key = 'classify.requeue_pending'",
        [],
    )?;
    Ok(())
}

fn put_setting(tx: &Connection, key: &str, value: &dyn rusqlite::ToSql) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

/// `sql`'s rows as they're stored.
fn raw_rows(conn: &Connection, sql: &str) -> rusqlite::Result<Vec<Vec<Raw>>> {
    let mut stmt = conn.prepare(sql)?;
    let n = stmt.column_count();
    let rows = stmt.query_map([], |r| (0..n).map(|i| Ok(r.get_ref(i)?.into())).collect())?;
    rows.collect()
}

/// The highest id `table` (`AUTOINCREMENT`) has issued.
fn sequence(conn: &Connection, table: &str) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT seq FROM sqlite_sequence WHERE name = ?1",
        [table],
        |r| r.get(0),
    )
    .optional()
}

fn set_sequence(conn: &Connection, table: &str, seq: i64) -> rusqlite::Result<()> {
    let set = params![table, seq];
    if conn.execute("UPDATE sqlite_sequence SET seq = ?2 WHERE name = ?1", set)? == 0 {
        conn.execute(
            "INSERT INTO sqlite_sequence (name, seq) VALUES (?1, ?2)",
            set,
        )?;
    }
    Ok(())
}

/// Whether `conn` has a deletion journal whose rows have a time: a
/// pre-release V12's have none.
fn journal_dated(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('snapshot_deletions') WHERE name = 'at')",
        [],
        |r| r.get(0),
    )
}

/// The columns of a revoked key a copy takes: it gets an id of the copy's,
/// and no saved search.
const REVOKED: &str =
    "kind, name, prefix, hash, scopes, created_at, last_used_at, expires_at, revoked_at";

/// The revoked keys and feed tokens in `live` whose prefix no key in
/// `copy` has.
fn revoked_rows(copy: &Connection, live: &Connection) -> rusqlite::Result<Vec<Vec<Raw>>> {
    let mut rows = raw_rows(
        live,
        &format!("SELECT {REVOKED} FROM api_keys WHERE revoked_at IS NOT NULL ORDER BY id"),
    )?;
    let held = raw_rows(copy, "SELECT prefix FROM api_keys")?;
    let held: HashSet<&Raw> = held.iter().flatten().collect();
    rows.retain(|row| !held.contains(&row[2]));
    Ok(rows)
}

/// Adds `rows` ([`revoked_rows`]) to the copy. The ids it has issued stay
/// what they were: a later restore reads a lower id that's gone as a key
/// that was deleted here.
fn add_revoked(tx: &Connection, rows: &[Vec<Raw>]) -> rusqlite::Result<()> {
    let issued = sequence(tx, "api_keys")?.unwrap_or(0);
    let mut add = tx.prepare(&format!(
        "INSERT INTO api_keys ({REVOKED}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)"
    ))?;
    for row in rows {
        add.execute(rusqlite::params_from_iter(row))?;
    }
    set_sequence(tx, "api_keys", issued)
}

/// An alert's settings: its id, then what it looks for and where it goes,
/// and when it was added.
const ALERT: &str =
    "id, name, query, ast, sort, alert, rss, channels, paused, updated_at, created_at";

/// The alerts of `live` that `copy` holds too, where their settings differ.
/// They're matched by id and when they were added: a restored store gives
/// its next alert an id the replaced one had used.
///
/// v0.5.1 lists no alerts at all if it can't read one's query. An `old`
/// copy keeps its own query for one whose query now is newer than that,
/// and the alert is paused, so it looks for nothing you've changed since.
fn changed_alerts(
    copy: &Connection,
    live: &Connection,
    old: bool,
) -> rusqlite::Result<Vec<Vec<Raw>>> {
    let sql = format!("SELECT {ALERT} FROM saved_searches ORDER BY id");
    let then = raw_rows(copy, &sql)?;
    let mut changed = Vec::new();
    for mut row in raw_rows(live, &sql)? {
        let Some(was) = then.iter().find(|t| t[0] == row[0] && t[10] == row[10]) else {
            continue;
        };
        if old && row[3] != was[3] && !v0_5_1_reads(live, &row[3])? {
            row[2..4].clone_from_slice(&was[2..4]);
            row[8] = Raw::Integer(1);
        }
        if row != *was {
            changed.push(row);
        }
    }
    Ok(changed)
}

/// Whether v0.5.1 reads the stored query `ast` (`lodestar_search::Node` as
/// JSON): only the operators and tags it has. Every version since v0.6.0
/// reads the same ones; a new one needs the same check here.
fn v0_5_1_reads(conn: &Connection, ast: &Raw) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT CASE WHEN json_valid(?1) THEN NOT EXISTS (
             SELECT 1 FROM json_tree(?1)
             WHERE key = 'op' AND value NOT IN ('all', 'and', 'or', 'not', 'word', 'phrase',
                     'near', 'prefix', 'fuzzy', 'range', 'date', 'ext', 'flag', 'hash', 'tag',
                     'file', 'share', 'time_of_day')
                 OR key = 'key' AND value NOT IN ('type', 'res', 'hdr', 'codec', 'audio', 'lang',
                     'group', 'has', 'resolved', 'adult')
         ) ELSE 0 END",
        [ast],
        |r| r.get(0),
    )
}

/// Gives the copy's alerts the settings `rows` ([`changed_alerts`]). One
/// that's resumed alerts on what's stored from then on, as
/// `Store::update_saved_search` resumes one.
fn set_alerts(tx: &Connection, rows: &[Vec<Raw>]) -> rusqlite::Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let mut set = tx.prepare(
        "UPDATE saved_searches SET name = ?2, query = ?3, ast = ?4, sort = ?5, alert = ?6,
             rss = ?7, channels = ?8, paused = ?9, updated_at = ?10,
             watermark = CASE WHEN paused = 1 AND ?9 = 0
                 THEN max(watermark, (SELECT coalesce(max(id), 0) FROM torrents))
                 ELSE watermark END
         WHERE id = ?1 AND created_at = ?11",
    )?;
    for row in rows {
        set.execute(rusqlite::params_from_iter(row))?;
    }
    Ok(())
}

/// Which id each blocklist has in a rollback's copy. Holds, exceptions and
/// pending floor removals name a list by its id.
#[derive(Debug, Default)]
struct ListPlan {
    /// By the list's id in the live store. A list the copy has keeps the
    /// copy's id; one it doesn't have keeps the store's, or, where another
    /// list of the copy's has that, takes the next.
    ids: HashMap<i64, i64>,
    /// The copy's lists that follow the store: taken out, and added again
    /// if the store has them.
    follow: Vec<i64>,
    /// Those of them the store doesn't have.
    gone: Vec<i64>,
    /// Those of them the store has switched off.
    off: Vec<i64>,
    /// The highest id either store has issued.
    issued: i64,
}

impl ListPlan {
    fn read(tx: &Connection, live: &Connection) -> rusqlite::Result<ListPlan> {
        let mut plan = ListPlan::default();
        if !has_table(live, "subscriptions")? || !has_table(tx, "subscriptions")? {
            return Ok(plan);
        }
        type List = (i64, Raw, i64, bool, bool);
        let lists = |c: &Connection| -> rusqlite::Result<Vec<List>> {
            c.prepare("SELECT id, url, kind, floor, enabled FROM subscriptions ORDER BY id")?
                .query_map([], |r| {
                    Ok((
                        r.get(0)?,
                        r.get_ref(1)?.into(),
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                    ))
                })?
                .collect()
        };
        let (now, then) = (lists(live)?, lists(tx)?);
        for (id, url, kind, floor, _) in &then {
            let live = now.iter().find(|l| l.1 == *url);
            // Floor-marked in either, it only gets stricter; one that was a
            // list of another kind then has nothing to keep.
            let stays = *floor || live.is_some_and(|l| l.3 && l.2 == *kind);
            if !stays {
                plan.follow.push(*id);
                match live {
                    None => plan.gone.push(*id),
                    Some(l) if !l.3 && !l.4 => plan.off.push(*id),
                    Some(_) => {}
                }
            }
            if let Some(l) = live {
                plan.ids.insert(l.0, *id);
            }
        }
        for conn in [live, tx] {
            let issued = sequence(conn, "subscriptions")?.unwrap_or(0);
            plan.issued = plan.issued.max(issued);
        }
        let mut taken: HashSet<i64> = (then.iter().map(|l| l.0))
            .filter(|id| !plan.gone.contains(id))
            .collect();
        for (id, ..) in &now {
            if plan.ids.contains_key(id) {
                continue;
            }
            let mut to = *id;
            if !taken.insert(to) {
                plan.issued += 1;
                to = plan.issued;
                taken.insert(to);
            }
            plan.ids.insert(*id, to);
        }
        Ok(plan)
    }

    /// The rule of a live hold, as the copy names it.
    fn rule(&self, rule: String) -> String {
        let adult = rule.ends_with(ADULT_HOLD);
        let id = rule.strip_prefix("L-").and_then(|id| {
            let id = id.strip_suffix(ADULT_HOLD).unwrap_or(id);
            id.parse::<i64>().ok()
        });
        match id.and_then(|id| self.ids.get(&id)) {
            Some(id) => crate::held_rule(&format!("L-{id}"), adult),
            None => rule,
        }
    }
}

/// Releases the copy's own holds under what the store doesn't have any
/// more (a blocklist, a filter rule) or has switched off (a blocklist, a
/// pack or one of its rules), as removing it or switching it off releases
/// them (`Store::release_rules`): by the exact rule, so every other hold
/// stays. Switching a filter rule off releases nothing. What the store
/// holds itself is carried after this. A floor-marked list stays, and so do
/// its holds.
fn release_off(tx: &Connection, live: &Connection, lists: &ListPlan) -> rusqlite::Result<()> {
    let mut gone: Vec<String> = (lists.gone.iter().chain(&lists.off))
        .map(|id| format!("L-{id}"))
        .collect();
    if has_table(live, "pack_switches")? {
        let mut stmt = live.prepare("SELECT id FROM pack_switches WHERE enabled = 0")?;
        for id in stmt.query_map([], |r| r.get::<_, String>(0))? {
            let id = id?;
            match PACK_RULES.iter().find(|(pack, _)| *pack == id) {
                Some((_, rules)) => gone.extend(rules.iter().map(|r| (*r).to_owned())),
                None if PACK_RULES.iter().any(|(_, r)| r.contains(&&*id)) => gone.push(id),
                None => {}
            }
        }
    }
    if has_table(tx, "filter_rules")? && has_table(live, "filter_rules")? {
        let ids = |c: &Connection| -> rusqlite::Result<BTreeSet<i64>> {
            c.prepare("SELECT id FROM filter_rules")?
                .query_map([], |r| r.get(0))?
                .collect()
        };
        let now = ids(live)?;
        gone.extend(ids(tx)?.difference(&now).map(|id| format!("U-{id}")));
    }
    let causes = crate::size_drops::has_schema(tx)?;
    for rule in &gone {
        let args = [rule, &crate::held_rule(rule, true)];
        tx.execute("DELETE FROM quarantine WHERE rule IN (?1, ?2)", args)?;
        let ended = tx
            .prepare_cached("DELETE FROM tombstones WHERE rule IN (?1, ?2) RETURNING hash, at")?
            .query_map(args, |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<([u8; 20], i64)>>>()?;
        // A drop by sizes under one of them stands again.
        for (h, at) in ended.iter().filter(|_| causes) {
            crate::size_drops::uncover(tx, h, *at, true).map_err(crate::pairs::as_sqlite)?;
        }
    }
    Ok(())
}

/// Gives a rollback's copy the blocklist subscriptions of `live`, by URL,
/// under the ids `plan` gives them.
///
/// A list that neither store has floor-marked is what you set last: it
/// follows `live` whole, with its settings and its data; one `live`
/// doesn't have goes. Its entries are judged
/// again ([`crate::list_pending::hide_under_lists`]).
///
/// A list either has floor-marked, whose entries are locked, only gets
/// stricter: one only the copy has stays, one both have keeps the copy's
/// data (its next refresh is due) but is floor-marked or switched on if
/// either is, and one only `live` has is added with its data. Pending
/// floor removals come along under the copy's id, and so does what a
/// floor-marked list's live version holds that the copy's doesn't: they
/// stay blocked until a later version lists them again or they're settled
/// in the app (§2.7), where the copy's older version alone would let them
/// go unnoticed when the publisher drops them.
///
/// A copy before V6 has no subscription tables: the entries of `live`'s
/// floor-marked content lists, applied and pending removal, are added to
/// it as imported CS-1 entries instead, so they stay blocked.
fn carry_lists(tx: &Connection, live: &Connection, plan: &ListPlan) -> rusqlite::Result<()> {
    if !has_table(live, "subscriptions")? {
        return Ok(());
    }
    let pending_key = |id: i64| format!("floor.pending:list:{id}");
    let setting = |c: &Connection, key: &str| -> rusqlite::Result<Vec<u8>> {
        Ok(c.query_row(
            "SELECT value FROM settings WHERE key = ?1 AND typeof(value) = 'blob'",
            [key],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default())
    };
    if !has_table(tx, "subscriptions")? {
        let mut add = tx.prepare(
            "INSERT INTO cs_hashes (hash, origin, added_at) VALUES (?1, ?2, ?3)
             ON CONFLICT (hash) DO NOTHING",
        )?;
        let mut stmt = live.prepare(
            "SELECT s.id, s.updated_at, d.data FROM subscriptions s
             LEFT JOIN subscription_data d ON d.sub_id = s.id AND d.pending = 0
             WHERE s.floor != 0 AND s.kind = 0",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let (id, at, data): (i64, Option<i64>, Option<Vec<u8>>) =
                (r.get(0)?, r.get(1)?, r.get(2)?);
            let mut hashes = data.unwrap_or_default();
            hashes.extend(setting(live, &pending_key(id))?);
            for h in hashes.chunks_exact(20) {
                add.execute(params![h, IMPORTED, at.unwrap_or(0)])?;
            }
        }
        return Ok(());
    }
    let reads = has_table(live, "subscription_reads")? && has_table(tx, "subscription_reads")?;
    let mut stmt = live.prepare(
        "SELECT id, url, name, kind, format, action, floor, enabled, interval_secs, etag,
             last_modified, checked_at, updated_at, entries, status, error
         FROM subscriptions",
    )?;
    let mut data =
        live.prepare("SELECT pending, entries, data FROM subscription_data WHERE sub_id = ?1")?;
    for id in &plan.follow {
        // Its data and counts go with it (`ON DELETE CASCADE`).
        tx.execute("DELETE FROM subscriptions WHERE id = ?1", [id])?;
    }
    // An id either store has issued means no other list.
    set_sequence(tx, "subscriptions", plan.issued)?;
    let gates = column(live, "subscriptions", "gate")? && column(tx, "subscriptions", "gate")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let live_id: i64 = r.get(0)?;
        let url = Raw::from(r.get_ref(1)?);
        let (floor, enabled): (i64, i64) = (r.get(6)?, r.get(7)?);
        let held: Option<i64> = tx
            .query_row("SELECT id FROM subscriptions WHERE url = ?1", [&url], |r| {
                r.get(0)
            })
            .optional()?;
        let id = plan.ids[&live_id];
        match held {
            Some(_) => {
                tx.execute(
                    "UPDATE subscriptions SET floor = max(floor, ?2), enabled = max(enabled, ?3)
                     WHERE id = ?1",
                    params![id, floor, enabled],
                )?;
                let applied = |c: &Connection, id: i64| -> rusqlite::Result<Vec<u8>> {
                    Ok(c.query_row(
                        "SELECT d.data FROM subscriptions s
                         JOIN subscription_data d ON d.sub_id = s.id AND d.pending = 0
                         WHERE s.id = ?1 AND s.kind = 0",
                        [id],
                        |r| r.get(0),
                    )
                    .optional()?
                    .unwrap_or_default())
                };
                let floored: bool =
                    tx.query_row("SELECT floor FROM subscriptions WHERE id = ?1", [id], |r| {
                        r.get(0)
                    })?;
                if floored {
                    let copy = applied(tx, id)?;
                    let have: HashSet<&[u8]> = copy.chunks_exact(20).collect();
                    let newer: Vec<u8> = applied(live, live_id)?
                        .chunks_exact(20)
                        .filter(|h| !have.contains(h))
                        .flatten()
                        .copied()
                        .collect();
                    add_pending(tx, &pending_key(id), &newer)?;
                }
            }
            None => {
                let mut cols = vec![Raw::Integer(id)];
                for i in 1..16 {
                    cols.push(r.get_ref(i)?.into());
                }
                tx.execute(
                    "INSERT INTO subscriptions (id, url, name, kind, format, action, floor,
                         enabled, interval_secs, etag, last_modified, checked_at, updated_at,
                         entries, status, error)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                         ?16)",
                    rusqlite::params_from_iter(cols),
                )?;
                if gates {
                    let gate: Raw = live.query_row(
                        "SELECT gate FROM subscriptions WHERE id = ?1",
                        [live_id],
                        |r| Ok(r.get_ref(0)?.into()),
                    )?;
                    tx.execute(
                        "UPDATE subscriptions SET gate = ?2 WHERE id = ?1",
                        params![id, gate],
                    )?;
                }
                // Both stores have V27: the counts, and the mark of a
                // refresh that was cut off.
                if reads {
                    let unfinished: i64 = live.query_row(
                        "SELECT unfinished FROM subscriptions WHERE id = ?1",
                        [live_id],
                        |r| r.get(0),
                    )?;
                    tx.execute(
                        "UPDATE subscriptions SET unfinished = ?2 WHERE id = ?1",
                        params![id, unfinished],
                    )?;
                    let mut stmt = live.prepare(
                        "SELECT pending, lines, invalid, truncated FROM subscription_reads
                         WHERE sub_id = ?1",
                    )?;
                    let mut rows = stmt.query([live_id])?;
                    while let Some(c) = rows.next()? {
                        let n = |i| c.get::<_, Option<i64>>(i);
                        tx.execute(
                            "INSERT INTO subscription_reads
                                 (sub_id, pending, lines, invalid, truncated)
                             VALUES (?1, ?2, ?3, ?4, ?5)",
                            params![id, n(0)?, n(1)?, n(2)?, n(3)?],
                        )?;
                    }
                }
                let mut parts = data.query([live_id])?;
                while let Some(d) = parts.next()? {
                    let (pending, entries, blob): (i64, i64, Vec<u8>) =
                        (d.get(0)?, d.get(1)?, d.get(2)?);
                    tx.execute(
                        "INSERT INTO subscription_data (sub_id, pending, entries, data)
                         VALUES (?1, ?2, ?3, ?4)",
                        params![id, pending, entries, blob],
                    )?;
                }
            }
        }
        add_pending(tx, &pending_key(id), &setting(live, &pending_key(live_id))?)?;
    }
    Ok(())
}

/// Adds `hashes` (packed, 20 bytes each) to a list's pending floor
/// removals in `settings`, those that aren't there yet.
fn add_pending(tx: &Connection, key: &str, hashes: &[u8]) -> rusqlite::Result<()> {
    let mut value: Vec<u8> = tx
        .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
            r.get(0)
        })
        .optional()?
        .unwrap_or_default();
    let mut have: HashSet<Vec<u8>> = value.chunks_exact(20).map(<[u8]>::to_vec).collect();
    let before = value.len();
    for h in hashes.chunks_exact(20) {
        if have.insert(h.to_vec()) {
            value.extend(h);
        }
    }
    if value.len() == before {
        return Ok(());
    }
    put_setting(tx, key, &value)
}

fn column(conn: &Connection, table: &str, name: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
        [table, name],
        |r| r.get(0),
    )
}

fn has_table(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    Ok(conn
        .query_row(
            "SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1",
            [name],
            |_| Ok(true),
        )
        .optional()?
        .unwrap_or(false))
}

/// Applies the store's deletions to `staged`, a copy of a snapshot that
/// `lodestar rollback` is about to put in place of `store` (BB-1
/// for rollback, `docs/decisions`): the purge the writer's tick would
/// apply to the snapshot, matching **every** journal and hold row by
/// hash, whenever it was recorded. The tick's window (from a day before
/// the snapshot's modification time) would let a deleted torrent back
/// into a copy whose time is later than when it was taken (one copied
/// without keeping its time); the cost is that a torrent deleted and
/// fetched again since goes too, to be fetched again.
///
/// In the same transaction, `store`'s whole journal is merged into the
/// copy's own, so the restored store goes on purging the other snapshots,
/// and its holds and blocklist subscriptions into the copy's
/// ([`carry_holds`], [`carry_lists`]), so it goes on refusing what they
/// hold. The copy ends as one file, with no WAL beside
/// it.
///
/// What you chose stays as it is in `store` now: every setting listed as a
/// choice (`crate::settings_class`), the sources' states ([`follow`]) and
/// your filter rules ([`carry_rules`]). A key revoked in `store` is
/// revoked in the copy, by its own prefix and hash.
///
/// Identify claims past their retention leave the copy, every one, and
/// its retention marks are raised to the clock that purge used, so the
/// restored store's sweep never runs behind the store it replaces
/// ([`claims`]).
///
/// `Ok(None)` when the copy holds a schema this build can't purge: then
/// it mustn't be restored.
pub fn purge_for_restore(
    store: &Connection,
    staged: &Path,
    now: i64,
) -> crate::Result<Option<usize>> {
    // Every row: a large imported list makes this slow, which a one-off
    // rollback can afford.
    let since = i64::MIN;
    let live = Live::read(store, since, None)?;
    let snap = Snapshot {
        path: staged.to_path_buf(),
        name: String::new(),
        kind: Kind::BeforeRollback,
        // The copy's own time doesn't matter: it's never put back.
        taken_at: None,
    };
    // Filter hits aren't deletions: the restored store's own tick ages
    // them out.
    let carry = Carry {
        journal: &live.deleted,
        holds: store,
    };
    let outcome = purge_one(
        &snap,
        &live,
        since,
        now,
        i64::MIN,
        Some(&carry),
        Some(store),
        None,
    )?;
    // `purge_one` checkpoints without checking: a WAL left beside the
    // copy would be lost with the rename, so it's folded in here.
    settle(staged)?;
    let mut wal = staged.as_os_str().to_os_string();
    wal.push("-wal");
    if Path::new(&wal).exists() {
        return Err(crate::Error::Corrupt("the restored copy still has a WAL"));
    }
    Ok(match outcome {
        Outcome::Skipped(..) => None,
        // Refused: it may hold claims past their terms.
        Outcome::ClaimsUnchecked(_) | Outcome::Unopenable(_) => {
            return Err(crate::Error::Corrupt(
                "the copy's identify claims couldn't be checked against their terms",
            ));
        }
        Outcome::Unchanged => Some(0),
        Outcome::Purged(n) => Some(n.torrents),
    })
}

/// A snapshot's unverified BitTorrent item under a hash.
const UNVERIFIED_BY_HASH: &str = "SELECT id FROM unverified_items WHERE network = 0 AND key = ?1";

/// A snapshot's candidates under a hash, primary or truncated v2.
const CANDIDATE_BY_HASH: &str = "SELECT hash FROM import_candidates WHERE hash = ?1
     UNION ALL
     SELECT hash FROM import_candidates
     WHERE hash_v2 IS NOT NULL AND substr(hash_v2, 1, 20) = ?1";

fn set_modified(path: &Path, secs: i64) -> std::io::Result<()> {
    let at = UNIX_EPOCH + Duration::from_secs(u64::try_from(secs).unwrap_or(0));
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)?
        .set_modified(at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::MIGRATIONS;
    use crate::{Store, StoreConfig};
    use rusqlite::OpenFlags;

    const DAY: i64 = 86_400;
    /// The tests' clock: snapshots are taken at `T`.
    const T: i64 = 1_800_000_000;

    fn contains(path: &Path, marker: &[u8]) -> bool {
        let hay = std::fs::read(path).unwrap();
        hay.windows(marker.len()).any(|w| w == marker)
    }

    fn paths(snaps: &[Snapshot]) -> Vec<PathBuf> {
        snaps.iter().map(|s| s.path.clone()).collect()
    }

    fn quick_check(path: &Path) {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let r: String = conn
            .query_row("PRAGMA quick_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(r, "ok", "{}", path.display());
    }

    fn side(path: &Path, suffix: &str) -> PathBuf {
        let mut s = path.as_os_str().to_os_string();
        s.push(suffix);
        PathBuf::from(s)
    }

    fn insert_torrent(conn: &Connection, id: i64, hash: [u8; 20], name: &str) {
        conn.execute(
            "INSERT INTO torrents (id, info_hash, name, size, piece_len, piece_count,
                 file_count, info_size, flags, discovered_at, metadata_at, last_seen_at)
             VALUES (?1, ?2, ?3, 0, 0, 0, 0, 0, 0, 0, 0, 0)",
            params![id, &hash[..], name],
        )
        .unwrap();
        // A child row, which must go with it (ON DELETE CASCADE).
        conn.execute(
            "INSERT INTO torrent_files (torrent_id, codec, data) VALUES (?1, 0, ?2)",
            params![id, format!("files of {name}").into_bytes()],
        )
        .unwrap();
    }

    fn quarantine(conn: &Connection, hash: [u8; 20], rule: &str, sealed: &[u8], expires_at: i64) {
        conn.execute(
            "INSERT INTO quarantine (hash, rule, sealed, at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![&hash[..], rule, sealed, expires_at - 30 * DAY, expires_at],
        )
        .unwrap();
    }

    /// A snapshot of the live store, as `schema` takes it, dated `at`.
    fn take(store: &Store, db: &Path, version: i64, at: i64) -> PathBuf {
        let path = crate::schema::snapshot_path(db, version);
        store
            .connection()
            .execute("VACUUM INTO ?1", [path.to_string_lossy()])
            .unwrap();
        set_modified(&path, at).unwrap();
        path
    }

    /// A database at schema `version`, built from this build's own
    /// migrations: what a snapshot taken before migration `version + 1`
    /// holds.
    fn fixture(path: &Path, version: i64) -> Connection {
        let conn = Connection::open(path).unwrap();
        // V26's statements call the pair functions, as on every store
        // connection.
        crate::pair_key::ensure_registered(&conn).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (
                 version    INTEGER PRIMARY KEY,
                 applied_at INTEGER NOT NULL
             ) STRICT;",
        )
        .unwrap();
        // In one transaction, as the store migrates: on their own, the
        // statements are hundreds of commits, each flushed to disk.
        conn.execute_batch("BEGIN").unwrap();
        for (v, sql) in MIGRATIONS.iter().filter(|(v, _)| *v <= version) {
            conn.execute_batch(sql).unwrap();
            conn.execute(
                "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, 0)",
                [v],
            )
            .unwrap();
        }
        conn.execute_batch("COMMIT").unwrap();
        conn
    }

    /// The deletion journal, by hash.
    fn journal(store: &Store) -> Vec<([u8; 20], i64)> {
        let mut stmt = store
            .connection()
            .prepare("SELECT hash, at FROM snapshot_deletions ORDER BY hash")
            .unwrap();
        stmt.query_map([], |r| {
            Ok((r.get::<_, Vec<u8>>(0)?.try_into().unwrap(), r.get(1)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    /// Dates the whole journal `at` on the tests' clock: the trigger uses
    /// the real one.
    fn stamp(store: &Store, at: i64) {
        store
            .connection()
            .execute("UPDATE snapshot_deletions SET at = ?1", [at])
            .unwrap();
    }

    /// Now, from the clock the trigger and the V12 repair write with. On
    /// Windows SQLite reads a coarser clock than `SystemTime::now`, which
    /// can still be in the previous second.
    fn db_clock() -> i64 {
        Connection::open_in_memory()
            .unwrap()
            .query_row("SELECT unixepoch()", [], |r| r.get(0))
            .unwrap()
    }

    fn journal_row(store: &Store, hash: [u8; 20], at: i64) {
        store
            .connection()
            .execute(
                "INSERT INTO snapshot_deletions (hash, at) VALUES (?1, ?2)",
                params![&hash[..], at],
            )
            .unwrap();
    }

    fn live(dir: &Path) -> (Store, PathBuf) {
        let db = dir.join("lodestar.db");
        let store = Store::open(&db, StoreConfig::default()).unwrap();
        // Never restored: its snapshots store only what it once did.
        crate::pair_use::restored(store.connection(), 0).unwrap();
        (store, db)
    }

    #[test]
    fn names_match_the_ones_schema_gives() {
        let pre = |version, repeat| Some(Kind::PreMigration { version, repeat });
        let db = Path::new("/data/lodestar.db");
        let first = crate::schema::snapshot_path(db, 7);
        assert_eq!(
            parse_name("lodestar", first.file_name().unwrap().to_str().unwrap()),
            pre(7, 0)
        );
        assert_eq!(parse_name("lodestar", "lodestar.pre-v4.2.db"), pre(4, 2));
        assert_eq!(
            parse_name("lodestar", "lodestar.before-rollback-20261022-000000.db"),
            Some(Kind::BeforeRollback)
        );
        for bad in [
            "lodestar.pre-v.db",
            "lodestar.pre-v4..db",
            "lodestar.pre-v4.x.db",
            "lodestar.pre-v4.db-wal",
            "lodestar.pre-v4.db-journal",
            "other.pre-v4.db",
            "lodestar.pre-v-1.db",
            "lodestar.pre-v99999999999.db",
            "lodestar.before-rollback-2026102-000000.db",
            "lodestar.before-rollback-20261022-00000x.db",
            "lodestar.before-rollback-20261022-000000.db-wal",
            "lodestar.before-rollback-.db",
            "lodestar.rollback-20261022-000000.tmp",
            "lodestar.db",
        ] {
            assert_eq!(parse_name("lodestar", bad), None, "{bad}");
        }
    }

    /// Every file and folder name in `dir`, and one level below, sorted.
    fn tree(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let name = e.file_name().into_string().unwrap();
            if e.file_type().unwrap().is_dir() {
                for f in std::fs::read_dir(e.path()).unwrap() {
                    out.push(format!(
                        "{name}/{}",
                        f.unwrap().file_name().to_str().unwrap()
                    ));
                }
            }
            out.push(name);
        }
        out.sort();
        out
    }

    /// Writes `name` in `dir`, taken at `at`.
    fn snap_file(dir: &Path, name: &str, at: i64) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, name.as_bytes()).unwrap();
        set_modified(&path, at).unwrap();
        path
    }

    /// X-aud-snapshot-space: the cap deletes only the oldest of this
    /// store's own pre-migration snapshots (with their side files), and
    /// nothing else in the folder, whatever its name or age.
    #[test]
    fn the_cap_removes_only_the_oldest_of_lodestars_own_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let db = d.join("lodestar.db");
        std::fs::write(&db, b"live").unwrap();
        snap_file(d, "lodestar.pre-v13.db", T - 40 * DAY);
        snap_file(d, "lodestar.pre-v13.db-wal", T - 40 * DAY);
        snap_file(d, "lodestar.pre-v13.db-shm", T - 40 * DAY);
        snap_file(d, "lodestar.pre-v14.db", T - 30 * DAY);
        snap_file(d, "lodestar.pre-v15.db", T - 20 * DAY);
        snap_file(d, "lodestar.pre-v16.db", T - 10 * DAY);
        snap_file(d, "lodestar.pre-v17.db", T);
        // Not snapshots this build made for this store: all older.
        let old = T - 300 * DAY;
        let others = [
            "lodestar.before-rollback-20260101-000000.db",
            "lodestar.rollback-20260101-000000.tmp",
            "lodestar.pre-v12.db.tmp",
            "lodestar.pre-v12.db.bak",
            "lodestar.pre-v12.db-journal",
            "lodestar.pre-v.db",
            "lodestar.pre-vx.db",
            "lodestar.PRE-V12.db",
            "lodestar.db.pre-v12.db",
            "lodestarx.pre-v12.db",
            "other.pre-v12.db",
            "lodestar.pre-v12",
            "lodestar.db-wal",
            "notes.txt",
        ];
        for name in others {
            snap_file(d, name, old);
        }
        // A folder with a snapshot's name, and an unrelated folder.
        std::fs::create_dir(d.join("lodestar.pre-v11.db")).unwrap();
        snap_file(&d.join("lodestar.pre-v11.db"), "inside", old);
        std::fs::create_dir(d.join("keep")).unwrap();
        snap_file(&d.join("keep"), "lodestar.pre-v10.db", old);
        let before = tree(d);

        let failed = cap_pre_migration(&db, "lodestar.pre-v17.db", 3);
        assert!(failed.is_empty(), "{failed:?}");
        let gone: Vec<&str> = before
            .iter()
            .map(String::as_str)
            .filter(|n| !tree(d).iter().any(|m| m == n))
            .collect();
        assert_eq!(
            gone,
            [
                "lodestar.pre-v13.db",
                "lodestar.pre-v13.db-shm",
                "lodestar.pre-v13.db-wal",
                "lodestar.pre-v14.db"
            ]
        );
        assert_eq!(
            paths(&list(&db).unwrap())
                .iter()
                .map(|p| p.file_name().unwrap().to_str().unwrap().to_string())
                .collect::<Vec<_>>(),
            [
                "lodestar.pre-v15.db",
                "lodestar.pre-v16.db",
                "lodestar.pre-v17.db",
                "lodestar.before-rollback-20260101-000000.db"
            ]
        );
        assert_eq!(std::fs::read(&db).unwrap(), b"live");

        // At or under the cap, nothing goes.
        let now = tree(d);
        assert!(cap_pre_migration(&db, "lodestar.pre-v17.db", 3).is_empty());
        assert!(cap_pre_migration(&db, "lodestar.pre-v17.db", 9).is_empty());
        assert_eq!(tree(d), now);
    }

    /// A symlink with a snapshot's name isn't one, and its target is never
    /// touched.
    #[cfg(unix)]
    #[test]
    fn the_cap_leaves_a_symlink_and_its_target() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let d = dir.path();
        let db = d.join("lodestar.db");
        let target = snap_file(outside.path(), "precious.db", T - 300 * DAY);
        std::os::unix::fs::symlink(&target, d.join("lodestar.pre-v2.db")).unwrap();
        snap_file(d, "lodestar.pre-v3.db", T - 20 * DAY);
        snap_file(d, "lodestar.pre-v4.db", T);
        assert!(cap_pre_migration(&db, "lodestar.pre-v4.db", 1).is_empty());
        assert!(d.join("lodestar.pre-v2.db").symlink_metadata().is_ok());
        assert_eq!(std::fs::read(&target).unwrap(), b"precious.db");
        assert!(!d.join("lodestar.pre-v3.db").exists());
        assert!(d.join("lodestar.pre-v4.db").exists());
    }

    /// The snapshot the migration just took, which a rollback of this
    /// version restores, is kept even when its time reads oldest (a clock
    /// set back) or can't be read, and even with a cap of 0.
    #[test]
    fn the_cap_always_keeps_the_rollback_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let db = d.join("t.db");
        snap_file(d, "t.pre-v5.db", T - 50 * DAY);
        snap_file(d, "t.pre-v6.db", T - 40 * DAY);
        snap_file(d, "t.pre-v7.db", T - 30 * DAY);
        // The one just taken, dated before all of them.
        snap_file(d, "t.pre-v8.db", T - 90 * DAY);
        let names =
            |db: &Path| -> Vec<String> { list(db).unwrap().into_iter().map(|s| s.name).collect() };

        assert!(cap_pre_migration(&db, "t.pre-v8.db", 2).is_empty());
        assert_eq!(names(&db), ["t.pre-v7.db", "t.pre-v8.db"]);
        assert!(cap_pre_migration(&db, "t.pre-v8.db", 1).is_empty());
        assert_eq!(names(&db), ["t.pre-v8.db"]);
        assert!(cap_pre_migration(&db, "t.pre-v8.db", 0).is_empty());
        assert_eq!(names(&db), ["t.pre-v8.db"]);

        // A repeat snapshot of the same migration is told apart by name.
        snap_file(d, "t.pre-v8.1.db", T);
        assert!(cap_pre_migration(&db, "t.pre-v8.db", 1).is_empty());
        assert_eq!(names(&db), ["t.pre-v8.db"]);
    }

    /// Earlier repeats of a migration, which no rollback restores while a
    /// later one is there, go before the snapshots of older versions,
    /// whatever their times.
    #[test]
    fn the_cap_removes_superseded_repeats_first() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let db = d.join("t.db");
        snap_file(d, "t.pre-v19.db", T - 60 * DAY);
        snap_file(d, "t.pre-v20.db", T - 50 * DAY);
        // A failed try's repeats of migration 21, the oldest of them
        // dated after everything else.
        snap_file(d, "t.pre-v21.db", T - 3 * DAY);
        snap_file(d, "t.pre-v21.1.db", T - 2 * DAY);
        snap_file(d, "t.pre-v21.2.db", T - DAY);
        // An earlier repeat of an older migration is superseded too.
        snap_file(d, "t.pre-v18.db", T - 90 * DAY);
        snap_file(d, "t.pre-v18.1.db", T - 80 * DAY);
        // The migration that succeeded took the newest repeat of 21.
        snap_file(d, "t.pre-v21.3.db", T);
        let names =
            |db: &Path| -> Vec<String> { list(db).unwrap().into_iter().map(|s| s.name).collect() };

        assert!(cap_pre_migration(&db, "t.pre-v21.3.db", 4).is_empty());
        assert_eq!(
            names(&db),
            [
                "t.pre-v18.1.db",
                "t.pre-v19.db",
                "t.pre-v20.db",
                "t.pre-v21.3.db"
            ]
        );
        // Then the oldest by time, as before.
        assert!(cap_pre_migration(&db, "t.pre-v21.3.db", 3).is_empty());
        assert_eq!(
            names(&db),
            ["t.pre-v19.db", "t.pre-v20.db", "t.pre-v21.3.db"]
        );

        // A repeat's number isn't its age: a later snapshot of migration
        // 21 took the free `t.pre-v21.db`, so `t.pre-v21.3.db` is the one
        // superseded, and goes first.
        snap_file(d, "t.pre-v21.db", T + DAY);
        snap_file(d, "t.pre-v22.db", T + 2 * DAY);
        assert!(cap_pre_migration(&db, "t.pre-v22.db", 4).is_empty());
        assert_eq!(
            names(&db),
            [
                "t.pre-v19.db",
                "t.pre-v20.db",
                "t.pre-v21.db",
                "t.pre-v22.db"
            ]
        );
    }

    #[test]
    fn stage_names_are_only_a_rollbacks() {
        for name in [
            "lodestar.rollback-20261030-120000.tmp",
            "lodestar.rollback-20261030-120000.tmp-wal",
            "lodestar.rollback-20261030-120000.tmp-shm",
            "lodestar.rollback-20261030-120000.tmp-journal",
        ] {
            assert!(is_stage("lodestar", name), "{name}");
        }
        for name in [
            "lodestar.db",
            "lodestar.pre-v4.db",
            "lodestar.rollback-20261030-120000.tmp.bak",
            "lodestar.rollback-2026103-120000.tmp",
            "lodestar.rollback-20261030x120000.tmp",
            "other.rollback-20261030-120000.tmp",
            "lodestar.before-rollback-20261030-120000.db",
        ] {
            assert!(!is_stage("lodestar", name), "{name}");
        }
    }

    /// A rollback's copy loses what the store deleted, at any schema with
    /// a plan, keeps the journal when it has one, and is refused at a
    /// schema without. The whole journal applies, not only the rows from
    /// a day before the copy's time: a snapshot copied without keeping
    /// its time looks taken after deletions it still holds.
    #[test]
    fn purge_for_restore_applies_the_journal_to_a_copy() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        journal_row(&store, [5; 20], T);
        journal_row(&store, [6; 20], T - 10 * DAY);
        for version in [3, 11, 12, Plan::KNOWN_THROUGH] {
            let copy = dir.path().join(format!("copy-v{version}.tmp"));
            let conn = fixture(&copy, version);
            insert_torrent(&conn, 1, [5; 20], "deleted since");
            insert_torrent(&conn, 2, [6; 20], "deleted before its time");
            insert_torrent(&conn, 3, [7; 20], "kept");
            drop(conn);
            // Dated well after both deletions, as `cp` without `-p` dates it.
            set_modified(&copy, T + 30 * DAY).unwrap();
            let n = purge_for_restore(store.connection(), &copy, T + 31 * DAY).unwrap();
            assert_eq!(n, Some(2), "v{version}");
            assert!(
                !contains(&copy, b"files of deleted before its time"),
                "v{version}"
            );
            assert!(!contains(&copy, b"files of deleted since"), "v{version}");
            assert!(!side(&copy, "-wal").exists());
            quick_check(&copy);
            let conn = Connection::open(&copy).unwrap();
            let names: Vec<String> = conn
                .prepare("SELECT name FROM torrents")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            assert_eq!(names, ["kept"], "v{version}");
            if version >= 12 {
                let rows: Vec<(Vec<u8>, i64)> = conn
                    .prepare("SELECT hash, at FROM snapshot_deletions ORDER BY hash")
                    .unwrap()
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                    .unwrap()
                    .map(Result::unwrap)
                    .collect();
                // The purge's own delete is journalled at the real time,
                // which the carried row's older one doesn't move back.
                assert_eq!(rows.len(), 2, "v{version}");
                assert_eq!(rows[0].0, vec![5; 20]);
                assert!(rows[0].1 >= T);
                assert_eq!(rows[1].0, vec![6; 20]);
                assert!(rows[1].1 >= T - 10 * DAY);
            }
        }
        let copy = dir.path().join("copy-new.tmp");
        let conn = fixture(&copy, Plan::KNOWN_THROUGH);
        insert_torrent(&conn, 1, [5; 20], "deleted since");
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, 0)",
            [Plan::KNOWN_THROUGH + 1],
        )
        .unwrap();
        drop(conn);
        assert!(!can_purge(Plan::KNOWN_THROUGH + 1));
        let n = purge_for_restore(store.connection(), &copy, T + DAY).unwrap();
        assert_eq!(n, None);
    }

    /// A store rolled back already can be older than the copy: what its
    /// schema lacks takes nothing from the copy, but its journal and holds
    /// still do, and both are carried into the copy.
    #[test]
    fn purge_for_restore_from_an_older_store() {
        let dir = tempfile::tempdir().unwrap();
        for live_version in [3, 9, 11, 12] {
            let live = fixture(
                &dir.path().join(format!("live-v{live_version}.db")),
                live_version,
            );
            if live_version >= 12 {
                live.execute(
                    "INSERT INTO snapshot_deletions (hash, at) VALUES (?1, ?2)",
                    params![&[5u8; 20][..], T],
                )
                .unwrap();
            }
            if live_version >= 4 {
                live.execute(
                    "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'CS-3', ?2)",
                    params![&[6u8; 20][..], T],
                )
                .unwrap();
            }
            if live_version >= 10 {
                // Its log isn't empty, so it wasn't cleared.
                live.execute(
                    "INSERT INTO query_log (at, query, latency_us) VALUES (?1, 'live', 0)",
                    [T - DAY],
                )
                .unwrap();
            }
            let copy = dir.path().join(format!("copy-for-v{live_version}.tmp"));
            let conn = fixture(&copy, Plan::KNOWN_THROUGH);
            insert_torrent(&conn, 1, [5; 20], "deleted since");
            conn.execute(
                "INSERT INTO query_log (at, query, latency_us) VALUES (?1, 'kept', 0)",
                [T],
            )
            .unwrap();
            insert_torrent(&conn, 2, [6; 20], "held since");
            drop(conn);
            let n = purge_for_restore(&live, &copy, T + DAY).unwrap();
            let expect = usize::from(live_version >= 12) + usize::from(live_version >= 4);
            assert_eq!(n, Some(expect), "v{live_version}");
            let conn = Connection::open(&copy).unwrap();
            let logged: i64 = conn
                .query_row("SELECT count(*) FROM query_log", [], |r| r.get(0))
                .unwrap();
            assert_eq!(logged, 1, "v{live_version}");
            let tombstones: Vec<Vec<u8>> = conn
                .prepare("SELECT hash FROM tombstones")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            let held = if live_version >= 4 {
                vec![vec![6; 20]]
            } else {
                vec![]
            };
            assert_eq!(tombstones, held, "v{live_version}");
            // The journal row is merged, at its time (the purge's own
            // delete is journalled at the real one, which is earlier).
            let rows: Vec<(Vec<u8>, i64)> = conn
                .prepare("SELECT hash, at FROM snapshot_deletions WHERE hash = ?1")
                .unwrap()
                .query_map([&[5u8; 20][..]], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            if live_version >= 12 {
                assert_eq!(rows.len(), 1, "v{live_version}");
                assert!(rows[0].1 >= T, "v{live_version}");
            } else {
                assert!(rows.is_empty(), "v{live_version}");
            }
        }
    }

    /// A rollback's merge never replaces a kept hold with another, even a
    /// later adult one, whichever side holds it: only the kept hold's own
    /// release lifts it, and a release by rule could free the other.
    #[test]
    fn a_rollback_keeps_a_kept_hold_over_any_other() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        let [kept] = crate::KEPT_RULES;
        let c = store.connection();
        // In the store: a kept hold the copy has a later adult one for,
        // and a later adult hold over the copy's kept one.
        quarantine(c, [30; 20], kept, b"kept-live", T + 400 * DAY);
        quarantine(c, [31; 20], "U-1+adult", b"adult-live", T + 400 * DAY);
        // The floor outranks a kept hold, whichever side holds which.
        let [floor, ..] = crate::FLOOR_RULES;
        quarantine(c, [32; 20], kept, b"kept-live", T + 400 * DAY);
        quarantine(c, [33; 20], floor, b"floor-live", T + 100 * DAY);
        // And in the tombstones, both ways.
        let tomb = |conn: &Connection, h: u8, rule: &str, at: i64| {
            conn.execute(
                "INSERT INTO tombstones (hash, rule, at) VALUES (?1, ?2, ?3)",
                params![&[h; 20][..], rule, at],
            )
            .unwrap();
        };
        tomb(c, 34, kept, T + 50 * DAY);
        tomb(c, 35, floor, T);
        let copy = dir.path().join("kept.tmp");
        let conn = fixture(&copy, Plan::KNOWN_THROUGH);
        quarantine(&conn, [30; 20], "U-1+adult", b"adult-copy", T + 500 * DAY);
        quarantine(
            &conn,
            [31; 20],
            &format!("{kept}+adult"),
            b"kept-copy",
            T + 300 * DAY,
        );
        quarantine(&conn, [32; 20], floor, b"floor-copy", T + 100 * DAY);
        quarantine(&conn, [33; 20], kept, b"kept-copy", T + 400 * DAY);
        tomb(&conn, 34, floor, T);
        tomb(&conn, 35, kept, T + 50 * DAY);
        drop(conn);
        purge_for_restore(store.connection(), &copy, T + 2 * DAY).unwrap();
        assert_eq!(
            rows(&copy, "SELECT hash, rule FROM quarantine ORDER BY hash"),
            [
                format!("h30 {kept}"),
                format!("h31 {kept}+adult"),
                format!("h32 {floor}"),
                format!("h33 {floor}"),
            ]
        );
        assert_eq!(
            rows(
                &copy,
                "SELECT hash, rule FROM tombstones WHERE hash IN (?1, ?2) ORDER BY hash"
                    .replace("?1", "x'2222222222222222222222222222222222222222'")
                    .replace("?2", "x'2323232323232323232323232323232323232323'")
                    .as_str()
            ),
            [format!("h34 {floor}"), format!("h35 {floor}")]
        );
    }

    /// A snapshot's kept hold keeps its sealed name for its own hold time,
    /// then loses it at the next pass, also while the store holds its hash
    /// again under a fresh name: the hold and its signature stay. A pass
    /// with nothing else to do runs for it.
    #[test]
    fn a_snapshots_kept_hold_keeps_its_name_for_its_hold_time() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let [kept] = crate::KEPT_RULES;
        let c = store.connection();
        quarantine(c, [40; 20], kept, b"fresh-name", T + 60 * DAY);
        quarantine(c, [41; 20], kept, b"fresh-name", T + 60 * DAY);
        let snap = crate::schema::snapshot_path(&db, Plan::KNOWN_THROUGH);
        let conn = fixture(&snap, Plan::KNOWN_THROUGH);
        quarantine(&conn, [40; 20], kept, b"kept-marker-over-4e1a", T + DAY);
        quarantine(
            &conn,
            [41; 20],
            kept,
            b"kept-marker-held-7c2b",
            T + 40 * DAY,
        );
        conn.execute("UPDATE quarantine SET sig = 77", []).unwrap();
        drop(conn);
        set_modified(&snap, T).unwrap();
        let r = store.purge_snapshots(T + 2 * DAY, 0);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert!(!contains(&snap, b"kept-marker-over-4e1a"));
        assert!(
            contains(&snap, b"kept-marker-held-7c2b"),
            "its hold time isn't over"
        );
        assert_eq!(
            rows(
                &snap,
                "SELECT hash, rule, sealed IS NULL, sig FROM quarantine ORDER BY hash"
            ),
            [format!("h40 {kept} 1 77"), format!("h41 {kept} 0 77")]
        );
    }

    /// A kept hold the store holds keeps its signature in a snapshot and
    /// in a rollback's copy once the store's own name for it has gone: only
    /// the name goes there. A hold the store doesn't have loses both.
    #[test]
    fn a_kept_hold_keeps_its_signature_in_every_copy() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let [kept] = crate::KEPT_RULES;
        quarantine(store.connection(), [60; 20], kept, b"live-name", T + DAY);
        store
            .connection()
            .execute("UPDATE quarantine SET sig = 88", [])
            .unwrap();
        let with_holds = |path: &Path| {
            let conn = fixture(path, Plan::KNOWN_THROUGH);
            quarantine(&conn, [60; 20], kept, b"kept-sig-marker-60", T + 40 * DAY);
            quarantine(&conn, [61; 20], kept, b"kept-sig-marker-61", T + 40 * DAY);
            conn.execute("UPDATE quarantine SET sig = 88", []).unwrap();
        };
        let snap = crate::schema::snapshot_path(&db, Plan::KNOWN_THROUGH);
        with_holds(&snap);
        set_modified(&snap, T).unwrap();
        let copy = dir.path().join("kept-sig.tmp");
        with_holds(&copy);
        store.purge_filter(T + 2 * DAY, 0).unwrap();
        let r = store.purge_snapshots(T + 2 * DAY, 0);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        purge_for_restore(store.connection(), &copy, T + 2 * DAY).unwrap();
        for path in [&snap, &copy] {
            assert!(!contains(path, b"kept-sig-marker-60"), "{}", path.display());
            assert!(!contains(path, b"kept-sig-marker-61"), "{}", path.display());
            assert_eq!(
                rows(
                    path,
                    "SELECT hash, sealed IS NULL, sig IS NULL FROM quarantine ORDER BY hash"
                ),
                ["h60 1 0", "h61 1 1"],
                "{}",
                path.display()
            );
        }
        assert_eq!(
            rows(&copy, "SELECT sig FROM quarantine WHERE sig IS NOT NULL"),
            ["88"]
        );
    }

    /// A kept hold's signature in a snapshot goes once the store releases
    /// the hold, at the next pass.
    #[test]
    fn a_kept_holds_signature_goes_with_its_release_in_a_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let [kept] = crate::KEPT_RULES;
        quarantine(store.connection(), [70; 20], kept, b"live-name", T + DAY);
        store
            .connection()
            .execute("UPDATE quarantine SET sig = 88", [])
            .unwrap();
        let snap = crate::schema::snapshot_path(&db, Plan::KNOWN_THROUGH);
        let conn = fixture(&snap, Plan::KNOWN_THROUGH);
        quarantine(&conn, [70; 20], kept, b"snap-name", T + 40 * DAY);
        conn.execute("UPDATE quarantine SET sig = 88", []).unwrap();
        drop(conn);
        set_modified(&snap, T).unwrap();
        store.purge_filter(T + 2 * DAY, 0).unwrap();
        store.purge_snapshots(T + 2 * DAY, 0);
        let sig = || rows(&snap, "SELECT sealed IS NULL, sig IS NULL FROM quarantine");
        assert_eq!(sig(), ["1 0"], "held: the signature stays");
        store.purge_snapshots(T + 2 * DAY + 1, 0);
        assert_eq!(sig(), ["1 0"], "held: it stays at every pass");
        assert!(store.release(&[70; 20]).unwrap());
        let r = store.purge_snapshots(T + 3 * DAY, 0);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(sig(), ["1 1"], "released: the signature goes");
    }

    /// A rollback's copy holds no kept hold's sealed name past its hold
    /// time, even one the store hasn't yet purged itself: the hold stays.
    #[test]
    fn a_restored_copy_holds_no_kept_name_past_its_hold_time() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        let [kept] = crate::KEPT_RULES;
        quarantine(
            store.connection(),
            [50; 20],
            kept,
            b"kept-marker-live-1d",
            T + DAY,
        );
        let copy = dir.path().join("kept-name.tmp");
        let conn = fixture(&copy, Plan::KNOWN_THROUGH);
        quarantine(&conn, [50; 20], kept, b"kept-marker-copy-2e", T + DAY);
        drop(conn);
        purge_for_restore(store.connection(), &copy, T + 2 * DAY).unwrap();
        assert!(!contains(&copy, b"kept-marker-live-1d"));
        assert!(!contains(&copy, b"kept-marker-copy-2e"));
        assert_eq!(
            rows(&copy, "SELECT hash, rule, sealed IS NULL FROM quarantine"),
            [format!("h50 {kept} 1")]
        );
    }

    /// A rollback brings why each drop by file sizes stands, and the
    /// sizes, to a copy that has a place for them; an older copy keeps its
    /// schema, and its drops then record no cause. Either way every drop
    /// stands as long as something on the floor gives it.
    #[test]
    fn a_rollback_carries_the_causes_of_drops_by_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _db) = live(dir.path());
        let payload = crate::hold_sig::Payload {
            sig: 400,
            files: Some(3),
            bytes: Some(9_000),
        };
        let mut evidence = vec![crate::size_drops::PAYLOAD_EVIDENCE];
        evidence.extend(400u64.to_le_bytes());
        for (h, rule, held, evidence, sig) in [
            (
                [40; 20],
                "CS-2a",
                crate::Held::Quarantine,
                &[][..],
                Some(payload),
            ),
            (
                [41; 20],
                crate::size_drops::RULE,
                crate::Held::Tombstone,
                &evidence[..],
                None,
            ),
            (
                [42; 20],
                crate::size_drops::RULE,
                crate::Held::Tombstone,
                &evidence[..],
                None,
            ),
        ] {
            let sigs: Vec<_> = sig.map(|p| (h, p)).into_iter().collect();
            store
                .write(&crate::WriteBatch {
                    filtered: &[crate::Filtered {
                        hashes: &[h],
                        rule,
                        action: 3 | crate::LISTED,
                        held: Some(held),
                        sealed: None,
                        evidence,
                        at: T,
                        expires_at: T + 30 * DAY,
                        adult_hold: false,
                    }],
                    hold_sigs: &sigs,
                    ..Default::default()
                })
                .unwrap();
            if sig.is_some() {
                store.confirm_cs(&h, 0, T).unwrap();
            }
        }
        store
            .connection()
            .execute(
                "INSERT INTO quarantine (hash, rule, at, expires_at, listed)
                 VALUES (?1, 'CS-3a', ?2, ?3, 1)",
                params![&[43u8; 20][..], T, T + 30 * DAY],
            )
            .unwrap();

        let copy = dir.path().join("causes.tmp");
        // The copy's own drop, by a signature only its floor has.
        fixture(&copy, Plan::KNOWN_THROUGH)
            .execute_batch(
                "INSERT INTO cs_sigs (sig, added_at) VALUES (5, 0);
                 INSERT INTO tombstones (hash, rule, at) VALUES (zeroblob(20), 'CS-8a', 0);
                 INSERT INTO cs_sig_drops (hash, sig) VALUES (zeroblob(20), 5);
                 INSERT INTO tombstones (hash, rule, at)
                     VALUES (unhex(replace(hex(zeroblob(20)), '00', '2A')), 'CS-3a+adult', 0);
                 INSERT INTO cs_hashes (hash, origin, added_at)
                     VALUES (unhex(replace(hex(zeroblob(20)), '00', '28')), 2, 0);",
            )
            .unwrap();
        purge_for_restore(store.connection(), &copy, T + DAY).unwrap();
        assert_eq!(
            rows(&copy, "SELECT hash, sig FROM cs_sig_drops ORDER BY hash"),
            ["h0 5", "h41 400", "h42 400"]
        );
        assert_eq!(
            rows(&copy, "SELECT sig, files, bytes FROM cs_sigs ORDER BY sig"),
            ["5 Null Null", "400 3 9000"]
        );
        assert_eq!(
            rows(&copy, "SELECT hash, listed FROM tombstones ORDER BY hash"),
            ["h0 Null", "h41 1", "h42 Null"],
            "a mark comes with the hold it's of"
        );
        assert_eq!(
            rows(&copy, "SELECT hash, rule, listed FROM quarantine"),
            ["h43 CS-3a 1"]
        );
        let mut back = Store::open(&copy, StoreConfig::default()).unwrap();
        assert_eq!(back.release_unfounded(|_| {}).unwrap(), 0);
        back.take_back_cs(&[[40; 20]]).unwrap();
        assert_eq!(back.release_unfounded(|_| {}).unwrap(), 1);
        assert_eq!(
            rows(&copy, "SELECT hash FROM tombstones ORDER BY hash"),
            ["h0", "h42"],
            "the copy's adult hold outlasts the drop"
        );
        // The copy's import of the same hash stays.
        assert_eq!(rows(&copy, "SELECT hash, origin FROM cs_hashes"), ["h40 2"]);
        drop(back);

        let old = dir.path().join("causes-v28.tmp");
        drop(fixture(&old, 28));
        purge_for_restore(store.connection(), &old, T + DAY).unwrap();
        assert_eq!(rows(&old, "SELECT sig FROM cs_sigs"), ["400"]);
        let mut back = Store::open(&old, StoreConfig::default()).unwrap();
        assert!(rows(&old, "SELECT hash FROM cs_sig_drops").is_empty());
        assert_eq!(back.release_unfounded(|_| {}).unwrap(), 0);
        assert!(back.tombstone_row(&[41; 20]).unwrap().is_some());
        // Its last size entry takes it along.
        back.take_back_cs(&[[40; 20]]).unwrap();
        assert_eq!(back.release_unfounded(|_| {}).unwrap(), 2);
        assert!(back.tombstone_row(&[41; 20]).unwrap().is_none());
    }

    /// A drop of hash `h` by signature 9, which is on `c`'s floor.
    fn dropped_by_sizes(c: &Connection, h: u8) {
        c.execute_batch(&format!(
            "INSERT INTO cs_sigs (sig, added_at) VALUES (9, 1);
             INSERT INTO tombstones (hash, rule, at) VALUES (x'{0}', 'CS-8a', {T});
             INSERT INTO cs_sig_drops (hash, sig) VALUES (x'{0}', 9);",
            format!("{h:02x}").repeat(20)
        ))
        .unwrap();
    }

    /// A tombstone as its table holds it.
    fn put_tombstone(c: &Connection, h: u8, rule: &str, at: i64) {
        c.execute(
            "INSERT INTO tombstones (hash, rule, at) VALUES (?1, ?2, ?3)",
            params![&[h; 20][..], rule, at],
        )
        .unwrap();
    }

    /// The store has a drop by sizes where the copy has only an adult hold,
    /// or the other way round. After the rollback, ending the adult hold
    /// leaves the hash held for as long as the signature is on the floor,
    /// whether or not the copy has a place for causes.
    #[test]
    fn a_rollback_never_leaves_an_adult_hold_alone_over_a_drop_by_sizes() {
        for schema in [28, Plan::KNOWN_THROUGH] {
            for adult_in_copy in [true, false] {
                for expired in [false, true] {
                    let what = format!("V{schema}, {adult_in_copy}, {expired}");
                    let dir = tempfile::tempdir().unwrap();
                    let (store, _db) = live(dir.path());
                    let copy = dir.path().join("adult.tmp");
                    let conn = fixture(&copy, schema);
                    let adult = |c: &Connection| {
                        if expired {
                            c.execute(
                                "INSERT INTO quarantine (hash, rule, at, expires_at)
                                 VALUES (?1, 'CS-3a+adult', ?2, ?2)",
                                params![&[60u8; 20][..], T],
                            )
                            .unwrap();
                        } else {
                            put_tombstone(c, 60, "CS-3a+adult", T + 5);
                        }
                    };
                    if adult_in_copy {
                        adult(&conn);
                        dropped_by_sizes(store.connection(), 60);
                    } else if schema == 28 {
                        adult(store.connection());
                        conn.execute("INSERT INTO cs_sigs (sig, added_at) VALUES (9, 1)", [])
                            .unwrap();
                        put_tombstone(&conn, 60, "CS-8a", T);
                    } else {
                        adult(store.connection());
                        dropped_by_sizes(&conn, 60);
                    }
                    drop(conn);
                    purge_for_restore(store.connection(), &copy, T + DAY).unwrap();
                    let rule = "SELECT rule FROM tombstones WHERE hash = unhex(replace(hex(zeroblob(20)), '00', '3C'))";
                    let mut back = Store::open(&copy, StoreConfig::default()).unwrap();
                    let over = schema != 28;
                    assert_eq!(
                        rows(&copy, rule),
                        [if over { "CS-3a+adult" } else { "CS-8a" }],
                        "{what}"
                    );
                    let mut freed = Vec::new();
                    back.release_rules(&["CS-3a".into()], |hs| freed.extend_from_slice(hs))
                        .unwrap();
                    assert!(freed.is_empty(), "{what}");
                    assert_eq!(rows(&copy, rule), ["CS-8a"], "{what}");
                }
            }
        }
    }

    /// A rule of yours that's gone releases its adult hold in the copy, and
    /// the drop by sizes under it stands again.
    #[test]
    fn a_drop_by_sizes_stands_again_when_a_rollback_ends_the_row_over_it() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        store
            .connection()
            .execute(
                "INSERT INTO pack_switches (id, enabled) VALUES (?1, 0)",
                [PACK_RULES[0].0],
            )
            .unwrap();
        // A pair of its hash the store dropped stays, as the drop uses it.
        let pair = [[60u8; 20], [63; 20]];
        crate::pairs::record(store.connection(), &pair).unwrap();
        crate::pair_use::forget(store.connection(), &pair).unwrap();
        let copy = dir.path().join("ended.tmp");
        let conn = fixture(&copy, Plan::KNOWN_THROUGH);
        crate::pairs::record(&conn, &pair).unwrap();
        dropped_by_sizes(&conn, 60);
        conn.execute(
            "UPDATE tombstones SET rule = ?1",
            [crate::held_rule(PACK_RULES[0].1[0], true)],
        )
        .unwrap();
        drop(conn);
        purge_for_restore(store.connection(), &copy, T + DAY).unwrap();
        assert_eq!(
            rows(&copy, "SELECT hash, rule FROM tombstones"),
            ["h60 CS-8a"]
        );
        assert_eq!(rows(&copy, "SELECT count(*) FROM swarm_pair_keys"), ["2"]);
    }

    /// The reports of workers under a drop by sizes are the store's: what it
    /// keeps, what it has as a row where the copy has a drop, and none the
    /// copy alone has, which lapsed or whose worker was revoked.
    #[test]
    fn a_rollback_brings_the_workers_reports_under_drops() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        let note = |c: &Connection, h: u8, rule: &str| {
            c.execute(
                "INSERT INTO cs_drop_reports (hash, rule, at) VALUES (?1, ?2, ?3)",
                params![&[h; 20][..], rule, T],
            )
            .unwrap();
        };
        let c = store.connection();
        put_tombstone(c, 61, "CS-8a", T);
        note(c, 61, "worker-floor:7");
        put_tombstone(c, 62, "worker-floor:7", T);
        put_tombstone(c, 64, "worker-floor:7", T);
        let copy = dir.path().join("reports.tmp");
        let conn = fixture(&copy, Plan::KNOWN_THROUGH);
        put_tombstone(&conn, 61, "worker-floor:7", T - 5);
        put_tombstone(&conn, 62, "CS-8a", T - 5);
        put_tombstone(&conn, 63, "CS-8a", T - 5);
        note(&conn, 63, "worker-floor:8");
        drop(conn);
        purge_for_restore(c, &copy, T + DAY).unwrap();
        assert_eq!(
            rows(&copy, "SELECT hash, rule FROM tombstones ORDER BY hash"),
            ["h61 CS-8a", "h62 CS-8a", "h63 CS-8a", "h64 worker-floor:7"]
        );
        assert_eq!(
            rows(
                &copy,
                "SELECT hash, rule FROM cs_drop_reports ORDER BY hash"
            ),
            ["h61 worker-floor:7", "h62 worker-floor:7"]
        );
    }

    /// A report only the copy has never becomes a row there: not when the
    /// rollback itself releases the row over it. The store's report on a
    /// confirmed hash comes along though that has no row.
    #[test]
    fn a_rollback_brings_back_no_report_the_store_let_go_and_loses_none() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _db) = live(dir.path());
        let c = store.connection();
        c.execute(
            "INSERT INTO pack_switches (id, enabled) VALUES (?1, 0)",
            [PACK_RULES[0].0],
        )
        .unwrap();
        let note = |c: &Connection, h: u8, rule: &str| {
            c.execute(
                "INSERT INTO cs_drop_reports (hash, rule, at) VALUES (?1, ?2, ?3)",
                params![&[h; 20][..], rule, T],
            )
            .unwrap();
        };
        note(c, 66, "worker-floor:7");
        store.report_cs_hashes(&[[66; 20]], 1, T).unwrap();
        let copy = dir.path().join("reports-gone.tmp");
        let conn = fixture(&copy, Plan::KNOWN_THROUGH);
        put_tombstone(
            &conn,
            65,
            &crate::held_rule(PACK_RULES[0].1[0], true),
            T - 5,
        );
        note(&conn, 65, "worker-floor:8");
        drop(conn);
        purge_for_restore(store.connection(), &copy, T + DAY).unwrap();
        assert!(rows(&copy, "SELECT hash, rule FROM tombstones").is_empty());
        assert_eq!(
            rows(&copy, "SELECT hash, rule FROM cs_drop_reports"),
            ["h66 worker-floor:7"]
        );
        let mut back = Store::open(&copy, StoreConfig::default()).unwrap();
        assert!(back.take_back_cs(&[[66; 20]]).unwrap().freed.is_empty());
        assert_eq!(
            rows(&copy, "SELECT hash, rule FROM tombstones"),
            ["h66 worker-floor:7"]
        );
    }

    /// A rollback carries a hold's payload signature and the CS-1 entries
    /// that give each CS-8 signature into a copy that has them (V20), and
    /// leaves an older copy's schema as it is.
    #[test]
    fn a_rollback_carries_hold_signatures_into_a_copy_that_has_them() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _db) = live(dir.path());
        let filtered = |h: &'static [[u8; 20]]| crate::Filtered {
            hashes: h,
            rule: "CS-2a",
            action: 3,
            held: Some(crate::Held::Quarantine),
            sealed: Some(b"sealed"),
            evidence: &[],
            at: T,
            expires_at: T + 30 * DAY,
            adult_hold: false,
        };
        for (h, sig) in [(&[[40; 20]], 400), (&[[41; 20]], 410)] {
            store
                .write(&crate::WriteBatch {
                    filtered: &[filtered(h)],
                    hold_sigs: &[(h[0], sig.into())],
                    ..Default::default()
                })
                .unwrap();
        }
        store.confirm_cs(&[41; 20], 0, T).unwrap();

        let copy = dir.path().join("sigs.tmp");
        // The copy's own hold, whose name the store no longer keeps: its
        // signature goes with the name.
        fixture(&copy, Plan::KNOWN_THROUGH)
            .execute(
                "INSERT INTO quarantine (hash, rule, sealed, at, expires_at, sig)
                 VALUES (zeroblob(20), 'CS-3a', x'01', ?1, ?2, 5)",
                params![T, T + 30 * DAY],
            )
            .unwrap();
        purge_for_restore(store.connection(), &copy, T + DAY).unwrap();
        assert_eq!(
            rows(
                &copy,
                "SELECT hash, sealed IS NULL, sig FROM quarantine ORDER BY hash"
            ),
            ["h0 1 Null", "h40 0 400"]
        );
        assert_eq!(rows(&copy, "SELECT sig FROM cs_sigs"), ["410"]);
        assert_eq!(
            rows(&copy, "SELECT hash, sig FROM cs_sig_hashes"),
            ["h41 410"]
        );

        let old = dir.path().join("sigs-v19.tmp");
        drop(fixture(&old, 19));
        purge_for_restore(store.connection(), &old, T + DAY).unwrap();
        assert_eq!(rows(&old, "SELECT hash FROM quarantine"), ["h40"]);
        assert_eq!(rows(&old, "SELECT sig FROM cs_sigs"), ["410"]);
        // Its entry comes back when the copy is migrated again, and still
        // removes the signature.
        let mut back = Store::open(&old, StoreConfig::default()).unwrap();
        assert_eq!(
            rows(&old, "SELECT hash, sig FROM cs_sig_hashes"),
            ["h41 410"]
        );
        assert_eq!(
            rows(
                &old,
                "SELECT count(*) FROM settings WHERE key LIKE 'filter.cs8.link.%'"
            ),
            ["0"]
        );
        assert_eq!(back.remove_cs(&[[41; 20]]).unwrap(), (1, vec![410]));
        drop(back);

        // An entry removed while the copy ran an older build: its link
        // doesn't come back.
        let gone = dir.path().join("sigs-v19-gone.tmp");
        drop(fixture(&gone, 19));
        purge_for_restore(store.connection(), &gone, T + DAY).unwrap();
        Connection::open(&gone)
            .unwrap()
            .execute("DELETE FROM cs_hashes WHERE hash = ?1", [&[41u8; 20][..]])
            .unwrap();
        drop(Store::open(&gone, StoreConfig::default()).unwrap());
        assert!(rows(&gone, "SELECT hash, sig FROM cs_sig_hashes").is_empty());
        assert_eq!(
            rows(
                &gone,
                "SELECT count(*) FROM settings WHERE key LIKE 'filter.cs8.link.%'"
            ),
            ["0"]
        );
    }

    /// A rollback keeps the copy's own core marker, never the store's: the
    /// restored torrents were judged by the core the copy records. They're
    /// judged again from the start all the same, since the copy now holds
    /// the store's core (switches, signatures, floor lists), and the floor
    /// lists' generation moves past both stores'.
    #[test]
    fn a_rollback_keeps_the_copys_core_marker() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _db) = live(dir.path());
        let pass = crate::CorePass {
            after: 5,
            ..Default::default()
        };
        store.set_core_rejudge(9, &pass).unwrap();
        store.finish_core_rejudge(9).unwrap();
        store.add_cs_sig(77, T).unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO settings (key, value) VALUES (?1, 4)",
                [crate::LISTS_GEN_KEY],
            )
            .unwrap();
        let copy = dir.path().join("marker.tmp");
        drop(fixture(&copy, Plan::KNOWN_THROUGH));
        purge_for_restore(store.connection(), &copy, T + 2 * DAY).unwrap();
        let get = |key: &str| {
            rows(
                &copy,
                &format!("SELECT value FROM settings WHERE key = '{key}'"),
            )
        };
        assert_eq!(get(crate::CORE_JUDGED_KEY), Vec::<String>::new());
        assert_eq!(get(crate::CORE_SEEN_KEY), Vec::<String>::new());
        // Due from the start, at the copy's own version (none: 1).
        assert_eq!(get(crate::CORE_PASS_KEY), ["1"]);
        assert_eq!(get(crate::CORE_AFTER_KEY), ["0"]);
        assert_eq!(rows(&copy, "SELECT sig FROM cs_sigs"), ["77"]);
        assert_eq!(get(crate::LISTS_GEN_KEY), ["5"]);
    }

    /// A rollback moves a library scan's generation past both stores', and
    /// leaves no scan under way and nothing covered: a scanner of either
    /// store records nothing in the copy.
    #[test]
    fn a_rollback_moves_the_scan_generation_past_both() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _db) = live(dir.path());
        for _ in 0..4 {
            store.start_pack_scan(1, "t").unwrap();
            let generation = store.pack_scan().unwrap().unwrap().generation;
            store.stop_pack_scan(generation).unwrap();
        }
        let live_gen = store.pack_scan_generation_for_tests();
        assert_eq!(live_gen, 4);
        let copy = dir.path().join("scan.tmp");
        drop(fixture(&copy, Plan::KNOWN_THROUGH));
        purge_for_restore(store.connection(), &copy, T + 2 * DAY).unwrap();
        let get = |key: &str| {
            rows(
                &copy,
                &format!("SELECT value FROM settings WHERE key = '{key}'"),
            )
        };
        assert_eq!(get(crate::PACK_SCAN_GEN_KEY), ["5"]);
        assert_eq!(get(crate::PACK_SCAN_RULES_KEY), Vec::<String>::new());
        assert_eq!(get(crate::PACK_SCAN_COVERED_KEY), Vec::<String>::new());
    }

    /// A rollback whose copy takes core switches, override list entries or
    /// payload signatures that differ from its own, or a live store's under
    /// the core gate, or whose copy was taken with a core re-judge under
    /// way, is gated: its torrents are served once the core re-judge
    /// judges them.
    #[test]
    fn a_rollback_taking_another_core_is_gated() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _db) = live(dir.path());
        let gated = |copy: &std::path::Path| {
            rows(
                copy,
                &format!(
                    "SELECT count(*) FROM settings WHERE key = '{}'",
                    crate::CORE_GATE_KEY
                ),
            ) == ["1"]
        };
        let restored = |store: &Store, name: &str| {
            let copy = dir.path().join(name);
            drop(fixture(&copy, Plan::KNOWN_THROUGH));
            purge_for_restore(store.connection(), &copy, T + 2 * DAY).unwrap();
            copy
        };
        assert!(!gated(&restored(&store, "same.tmp")), "the same core");
        store.set_core_switch("CS-3a", false).unwrap();
        assert!(gated(&restored(&store, "switch.tmp")), "a switch differs");
        store.set_core_switch("CS-3a", true).unwrap();
        assert!(
            gated(&restored(&store, "live.tmp")),
            "the live store's gate"
        );
        // A fresh store: a signature added, and a copy taken with a
        // re-judge under way by a build with no gate.
        let second = dir.path().join("second");
        std::fs::create_dir_all(&second).unwrap();
        let (store, _second_db) = live(&second);
        assert!(!gated(&restored(&store, "fresh.tmp")), "the same core");
        let copy = dir.path().join("passing.tmp");
        drop(fixture(&copy, Plan::KNOWN_THROUGH));
        Connection::open(&copy)
            .unwrap()
            .execute(
                "INSERT INTO settings (key, value) VALUES (?1, 1)",
                [crate::CORE_PASS_KEY],
            )
            .unwrap();
        purge_for_restore(store.connection(), &copy, T + 2 * DAY).unwrap();
        assert!(gated(&copy), "a re-judge under way");
        // Only the signature differs: the live store isn't gated.
        store
            .connection()
            .execute("INSERT INTO cs_sigs (sig, added_at) VALUES (77, ?1)", [T])
            .unwrap();
        assert!(store.core_gate_progress().unwrap().is_none());
        let copy = restored(&store, "sig.tmp");
        assert!(gated(&copy), "a signature differs");
        for key in [crate::CORE_GATE_AFTER_KEY, crate::CORE_GATE_CLAIMS_KEY] {
            let place = format!("SELECT value FROM settings WHERE key = '{key}'");
            assert_eq!(rows(&copy, &place), ["0"], "{key}");
        }
    }

    /// A rollback's copy takes the live store's lists. What's stored in
    /// it under a dropping list that isn't part of the floor (as its v1
    /// hash or its truncated v2 hash): in a V18 copy, put aside until
    /// judged (the bit, its row, logged for the indexer); in an older copy,
    /// whose build doesn't know the put-aside, held as the list holds
    /// (deleted, with a tombstone or a quarantine row with no name, the
    /// strongest action winning), journalled, logged and counted. Either
    /// way the lists epoch moves past both stores'.
    #[test]
    fn a_rollback_copy_follows_the_lists_it_takes() {
        for version in [Plan::KNOWN_THROUGH, 17] {
            let dir = tempfile::tempdir().unwrap();
            let (mut store, _db) = live(dir.path());
            let (dropped, quarantined, both, v2) =
                ([0xd1u8; 20], [0xd2u8; 20], [0xd3u8; 20], [0xd4u8; 20]);
            let mut ids = Vec::new();
            // The quarantining list first, so its id is the lower.
            for (hashes, action, url) in [
                (vec![quarantined, both], 3u8, "https://lists.invalid/q"),
                (vec![dropped, both, v2], 4u8, "https://lists.invalid/d"),
            ] {
                let id = store
                    .add_subscription(&crate::NewSubscription {
                        url,
                        name: "plain",
                        kind: 0,
                        format: None,
                        action,
                        floor: false,
                        interval_secs: 86_400,
                    })
                    .unwrap();
                let data: Vec<u8> = hashes.iter().flatten().copied().collect();
                store
                    .record_refresh(
                        id,
                        T,
                        &crate::Refresh::Updated {
                            data: &data,
                            entries: hashes.len() as i64,
                            etag: None,
                            last_modified: None,
                        },
                    )
                    .unwrap();
                ids.push(id);
            }
            store
                .connection()
                .execute(
                    "UPDATE settings SET value = 3 WHERE key = ?1",
                    [crate::LISTS_EPOCH_KEY],
                )
                .unwrap();
            let copy = dir.path().join("lists.tmp");
            let hybrid = [0xd5u8; 20];
            {
                let c = fixture(&copy, version);
                let mut v2_full = [0x77u8; 32];
                v2_full[..20].copy_from_slice(&v2);
                for (h, h2) in [
                    (dropped, None),
                    (quarantined, None),
                    (both, None),
                    (hybrid, Some(v2_full)),
                    ([0xd6; 20], None),
                ] {
                    c.execute(
                        "INSERT INTO torrents (info_hash, info_hash_v2, name, size, piece_len,
                             piece_count, file_count, info_size, flags, discovered_at,
                             metadata_at, last_seen_at)
                         VALUES (?1, ?2, 'x', 1, 1, 1, 1, 1, 0, 1, 1, 1)",
                        params![&h[..], h2.as_ref().map(|v| &v[..])],
                    )
                    .unwrap();
                }
            }
            let counted = purge_for_restore(store.connection(), &copy, T + 2 * DAY).unwrap();
            let one = |sql: &str| rows(&copy, sql);
            let logged = one("SELECT torrent_id FROM reindex_log ORDER BY torrent_id");
            let epoch = one(&format!(
                "SELECT value FROM settings WHERE key = '{}'",
                crate::LISTS_EPOCH_KEY
            ));
            assert_eq!(epoch, ["4"], "past both stores'");
            assert_eq!(logged, ["1", "2", "3", "4"]);
            if version == Plan::KNOWN_THROUGH {
                let bit = crate::flags::LIST_PENDING;
                assert_eq!(
                    one(&format!(
                        "SELECT id FROM torrents WHERE flags & {bit} ORDER BY id"
                    )),
                    ["1", "2", "3", "4"]
                );
                assert_eq!(
                    one("SELECT id FROM list_pending ORDER BY id"),
                    ["1", "2", "3", "4"]
                );
                assert_eq!(counted, Some(0), "nothing deleted");
            } else {
                assert_eq!(one("SELECT id FROM torrents"), ["5"], "the others held");
                assert_eq!(counted, Some(4), "the held ones counted");
                let (q, d) = (format!("L-{}", ids[0]), format!("L-{}", ids[1]));
                let hex = |h: [u8; 20]| h.iter().map(|b| format!("{b:02X}")).collect::<String>();
                let mut tombs = vec![
                    format!("{} {d}", hex(dropped)),
                    format!("{} {d}", hex(both)),
                    format!("{} {d}", hex(v2)),
                    format!("{} {d}", hex(hybrid)),
                ];
                tombs.sort();
                assert_eq!(
                    one("SELECT hex(hash) || ' ' || rule FROM tombstones ORDER BY hex(hash)"),
                    tombs,
                    "the dropping list wins where both hold it, and every swarm hash is held"
                );
                assert_eq!(
                    one(
                        "SELECT hex(hash) || ' ' || rule || ' ' || (sealed IS NULL) FROM quarantine"
                    ),
                    [format!("{} {q} 1", hex(quarantined))],
                    "a quarantining list's row, with no name"
                );
                let journal = one("SELECT hex(hash) FROM snapshot_deletions ORDER BY hex(hash)");
                for h in [dropped, quarantined, both, hybrid] {
                    assert!(journal.contains(&hex(h)), "journalled: {journal:?}");
                }
            }
        }
    }

    /// A copy at V24 takes, in `swarm_pairs`, the pairs of the hashes it
    /// holds, lists or stores (a hybrid torrent), and no other.
    #[test]
    fn a_plain_copy_takes_only_the_pairs_it_holds_lists_or_stores() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        let (held, held_p, stored, stored_p, other, other_p) = (
            [0xd1u8; 20],
            [0xd2u8; 20],
            [0xd5u8; 20],
            [0xd6u8; 20],
            [0xd3u8; 20],
            [0xd4u8; 20],
        );
        let c = store.connection();
        crate::pairs::record(c, &[held, held_p]).unwrap();
        crate::pairs::record(c, &[stored, stored_p]).unwrap();
        crate::pairs::record(c, &[other, other_p]).unwrap();
        c.execute(
            "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'P-1', 5)",
            [&held[..]],
        )
        .unwrap();
        let copy = dir.path().join("plain.tmp");
        {
            let s = fixture(&copy, 24);
            let mut v2 = [0x55u8; 32];
            v2[..20].copy_from_slice(&stored_p);
            s.execute(
                "INSERT INTO torrents (info_hash, info_hash_v2, name, size, piece_len,
                     piece_count, file_count, info_size, flags, discovered_at, metadata_at,
                     last_seen_at)
                 VALUES (?1, ?2, 'x', 1, 1, 1, 1, 1, 0, 1, 1, 1)",
                params![&stored[..], &v2[..]],
            )
            .unwrap();
        }
        purge_for_restore(store.connection(), &copy, T).unwrap();
        let hex = |h: [u8; 20]| h.iter().map(|b| format!("{b:02X}")).collect::<String>();
        assert_eq!(
            rows(
                &copy,
                "SELECT hex(v1) || ' ' || hex(v2) FROM swarm_pairs ORDER BY 1"
            ),
            [
                format!("{} {}", hex(held), hex(held_p)),
                format!("{} {}", hex(stored), hex(stored_p))
            ],
            "the held hash's pair and the stored hybrid's"
        );
    }

    /// A rollback's copy and the live store's pairs. The purge deletes
    /// what's stored under a held hash's partner, logged and counted. A
    /// copy that knows the pairs takes them, for its build's own checks.
    /// An older copy has them applied: the partner of a hash held there
    /// gets a copy of the hold's tombstone or quarantine row (a floor
    /// hash's, a tombstone under the floor's rule), never a floor entry.
    #[test]
    fn a_rollback_copy_takes_the_live_stores_pairs() {
        for version in [Plan::KNOWN_THROUGH, 18] {
            let dir = tempfile::tempdir().unwrap();
            let (store, _db) = live(dir.path());
            let (t1, t2, q1, q2, f1, f2) = (
                [0xe1u8; 20],
                [0xe2u8; 20],
                [0xe3u8; 20],
                [0xe4u8; 20],
                [0xe5u8; 20],
                [0xe6u8; 20],
            );
            let c = store.connection();
            for (a, b) in [(t1, t2), (q1, q2), (f1, f2)] {
                crate::pairs::record(c, &[a, b]).unwrap();
            }
            c.execute(
                "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'P-1', 5)",
                [&t1[..]],
            )
            .unwrap();
            c.execute(
                "INSERT INTO quarantine (hash, rule, sealed, at, expires_at)
                 VALUES (?1, 'P-2', NULL, 6, ?2)",
                params![&q1[..], T + 9 * DAY],
            )
            .unwrap();
            c.execute(
                "INSERT INTO cs_hashes (hash, origin, added_at) VALUES (?1, 1, 7)",
                [&f1[..]],
            )
            .unwrap();
            let copy = dir.path().join("pairs.tmp");
            {
                let c = fixture(&copy, version);
                for (h, h2) in [
                    (t2, None),
                    ([0xe7; 20], Some(q2)),
                    (f2, None),
                    ([0xe8; 20], None),
                ] {
                    let v2 = h2.map(|h: [u8; 20]| {
                        let mut v = [0x55u8; 32];
                        v[..20].copy_from_slice(&h);
                        v
                    });
                    c.execute(
                        "INSERT INTO torrents (info_hash, info_hash_v2, name, size, piece_len,
                             piece_count, file_count, info_size, flags, discovered_at,
                             metadata_at, last_seen_at)
                         VALUES (?1, ?2, 'x', 1, 1, 1, 1, 1, 0, 1, 1, 1)",
                        params![&h[..], v2.as_ref().map(|v| &v[..])],
                    )
                    .unwrap();
                }
            }
            let counted = purge_for_restore(store.connection(), &copy, T).unwrap();
            let one = |sql: &str| rows(&copy, sql);
            let hex = |h: [u8; 20]| h.iter().map(|b| format!("{b:02X}")).collect::<String>();
            if version == Plan::KNOWN_THROUGH {
                assert_eq!(
                    one("SELECT count(*) FROM swarm_pair_keys"),
                    ["6"],
                    "the live store's pairs"
                );
            }
            // The purge loses what's under a held hash's partner as what's
            // under the hash, whatever the copy's version.
            assert_eq!(counted, Some(3), "the held ones counted");
            assert_eq!(one("SELECT id FROM torrents"), ["4"]);
            if version == Plan::KNOWN_THROUGH {
                let mut restored = Store::open(&copy, StoreConfig::default()).unwrap();
                assert!(restored.sweep_held_stored().unwrap().deleted.is_empty());
            } else {
                assert_eq!(
                    one(
                        "SELECT hex(hash) || ' ' || rule || ' ' || at FROM tombstones
                         ORDER BY hex(hash)"
                    ),
                    [
                        format!("{} P-1 5", hex(t1)),
                        format!("{} P-1 5", hex(t2)),
                        format!("{} CS-1a {T}", hex(f2)),
                    ],
                    "a copy of the hold, and the floor's rule for a floor hash's partner"
                );
                assert_eq!(
                    one(
                        "SELECT hex(hash) || ' ' || rule || ' ' || at FROM quarantine
                         ORDER BY hex(hash)"
                    ),
                    [format!("{} P-2 6", hex(q1)), format!("{} P-2 6", hex(q2))]
                );
                assert_eq!(
                    one("SELECT count(*) FROM cs_hashes"),
                    ["1"],
                    "nothing written into the floor"
                );
            }
        }
    }

    /// A rollback's copy follows a dropping list through a listed hash's
    /// partner, by its own pairs or, for an older copy, by the live
    /// store's: the torrent stored under the partner alone is put aside
    /// (a copy that knows the put-aside) or held as the list holds.
    #[test]
    fn a_rollback_copy_follows_a_list_through_the_pairs() {
        for version in [Plan::KNOWN_THROUGH, 25, 24, 18, 17] {
            let dir = tempfile::tempdir().unwrap();
            let (mut store, _db) = live(dir.path());
            let (listed, partner) = ([0xf1u8; 20], [0xf2u8; 20]);
            crate::pairs::record(store.connection(), &[listed, partner]).unwrap();
            let id = store
                .add_subscription(&crate::NewSubscription {
                    url: "https://lists.invalid/d",
                    name: "plain",
                    kind: 0,
                    format: None,
                    action: 4,
                    floor: false,
                    interval_secs: 86_400,
                })
                .unwrap();
            store
                .record_refresh(
                    id,
                    T,
                    &crate::Refresh::Updated {
                        data: &listed,
                        entries: 1,
                        etag: None,
                        last_modified: None,
                    },
                )
                .unwrap();
            let copy = dir.path().join("pairs-list.tmp");
            {
                let c = fixture(&copy, version);
                for h in [partner, [0xf3; 20]] {
                    c.execute(
                        "INSERT INTO torrents (info_hash, name, size, piece_len, piece_count,
                             file_count, info_size, flags, discovered_at, metadata_at,
                             last_seen_at)
                         VALUES (?1, 'x', 1, 1, 1, 1, 1, 0, 1, 1, 1)",
                        [&h[..]],
                    )
                    .unwrap();
                }
            }
            purge_for_restore(store.connection(), &copy, T).unwrap();
            let one = |sql: &str| rows(&copy, sql);
            if version >= 24 {
                // Through the copy's own pairs: a V24 copy gets the
                // listed hash's pair in `swarm_pairs`.
                assert_eq!(one("SELECT id FROM list_pending"), ["1"], "v{version}");
                assert_eq!(one("SELECT id FROM torrents"), ["1", "2"], "v{version}");
            } else {
                // A build that doesn't read the pairs: held as the list
                // holds, whether or not it knows the put-aside.
                assert_eq!(one("SELECT id FROM torrents"), ["2"], "v{version}");
                // Under the stored row's hash, and through the pair under
                // the listed one too.
                assert_eq!(
                    one("SELECT hex(hash) || ' ' || rule FROM tombstones ORDER BY hash"),
                    [
                        format!("{} L-{id}", "F1".repeat(20)),
                        format!("{} L-{id}", "F2".repeat(20))
                    ],
                    "v{version}"
                );
            }
        }
    }

    /// A snapshot with pair records in the plain form keeps those whose
    /// hashes it holds (a tombstone, a quarantine row, a floor entry),
    /// lists (a floor-marked list, another list, enabled or not) or stores
    /// (a torrent, an unverified item, an import candidate), and none
    /// other.
    /// The pass writes it once: a second pass finds nothing to change, and
    /// its modification time stays the time it was taken.
    #[test]
    fn a_snapshot_keeps_the_pair_records_it_holds_lists_or_stores() {
        for version in [19, 24, 25] {
            let dir = tempfile::tempdir().unwrap();
            let (mut store, db) = live(dir.path());
            let snap = crate::schema::snapshot_path(&db, version + 1);
            let pairs: [([u8; 20], [u8; 20]); 12] = [
                ([0xa1; 20], [0xb1; 20]), // tombstone
                ([0xa2; 20], [0xb2; 20]), // quarantine, under the partner
                ([0xa3; 20], [0xb3; 20]), // floor entry
                ([0xa4; 20], [0xb4; 20]), // floor-marked list
                ([0xa5; 20], [0xb5; 20]), // other enabled list
                ([0xa6; 20], [0xb6; 20]), // a disabled list only
                ([0xa7; 20], [0xb7; 20]), // nothing
                ([0xa8; 20], [0xb8; 20]), // a torrent, under the v1 hash
                ([0xa9; 20], [0xb9; 20]), // an unverified item, under the partner
                ([0xaa; 20], [0xba; 20]), // an import candidate
                ([0xab; 20], [0xbb; 20]), // a candidate's truncated v2 hash
                ([0xac; 20], [0xbc; 20]), // a torrent's truncated v2 hash
            ];
            // The live store records each pair.
            for (a, b) in &pairs {
                crate::pairs::record(store.connection(), &[*a, *b]).unwrap();
            }
            {
                let c = fixture(&snap, version);
                for (a, b) in &pairs {
                    c.execute(
                        "INSERT INTO swarm_pairs (v1, v2) VALUES (?1, ?2)",
                        params![&a[..], &b[..]],
                    )
                    .unwrap();
                }
                c.execute(
                    "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'P-1', 1)",
                    [&pairs[0].0[..]],
                )
                .unwrap();
                quarantine(&c, pairs[1].1, "P-2", b"x", T + 60 * DAY);
                c.execute(
                    "INSERT INTO cs_hashes (hash, origin, added_at) VALUES (?1, 1, 1)",
                    [&pairs[2].0[..]],
                )
                .unwrap();
                let list = |url: &str, floor: i64, enabled: i64, h: [u8; 20]| {
                    c.execute(
                        "INSERT INTO subscriptions (url, name, kind, action, floor, enabled,
                             interval_secs, updated_at)
                         VALUES (?1, ?1, 0, 4, ?2, ?3, 3600, 1)",
                        params![url, floor, enabled],
                    )
                    .unwrap();
                    c.execute(
                        "INSERT INTO subscription_data (sub_id, pending, entries, data)
                         VALUES (?1, 0, 1, ?2)",
                        params![c.last_insert_rowid(), &h[..]],
                    )
                    .unwrap();
                };
                list("https://floor.invalid/l", 1, 1, pairs[3].0);
                list("https://plain.invalid/l", 0, 1, pairs[4].1);
                list("https://off.invalid/l", 0, 0, pairs[5].0);
                c.execute(
                    "INSERT INTO torrents (info_hash, name, size, piece_len, piece_count,
                         file_count, info_size, flags, discovered_at, metadata_at, last_seen_at)
                     VALUES (?1, 'x', 1, 1, 1, 1, 1, 0, 1, 1, 1)",
                    [&pairs[7].0[..]],
                )
                .unwrap();
                c.execute_batch(
                    "INSERT INTO sources (id, plugin, version, state, added_at)
                         VALUES (0, 'dht', '1', 0, 0);
                     INSERT INTO import_sources (id, adapter, dataset, schema_sig)
                         VALUES (1, 'magnetico', x'01', x'02');
                     INSERT INTO import_jobs (id, source, adapter_ver, contract_ver, phase,
                         control, options, created_at, updated_at)
                         VALUES (1, 1, 1, 1, 2, 0, x'', 0, 0);",
                )
                .unwrap();
                c.execute(
                    "INSERT INTO unverified_items (network, key, source_id, sources, flags,
                         claims, first_at, last_at) VALUES (0, ?1, 0, 1, 0, NULL, 0, 0)",
                    [&pairs[8].1[..]],
                )
                .unwrap();
                c.execute(
                    "INSERT INTO import_candidates (hash, job, name, missing, privacy, at)
                         VALUES (?1, 1, CAST('a' AS BLOB), 6, 0, 0)",
                    [&pairs[9].0[..]],
                )
                .unwrap();
                // Stored under another v1 hash, the pair's hash their
                // truncated v2 hash only.
                let v2 = |h: [u8; 20]| {
                    let mut v = [0x5au8; 32];
                    v[..20].copy_from_slice(&h);
                    v
                };
                c.execute(
                    "INSERT INTO import_candidates (hash, hash_v2, job, name, missing, privacy, at)
                         VALUES (?1, ?2, 1, CAST('a' AS BLOB), 6, 0, 0)",
                    params![&[0xdbu8; 20][..], &v2(pairs[10].1)[..]],
                )
                .unwrap();
                c.execute(
                    "INSERT INTO torrents (info_hash, info_hash_v2, name, size, piece_len,
                         piece_count, file_count, info_size, flags, discovered_at, metadata_at,
                         last_seen_at)
                     VALUES (?1, ?2, 'x', 1, 1, 1, 1, 1, 0, 1, 1, 1)",
                    params![&[0xdcu8; 20][..], &v2(pairs[11].1)[..]],
                )
                .unwrap();
            }
            set_modified(&snap, T).unwrap();
            let r = store.purge_snapshots(T + DAY, 0);
            assert!(r.warnings.is_empty(), "v{version}: {:?}", r.warnings);
            assert_eq!(
                rows(&snap, "SELECT v1 FROM swarm_pairs ORDER BY v1"),
                [
                    "h161", "h162", "h163", "h164", "h165", "h166", "h168", "h169", "h170", "h171",
                    "h172"
                ],
                "v{version}"
            );
            // The dropped pair's hashes are gone from the file.
            for h in [pairs[6].0, pairs[6].1] {
                assert!(!contains(&snap, &h), "v{version}: {h:?} is in the file");
            }
            assert_eq!(modified(&snap), Some(T), "v{version}");
            let r = store.purge_snapshots(T + DAY + 1, 0);
            assert!(r.purged.is_empty(), "v{version}: nothing more to change");
        }
    }

    /// The pass's cost on a V25 snapshot with 1,000,000 plain pair records,
    /// 50,000 holds (half under a pair's hash), a floor-marked list of
    /// 1,000,000 other hashes and 1,000,000 stored torrents under other
    /// hashes: the first pass, which trims, and the next, which finds
    /// nothing to change. Run by hand:
    /// `cargo test -p lodestar-store --release plain_trim_cost -- --ignored --nocapture`.
    #[test]
    #[ignore = "measurement"]
    fn plain_trim_cost() {
        const PAIRS: u32 = 1_000_000;
        const HOLDS: u32 = 50_000;
        const LISTED: u32 = 1_000_000;
        const STORED: u32 = 1_000_000;
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let snap = crate::schema::snapshot_path(&db, 27);
        let h = |tag: u8, i: u32| {
            let mut out = [tag; 20];
            out[..4].copy_from_slice(&i.to_be_bytes());
            out
        };
        {
            // The live store records each pair, keyed.
            let tx = store.connection().unchecked_transaction().unwrap();
            for i in 0..PAIRS {
                crate::pairs::record(&tx, &[h(1, i), h(2, i)]).unwrap();
            }
            tx.commit().unwrap();
        }
        {
            let mut c = fixture(&snap, 25);
            let tx = c.transaction().unwrap();
            {
                let mut add = tx
                    .prepare("INSERT INTO swarm_pairs (v1, v2) VALUES (?1, ?2)")
                    .unwrap();
                for i in 0..PAIRS {
                    add.execute(params![&h(1, i)[..], &h(2, i)[..]]).unwrap();
                }
                let mut hold = tx
                    .prepare("INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'P-1', 1)")
                    .unwrap();
                for i in 0..HOLDS {
                    // Every other hold under a pair's v1 hash.
                    let held = if i % 2 == 0 { h(1, i * 7) } else { h(3, i) };
                    hold.execute([&held[..]]).unwrap();
                }
                let mut torrent = tx
                    .prepare(
                        "INSERT INTO torrents (info_hash, name, size, piece_len, piece_count,
                             file_count, info_size, flags, discovered_at, metadata_at,
                             last_seen_at)
                         VALUES (?1, 'x', 1, 1, 1, 1, 1, 0, 1, 1, 1)",
                    )
                    .unwrap();
                for i in 0..STORED {
                    torrent.execute([&h(5, i)[..]]).unwrap();
                }
                let data: Vec<u8> = (0..LISTED).flat_map(|i| h(4, i)).collect();
                tx.execute(
                    "INSERT INTO subscriptions (url, name, kind, action, floor, interval_secs,
                         updated_at)
                     VALUES ('https://big.invalid/l', 'big', 0, 4, 1, 3600, 1)",
                    [],
                )
                .unwrap();
                tx.execute(
                    "INSERT INTO subscription_data (sub_id, pending, entries, data)
                     VALUES (?1, 0, ?2, ?3)",
                    params![tx.last_insert_rowid(), i64::from(LISTED), data],
                )
                .unwrap();
            }
            tx.commit().unwrap();
        }
        set_modified(&snap, T).unwrap();
        let start = std::time::Instant::now();
        let r = store.purge_snapshots(T + DAY, 0);
        let first = start.elapsed();
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(
            rows(&snap, "SELECT count(*) FROM swarm_pairs"),
            [(HOLDS / 2).to_string()]
        );
        let start = std::time::Instant::now();
        let r = store.purge_snapshots(T + DAY + 1, 0);
        let steady = start.elapsed();
        assert!(r.purged.is_empty());
        println!(
            "{PAIRS} plain pairs, {HOLDS} holds, {LISTED} listed, {STORED} stored: \
             first pass {first:.2?}, next pass {steady:.2?}"
        );
    }

    /// A snapshot's or a rollback copy's pair goes with the live store's,
    /// in either form of the records, however the live store dropped it,
    /// unless the copy itself holds, lists or stores one of its hashes.
    #[test]
    fn a_copys_pair_goes_with_the_live_stores() {
        let h = |n: u8| [n; 20];
        // Dropped live with a torrent, dropped with an item, held in the
        // copy, stored there, listed there, and held until an expiry there.
        let (torrent, item, held, stored, listed, expiring) =
            (0x11u8, 0x13, 0x15, 0x17, 0x19, 0x1b);
        for version in [19, 25, 26, 28, Plan::KNOWN_THROUGH] {
            for restore in [false, true] {
                let what = format!("v{version}, restore {restore}");
                let dir = tempfile::tempdir().unwrap();
                let (mut store, db) = live(dir.path());
                let c = store.connection();
                insert_torrent(c, 1, h(torrent), "x");
                for n in [torrent, item, held, stored, listed] {
                    crate::pairs::record(c, &[h(n), h(n + 1)]).unwrap();
                }
                store.delete_torrents(&[h(torrent)]).unwrap();
                let c = store.connection();
                let gone: Vec<[u8; 20]> = [item, held, stored, listed].map(h).to_vec();
                assert_eq!(crate::pair_use::forget(c, &gone).unwrap(), 4, "{what}");
                stamp(&store, T);
                let c = store.connection();
                assert_eq!(rows(&db, "SELECT count(*) FROM swarm_pair_keys"), ["0"]);

                let copy = if restore {
                    dir.path().join("restore.tmp")
                } else {
                    crate::schema::snapshot_path(&db, version + 1)
                };
                let conn = fixture(&copy, version);
                for n in [torrent, item, held, stored, listed, expiring] {
                    if version >= 26 {
                        crate::pairs::record(&conn, &[h(n), h(n + 1)]).unwrap();
                    } else {
                        conn.execute(
                            "INSERT INTO swarm_pairs (v1, v2) VALUES (?1, ?2)",
                            params![&h(n)[..], &h(n + 1)[..]],
                        )
                        .unwrap();
                    }
                }
                insert_torrent(&conn, 1, h(torrent), "x");
                tombstone(&conn, held + 1, "P-1");
                quarantine(&conn, h(expiring), "P-1", b"n", T + 1);
                conn.execute_batch(&format!(
                    "INSERT OR IGNORE INTO sources (id, plugin, version, state, added_at)
                         VALUES (0, 'dht', '1', 0, 0);
                     INSERT INTO unverified_items (network, key, source_id, sources, flags,
                         claims, first_at, last_at)
                     VALUES (0, x'{}', 0, 1, 0, NULL, 0, 0);
                     INSERT INTO settings (key, value) VALUES ('{}', 1);",
                    format!("{:02x}", stored + 1).repeat(20),
                    crate::pair_use::SWEPT_KEY,
                ))
                .unwrap();
                blocklist(&conn, 1, "l", false);
                conn.execute(
                    "INSERT INTO subscription_data (sub_id, pending, entries, data)
                     VALUES (1, 0, 1, ?1)",
                    [&h(listed)[..]],
                )
                .unwrap();
                drop(conn);
                if restore {
                    // The live store has the list too, so the copy does.
                    listing(c, 1, "l", false, &[listed]);
                    purge_for_restore(c, &copy, T + DAY).unwrap().unwrap();
                } else {
                    set_modified(&copy, T).unwrap();
                    let r = store.purge_snapshots(T + DAY, 0);
                    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
                }
                let conn = Connection::open(&copy).unwrap();
                crate::pair_key::ensure_registered(&conn).unwrap();
                let left: Vec<u8> = [torrent, item, held, stored, listed, expiring]
                    .into_iter()
                    .filter(|n| {
                        let sql = if version >= 26 {
                            "SELECT count(*) = 2 FROM swarm_pair_keys
                             WHERE k IN (pair_k(?1), pair_k(?2))"
                        } else {
                            "SELECT count(*) = 1 FROM swarm_pairs WHERE v1 = ?1 AND v2 = ?2"
                        };
                        conn.query_row(sql, params![&h(*n)[..], &h(*n + 1)[..]], |r| {
                            r.get::<_, bool>(0)
                        })
                        .unwrap()
                    })
                    .collect();
                assert_eq!(left, [held, stored, listed], "{what}");
                let all = if version >= 26 {
                    "SELECT count(*) / 2 FROM swarm_pair_keys"
                } else {
                    "SELECT count(*) FROM swarm_pairs"
                };
                assert_eq!(rows(&copy, all), ["3"], "{what}: no half left");
                // A restored copy goes over its own records once more.
                let swept = rows(
                    &copy,
                    "SELECT value FROM settings WHERE key = 'pairs.swept'",
                );
                assert_eq!(swept.is_empty(), restore && version >= 26, "{what}");
            }
        }
    }

    /// A source's purge takes a snapshot's items and candidates in steps
    /// after the rest: their pairs go with them there too, and one whose
    /// item another source found stays.
    #[test]
    fn a_source_purge_takes_a_snapshots_pairs() {
        let h = |n: u8| [n; 20];
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let feed = store.register_source("magnetico", "1", 1).unwrap();
        let other = store.register_source("nyaa", "1", 1).unwrap().bit();
        crate::floor_tests::unstored_tables(&store);
        let c = store.connection();
        let bit = feed.bit();
        for n in [0x21, 0x23, 0x25, 0x27] {
            crate::pairs::record(c, &[h(n), h(n + 1)]).unwrap();
        }
        for (key, sources) in [(0x22, bit), (0x26, bit | other)] {
            c.execute(
                "INSERT INTO unverified_items (id, network, key, source_id, sources, flags,
                     claims, first_at, last_at) VALUES (?1, 0, ?2, ?3, ?4, 0, NULL, 0, 0)",
                params![key, &h(key as u8)[..], feed.get(), sources],
            )
            .unwrap();
        }
        c.execute(
            "INSERT INTO import_candidates (hash, job, name, missing, privacy, at)
             VALUES (?1, 1, CAST('y' AS BLOB), 6, 0, 0)",
            [&h(0x23)[..]],
        )
        .unwrap();
        insert_torrent(c, 7, h(0x27), "x");
        c.execute("UPDATE torrents SET sources = ?1", [bit])
            .unwrap();
        let snap = take(&store, &db, 28, T);
        store.begin_source_purge(feed, T + 1).unwrap();
        let mut at = Some(crate::unverified::PurgeCursor::START);
        while let Some(from) = at {
            at = store.purge_source(feed, from, 100).unwrap().next;
        }
        store.finish_source_purge(feed, T + 1).unwrap();
        let left = |c: &Connection| -> Vec<u8> {
            [0x21, 0x23, 0x25, 0x27]
                .into_iter()
                .filter(|n| !crate::pairs::partners(c, &h(*n)).unwrap().is_empty())
                .collect()
        };
        assert_eq!(left(store.connection()), [0x25]);
        // With nothing in the journal, the purge's own steps do it.
        for journal in [true, false] {
            let copy = dir.path().join(format!("copy-{journal}.db"));
            std::fs::copy(&snap, &copy).unwrap();
            if !journal {
                store
                    .connection()
                    .execute("DELETE FROM snapshot_deletions", [])
                    .unwrap();
            }
            std::fs::copy(&copy, &snap).unwrap();
            set_modified(&snap, T).unwrap();
            stamp(&store, T + 1);
            let r = store.purge_snapshots(T + DAY, 0);
            assert!(r.warnings.is_empty(), "{:?}", r.warnings);
            let c = Connection::open(&snap).unwrap();
            crate::pair_key::ensure_registered(&c).unwrap();
            assert_eq!(left(&c), [0x25], "journal {journal}");
            drop(c);
            std::fs::copy(&copy, &snap).unwrap();
            store.snapshot_marks = Default::default();
        }
    }

    /// A pair the live store dropped goes from a snapshot with nothing else
    /// to purge, and the snapshot's own journal follows the live store's.
    #[test]
    fn a_snapshots_journal_follows_the_live_stores() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let (a, b) = ([0x31u8; 20], [0x32u8; 20]);
        crate::pairs::record(store.connection(), &[a, b]).unwrap();
        journal_row(&store, [0x41; 20], T);
        journal_row(&store, [0x42; 20], T);
        let snap = take(&store, &db, 28, T);
        assert_eq!(
            crate::pair_use::forget(store.connection(), &[a]).unwrap(),
            1
        );
        stamp(&store, T);
        let counts = || {
            rows(
                &snap,
                "SELECT (SELECT count(*) FROM swarm_pair_keys) || ' ' ||
                        (SELECT count(*) FROM snapshot_deletions)",
            )
        };
        assert_eq!(counts(), ["2 2"]);
        let r = store.purge_snapshots(T + DAY, 0);
        assert_eq!(r.purged, std::slice::from_ref(&snap), "{:?}", r.warnings);
        assert_eq!(counts(), ["0 2"], "the live store still had them");
        assert_eq!(journal(&store), []);
        let r = store.purge_snapshots(T + DAY + 1, 0);
        assert_eq!(r.purged, std::slice::from_ref(&snap), "{:?}", r.warnings);
        assert_eq!(counts(), ["0 0"]);
        let r = store.purge_snapshots(T + DAY + 2, 0);
        assert!(r.purged.is_empty(), "nothing left to do");
        // A rollback's copy keeps its journal, with the live store's.
        journal_row(&store, [0x43; 20], T);
        let copy = dir.path().join("restore.tmp");
        let conn = fixture(&copy, Plan::KNOWN_THROUGH);
        conn.execute(
            "INSERT INTO snapshot_deletions (hash, at) VALUES (?1, 1)",
            [&[0x44u8; 20][..]],
        )
        .unwrap();
        drop(conn);
        purge_for_restore(store.connection(), &copy, T + DAY).unwrap();
        assert_eq!(
            rows(&copy, "SELECT count(*) FROM snapshot_deletions"),
            ["2"]
        );
    }

    /// A snapshot with pair records in the plain form keeps a record the
    /// live store doesn't record, though nothing in it holds, lists or
    /// stores either hash, and a rollback to it reaches the partner through
    /// it. With the live store's records dropped, and with them never made.
    #[test]
    fn a_snapshot_keeps_a_pair_record_the_live_store_doesnt_record() {
        for dropped in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (mut store, db) = live(dir.path());
            let (a, b) = ([0xc1u8; 20], [0xc2u8; 20]);
            if dropped {
                crate::pairs::record(store.connection(), &[a, b]).unwrap();
                crate::pair_key::reset(
                    store.connection(),
                    &crate::pair_key::PairKey::development(),
                )
                .unwrap();
            }
            assert!(
                crate::pairs::partners(store.connection(), &a)
                    .unwrap()
                    .is_empty()
            );
            let snap = crate::schema::snapshot_path(&db, 25);
            fixture(&snap, 24)
                .execute(
                    "INSERT INTO swarm_pairs (v1, v2) VALUES (?1, ?2)",
                    params![&a[..], &b[..]],
                )
                .unwrap();
            set_modified(&snap, T).unwrap();
            let r = store.purge_snapshots(T + DAY, 0);
            assert!(r.warnings.is_empty(), "{:?}", r.warnings);
            assert_eq!(
                rows(&snap, "SELECT count(*) FROM swarm_pairs"),
                ["1"],
                "dropped {dropped}"
            );
            // The live store holds a: the copy takes the hold, and its row
            // reaches b.
            store
                .connection()
                .execute(
                    "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'L-1', 1)",
                    [&a[..]],
                )
                .unwrap();
            let staged = dir.path().join("restore.tmp");
            std::fs::copy(&snap, &staged).unwrap();
            purge_for_restore(store.connection(), &staged, T + DAY).unwrap();
            assert_eq!(
                rows(
                    &staged,
                    "SELECT hex(v2) FROM swarm_pairs WHERE v1 = x'c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1c1'"
                ),
                ["C2".repeat(20)],
                "dropped {dropped}"
            );
        }
    }

    /// A snapshot's pair stays when the live store holds or lists one of
    /// its hashes without recording the pair, though the torrent stored
    /// under it was deleted live: a rollback reaches the partner through
    /// it. With nothing held or listed live, it goes with the torrent.
    #[test]
    fn a_snapshots_pair_stays_while_the_live_store_holds_its_hash() {
        let (a, b) = ([0xc1u8; 20], [0xc2u8; 20]);
        for version in [19, 25, 26, 28, Plan::KNOWN_THROUGH] {
            for used in ["", "hold", "list"] {
                let what = format!("v{version}, {used}");
                let dir = tempfile::tempdir().unwrap();
                let (mut store, db) = live(dir.path());
                insert_torrent(store.connection(), 1, a, "x");
                store.delete_torrents(&[a]).unwrap();
                stamp(&store, T);
                match used {
                    "hold" => tombstone(store.connection(), 0xc2, "P-1"),
                    "list" => listing(store.connection(), 1, "l", false, &[0xc1]),
                    _ => {}
                }
                let snap = crate::schema::snapshot_path(&db, version + 1);
                let conn = fixture(&snap, version);
                insert_torrent(&conn, 1, a, "x");
                let (table, rows_a_pair) = if version >= 26 {
                    crate::pairs::record(&conn, &[a, b]).unwrap();
                    ("swarm_pair_keys", "2")
                } else {
                    conn.execute(
                        "INSERT INTO swarm_pairs (v1, v2) VALUES (?1, ?2)",
                        params![&a[..], &b[..]],
                    )
                    .unwrap();
                    ("swarm_pairs", "1")
                };
                drop(conn);
                set_modified(&snap, T).unwrap();
                let r = store.purge_snapshots(T + DAY, 0);
                assert!(r.warnings.is_empty(), "{:?}", r.warnings);
                assert_eq!(rows(&snap, "SELECT count(*) FROM torrents"), ["0"]);
                let left = if used.is_empty() { "0" } else { rows_a_pair };
                let count = format!("SELECT count(*) FROM {table}");
                assert_eq!(rows(&snap, &count), [left], "{what}");
            }
        }
    }

    /// A pass whose time runs out on a snapshot's pair records leaves the
    /// journal and that snapshot's place, also when it purged the rest, and
    /// a later pass drops them.
    #[test]
    fn a_pass_out_of_time_leaves_the_pairs_for_the_next() {
        let h = |n: u8| [n; 20];
        for torrent in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (mut store, db) = live(dir.path());
            let c = store.connection();
            crate::pairs::record(c, &[h(0x71), h(0x72)]).unwrap();
            if torrent {
                insert_torrent(c, 1, h(0x75), "x");
            }
            let snap = take(&store, &db, Plan::KNOWN_THROUGH + 1, T);
            crate::pair_use::forget(store.connection(), &[h(0x71)]).unwrap();
            store.delete_torrents(&[h(0x75)]).unwrap();
            stamp(&store, T);
            let entries = journal(&store).len();
            assert_eq!(entries, 2 + usize::from(torrent));
            purges::BUDGET.set(Some(Duration::ZERO));
            for n in 0..2 {
                let r = store.purge_snapshots(T + DAY + n, 0);
                assert!(r.warnings.is_empty(), "{:?}", r.warnings);
                assert_eq!(r.pairs_left, 1);
                assert_eq!(r.purged.len(), usize::from(torrent && n == 0));
                assert_eq!(rows(&snap, "SELECT count(*) FROM swarm_pair_keys"), ["2"]);
                assert_eq!(journal(&store).len(), entries);
            }
            purges::BUDGET.set(None);
            let r = store.purge_snapshots(T + DAY + 2, 0);
            assert!(r.warnings.is_empty(), "{:?}", r.warnings);
            assert_eq!((r.pairs_left, r.purged.len()), (0, 1));
            assert_eq!(rows(&snap, "SELECT count(*) FROM swarm_pair_keys"), ["0"]);
            assert_eq!(journal(&store), []);
        }
    }

    /// A pair the live store dropped and recorded again stays in a snapshot
    /// that stores its torrent, without its v2 hash too: a hold under the
    /// other hash reaches it there.
    #[test]
    fn a_snapshot_keeps_the_pair_of_a_torrent_without_its_v2_hash() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let (a, b) = ([0x81u8; 20], [0x82u8; 20]);
        let c = store.connection();
        crate::pairs::record(c, &[a, b]).unwrap();
        crate::pair_use::forget(c, &[a]).unwrap();
        stamp(&store, T);
        let c = store.connection();
        crate::pairs::record(c, &[a, b]).unwrap();
        insert_torrent(c, 1, a, "x");
        let snap = take(&store, &db, Plan::KNOWN_THROUGH + 1, T);
        let r = store.purge_snapshots(T + DAY, 0);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(rows(&snap, "SELECT count(*) FROM swarm_pair_keys"), ["2"]);
        assert_eq!(journal(&store), []);
    }

    /// A walk that's left is for that snapshot alone: another waits for it,
    /// and one replaced under its name, or gone, drops it.
    #[test]
    fn one_walk_is_kept_and_for_its_own_snapshot() {
        let h = |n: u8| [n; 20];
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let c = store.connection();
        crate::pairs::record(c, &[h(0x71), h(0x72)]).unwrap();
        let first = take(&store, &db, Plan::KNOWN_THROUGH + 1, T);
        let second = take(&store, &db, Plan::KNOWN_THROUGH + 2, T);
        crate::pair_use::forget(store.connection(), &[h(0x71)]).unwrap();
        stamp(&store, T);
        // The first walk of a pass stops past the stored torrents; another
        // would go on.
        let asked = std::rc::Rc::new(std::cell::Cell::new(0));
        let eight_pages = || {
            let asked = asked.clone();
            asked.set(0);
            crate::pair_use::BEFORE_PAGE.set(Some(Box::new(move || {
                asked.set(asked.get() + 1);
                asked.get() == 9
            })));
        };
        eight_pages();
        let r = store.purge_snapshots(T + DAY, 0);
        assert_eq!((r.pairs_left, r.unfinished()), (2, 2 + r.warnings.len()));
        assert_eq!(asked.get(), 9, "the second waits");
        let kept = |s: &Store| s.snapshot_marks.3.as_ref().map(|(p, t, _)| (p.clone(), *t));
        let (path, _) = kept(&store).unwrap();
        // Replaced: one whose torrent uses the pair, as the walk's didn't.
        let c = Connection::open(&path).unwrap();
        insert_torrent(&c, 1, h(0x71), "x");
        drop(c);
        set_modified(&path, T + 5).unwrap();
        crate::pair_use::BEFORE_PAGE.set(None);
        let r = store.purge_snapshots(T + DAY + 1, 0);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert!(kept(&store).is_none());
        for p in [&first, &second] {
            let left = if *p == path { "2" } else { "0" };
            assert_eq!(rows(p, "SELECT count(*) FROM swarm_pair_keys"), [left]);
        }
        // Gone.
        store
            .connection()
            .execute(
                "INSERT INTO snapshot_deletions (hash, at)
                 SELECT k, ?1 FROM (SELECT pair_k(?2) AS k)",
                params![T + DAY + 1, &h(0x71)[..]],
            )
            .unwrap();
        eight_pages();
        store.purge_snapshots(T + DAY + 2, 0);
        assert_eq!(kept(&store).map(|(p, _)| p), Some(path.clone()));
        std::fs::remove_file(&path).unwrap();
        store.purge_snapshots(T + DAY + 3, 0);
        assert!(kept(&store).is_none());
        crate::pair_use::BEFORE_PAGE.set(None);
    }

    /// With several snapshots, and passes too short for even one walk, every
    /// snapshot is served in turn and the journal keeps emptying, though
    /// something is dropped and deleted before each pass.
    #[test]
    fn many_snapshots_and_short_passes_empty_the_journal() {
        let h = |kind: u8, n: u8| {
            let mut h = [kind; 20];
            h[1] = n;
            h
        };
        const PASSES: u8 = 60;
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let c = store.connection();
        for n in 0..PASSES {
            crate::pairs::record(c, &[h(1, n), h(2, n)]).unwrap();
            insert_torrent(c, i64::from(n) + 1, h(3, n), "x");
        }
        let snaps = [1, 2, 3, 4].map(|v| take(&store, &db, Plan::KNOWN_THROUGH + v, T));
        // Five pages a pass; a walk has ten, so each takes two passes.
        let pages = std::rc::Rc::new(std::cell::Cell::new(0));
        let hook = pages.clone();
        crate::pair_use::BEFORE_PAGE.set(Some(Box::new(move || {
            hook.set(hook.get() + 1);
            hook.get() > 5
        })));
        let left = |p: &Path| {
            let c = Connection::open(p).unwrap();
            crate::pair_key::ensure_registered(&c).unwrap();
            (0..PASSES)
                .filter(|n| !crate::pairs::partners(&c, &h(1, *n)).unwrap().is_empty())
                .collect::<Vec<u8>>()
        };
        for n in 0..PASSES {
            let at = T + DAY + i64::from(n) * 3_600;
            // This hour's, dated half an hour before its pass: the ones the
            // clock dated.
            let known: Vec<i64> = journal(&store).iter().map(|(_, at)| *at).collect();
            assert!(known.iter().all(|k| *k > T));
            crate::pair_use::forget(store.connection(), &[h(1, n)]).unwrap();
            store.delete_torrents(&[h(3, n)]).unwrap();
            store
                .connection()
                .execute(
                    "UPDATE snapshot_deletions SET at = ?1 WHERE at NOT BETWEEN ?2 AND ?1",
                    [at - 1_800, T],
                )
                .unwrap();
            pages.set(0);
            let r = store.purge_snapshots(at, 0);
            assert!(r.warnings.is_empty(), "{:?}", r.warnings);
            // Three entries an hour; a round of the four takes eight hours.
            assert!(journal(&store).len() <= 3 * 18, "pass {n}");
            for snap in &snaps {
                let oldest = left(snap)[0..].iter().min().copied();
                assert!(oldest.is_none_or(|o| o + 18 > n), "{oldest:?} at {n}");
            }
        }
        crate::pair_use::BEFORE_PAGE.set(None);
        for n in 0..3 {
            let at = T + 10 * DAY + n * 3_600;
            store.purge_snapshots(at, 0);
        }
        assert_eq!(journal(&store), []);
        for snap in &snaps {
            assert!(left(snap).is_empty());
        }
    }

    /// A last whole pass counts only for the same file, and not when it's
    /// ahead of the clock.
    #[test]
    fn a_pass_ahead_of_the_clock_says_nothing() {
        let snap = Snapshot {
            path: "s.db".into(),
            name: "s.db".into(),
            kind: Kind::BeforeRollback,
            taken_at: Some(T),
        };
        let mut marks = Marks::default();
        assert_eq!(marks.through(&snap, T + 9), i64::MIN);
        let mark = Mark {
            taken_at: Some(T),
            through: T + 5,
            full_at: T,
        };
        marks.0.insert(snap.path.clone(), mark);
        assert_eq!(marks.through(&snap, T + 5), T + 5);
        assert_eq!(marks.through(&snap, T + 4), i64::MIN);
        let other = Snapshot {
            taken_at: Some(T + 1),
            ..snap
        };
        assert_eq!(marks.through(&other, T + 9), i64::MIN);
    }

    /// A row journalled with a time from before the last pass, as after the
    /// clock was set back and forward again, is looked up in every snapshot
    /// before it goes: the deletion's and the dropped pair's. It's dated
    /// again once, not each pass.
    #[test]
    fn a_row_dated_behind_the_last_pass_is_looked_up_first() {
        let h = |n: u8| [n; 20];
        let now = T + DAY;
        // Two hours behind, before the snapshots' own time, and older than
        // the journal goes back; also with another snapshot that can't be
        // read, which holds the journal back.
        for (behind, locked) in [now - 3_600, T - 3 * DAY, 0]
            .into_iter()
            .flat_map(|b| [(b, false), (b, true)])
        {
            let dir = tempfile::tempdir().unwrap();
            let (mut store, db) = live(dir.path());
            for n in [1, 2] {
                insert_torrent(store.connection(), i64::from(n), h(n), "t");
            }
            let pair = [h(0x71), h(0x72)];
            crate::pairs::record(store.connection(), &pair).unwrap();
            let snap = take(&store, &db, Plan::KNOWN_THROUGH + 1, T);
            let other = take(&store, &db, Plan::KNOWN_THROUGH + 2, T);
            let lock = Connection::open(&other).unwrap();
            if locked {
                lock.execute_batch("BEGIN EXCLUSIVE").unwrap();
            }
            let warned = usize::from(locked);
            let mut hour = 0;
            let mut pass = |store: &mut Store| {
                let at = now + 3_600 * hour;
                hour += 1;
                (at, store.purge_snapshots(at, 0))
            };
            let ks = |c: &Connection| -> Vec<Vec<u8>> {
                let mut stmt = c.prepare("SELECT k FROM swarm_pair_keys").unwrap();
                let rows = stmt.query_map([], |r| r.get(0)).unwrap();
                rows.collect::<rusqlite::Result<_>>().unwrap()
            };
            store.delete_torrents(&[h(1)]).unwrap();
            stamp(&store, T + 1);
            // What a snapshot that can't be read holds back.
            let mut held = Vec::new();
            if locked {
                held.push((h(1), T + 1));
            }
            for torrents in [2 - warned, 0] {
                let (_, r) = pass(&mut store);
                assert_eq!((r.torrents, r.warnings.len()), (torrents, warned));
                assert_eq!(journal(&store), held);
            }

            store.delete_torrents(&[h(2)]).unwrap();
            let c = store.connection();
            c.execute(
                "UPDATE snapshot_deletions SET at = ?1 WHERE hash = ?2",
                params![behind, &h(2)[..]],
            )
            .unwrap();
            let gone = ks(c).concat();
            assert_eq!(gone.len(), 40);
            c.execute("DELETE FROM swarm_pair_keys", []).unwrap();
            c.execute(
                "INSERT INTO settings (key, value) VALUES ('pairs.gone:' || ?1 || ':a', ?2)",
                params![behind, gone],
            )
            .unwrap();
            let gone = |s: &Store| -> Vec<i64> {
                let rows = crate::pair_use::gone(s.connection()).unwrap();
                rows.into_iter().map(|(_, at)| at).collect()
            };
            let (at, r) = pass(&mut store);
            assert_eq!((r.torrents, r.warnings.len()), (2 - warned, warned));
            assert!(ks(&Connection::open(&snap).unwrap()).is_empty());
            held.push((h(2), at));
            assert_eq!(journal(&store), held, "{behind}");
            assert_eq!(gone(&store), [at, at], "{behind}");
            for _ in 0..2 {
                let (_, r) = pass(&mut store);
                assert_eq!((r.torrents, r.warnings.len()), (0, warned));
                let left = if locked { &held[..] } else { &[] };
                assert_eq!(journal(&store), left, "known since");
                assert_eq!(gone(&store), vec![at; 2 * warned]);
            }

            if locked {
                lock.execute_batch("ROLLBACK").unwrap();
            }
            drop(lock);
            let (_, r) = pass(&mut store);
            assert_eq!((r.torrents, r.warnings.len()), (2 * warned, 0));
            assert!(ks(&Connection::open(&other).unwrap()).is_empty());
            assert_eq!(journal(&store), []);
            assert!(gone(&store).is_empty());
        }
    }

    /// A store's one pass beside the writer's looks everything up, but the
    /// journal stays for the writer's, which knows what came late.
    #[test]
    fn one_pass_alone_lets_nothing_of_the_journal_go() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        for n in 1..=3 {
            insert_torrent(store.connection(), i64::from(n), [n; 20], "t");
        }
        take(&store, &db, 10, T);
        let now = T + DAY;
        assert_eq!(store.purge_snapshots(now, 0), PurgeReport::default());
        let rows = [
            ([1; 20], 0),
            ([2; 20], T - 3 * DAY),
            ([3; 20], now - 2 * RECHECK_MARGIN),
        ];
        store.delete_torrents(&rows.map(|(h, _)| h)).unwrap();
        for (h, at) in rows {
            let c = store.connection();
            c.execute(
                "UPDATE snapshot_deletions SET at = ?1 WHERE hash = ?2",
                params![at, &h[..]],
            )
            .unwrap();
        }
        let mut own = Store::open(&db, StoreConfig::default()).unwrap();
        let r = own.purge_snapshots_once(now + 60, 0);
        assert_eq!((r.torrents, r.unfinished()), (1, 0));
        assert_eq!(journal(&store), rows);
        drop(own);
        let r = store.purge_snapshots(now + 3_600, 0);
        assert_eq!((r.torrents, r.unfinished()), (2, 0));
        store.purge_snapshots(now + 7_200, 0);
        assert_eq!(journal(&store), []);
        // With no snapshot left, too.
        assert!(remove_any(&list(&db).unwrap()[0]).1.is_empty());
        journal_row(&store, [4; 20], T);
        let mut own = Store::open(&db, StoreConfig::default()).unwrap();
        own.purge_snapshots_once(now + 7_260, 0);
        assert_eq!(journal(&store), [([4; 20], T)]);
    }

    /// A pass that finds no snapshot knows what it left as well: a row that
    /// comes late after it is looked up in the first snapshot taken since.
    #[test]
    fn a_late_row_after_a_pass_with_no_snapshot_is_looked_up() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        insert_torrent(store.connection(), 1, [1; 20], "t");
        assert_eq!(store.purge_snapshots(T, 0), PurgeReport::default());
        take(&store, &db, 10, T + 60);
        store.delete_torrents(&[[1; 20]]).unwrap();
        stamp(&store, T - 3 * DAY);
        assert_eq!(store.purge_snapshots(T + 3_600, 0).torrents, 1);
    }

    /// While a backup is under way and there's no snapshot yet, the journal's
    /// oldest rows go, but for one that came late: the backup is looked at
    /// for it once it's there.
    #[test]
    fn a_late_row_waits_for_a_backup_under_way() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        assert_eq!(store.purge_snapshots(T, 0), PurgeReport::default());
        let partial =
            backups::folder(&db).join(format!("{}{STAMP}{}", backups::PREFIX, backups::PARTIAL));
        std::fs::create_dir_all(&partial).unwrap();
        let held = hold_as_backup(&partial);
        let gone = |s: &Store| crate::pair_use::gone(s.connection()).unwrap().len();
        let put = |s: &Store, at: i64| {
            journal_row(s, [1; 20], at);
            let c = s.connection();
            c.execute(
                "INSERT INTO settings (key, value) VALUES ('pairs.gone:' || ?1 || ':a', ?2)",
                params![at, &[7u8; 20][..]],
            )
            .unwrap();
        };
        put(&store, 0);
        store.purge_snapshots(T + 3_600, 0);
        assert_eq!(journal(&store), [([1; 20], 0)]);
        assert_eq!(gone(&store), 1);
        store
            .connection()
            .execute_batch(
                "DELETE FROM snapshot_deletions;
                 DELETE FROM settings WHERE key LIKE 'pairs.gone:%';",
            )
            .unwrap();
        // One that came in time goes at the journal's age.
        put(&store, T + 60);
        store.purge_snapshots(T + 60 + JOURNAL_SECS, 0);
        assert_eq!((journal(&store).len(), gone(&store)), (1, 1));
        store.purge_snapshots(T + 61 + JOURNAL_SECS, 0);
        assert_eq!((journal(&store).len(), gone(&store)), (0, 0));
        drop(held);
    }

    /// A late row that can't be dated again stays, and the next pass tries
    /// again.
    #[test]
    fn a_late_row_that_cant_be_dated_stays() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        insert_torrent(store.connection(), 1, [1; 20], "t");
        take(&store, &db, 10, T);
        let now = T + DAY;
        assert_eq!(store.purge_snapshots(now, 0), PurgeReport::default());
        store.delete_torrents(&[[1; 20]]).unwrap();
        stamp(&store, 0);
        store
            .connection()
            .execute(
                "INSERT INTO settings (key, value) VALUES ('pairs.gone:0:a', ?1)",
                [&[7u8; 20][..]],
            )
            .unwrap();
        let gone = |s: &Store| crate::pair_use::gone(s.connection()).unwrap();
        store
            .connection()
            .execute_batch(
                "CREATE TEMP TRIGGER refuse BEFORE UPDATE ON main.snapshot_deletions
                 BEGIN SELECT RAISE(ABORT, 'refused'); END",
            )
            .unwrap();
        for n in 1..=2 {
            let r = store.purge_snapshots(now + n * 3_600, 0);
            assert_eq!((r.torrents, r.warnings.len()), (0, 1), "{:?}", r.warnings);
            assert_eq!(journal(&store), [([1; 20], 0)]);
            assert_eq!(gone(&store), [([7; 20], 0)]);
        }
        store
            .connection()
            .execute_batch("DROP TRIGGER refuse")
            .unwrap();
        let r = store.purge_snapshots(now + 3 * 3_600, 0);
        assert_eq!((r.torrents, r.warnings.len()), (1, 0));
        assert_eq!(gone(&store), [([7; 20], now + 3 * 3_600)]);
    }

    /// A pass while the clock is set back leaves no mark ahead of it, also
    /// on a snapshot it can't finish: what's deleted until the clock is right
    /// again is looked up there.
    #[test]
    fn a_pass_while_the_clock_is_back_leaves_no_later_mark() {
        let h = |n: u8| [n; 20];
        for then in ["fails", "runs out of time"] {
            let dir = tempfile::tempdir().unwrap();
            let (mut store, db) = live(dir.path());
            insert_torrent(store.connection(), 1, h(1), "t");
            crate::pairs::record(store.connection(), &[h(0x71), h(0x72)]).unwrap();
            let snap = take(&store, &db, Plan::KNOWN_THROUGH + 1, T);
            let now = T + DAY;
            assert_eq!(store.purge_snapshots(now, 0), PurgeReport::default());

            let back = now - 7_200;
            crate::pair_use::forget(store.connection(), &[h(0x71)]).unwrap();
            stamp(&store, back - 60);
            let lock = Connection::open(&snap).unwrap();
            if then == "fails" {
                lock.execute_batch("BEGIN EXCLUSIVE").unwrap();
            } else {
                crate::pair_use::BEFORE_PAGE.set(Some(Box::new(|| true)));
            }
            assert_eq!(store.purge_snapshots(back, 0).unfinished(), 1, "{then}");
            crate::pair_use::BEFORE_PAGE.set(None);
            if then == "fails" {
                lock.execute_batch("ROLLBACK").unwrap();
            }
            drop(lock);

            store.delete_torrents(&[h(1)]).unwrap();
            store
                .connection()
                .execute(
                    "UPDATE snapshot_deletions SET at = ?1 WHERE hash = ?2",
                    params![back + 60, &h(1)[..]],
                )
                .unwrap();
            let r = store.purge_snapshots(now + 3_600, 0);
            assert_eq!((r.torrents, r.unfinished()), (1, 0), "{then}");
            assert_eq!(journal(&store), [], "{then}");
        }
    }

    /// A deletion committed just after a snapshot's whole pass, though dated
    /// just before it, stays in the journal until that snapshot has looked
    /// it up.
    #[test]
    fn a_row_dated_just_before_a_pass_waits_for_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        insert_torrent(store.connection(), 1, [1; 20], "t");
        let snap = take(&store, &db, 10, T);
        let now = T + DAY;
        assert_eq!(store.purge_snapshots(now, 0), PurgeReport::default());
        store.delete_torrents(&[[1; 20]]).unwrap();
        let at = now - RECHECK_MARGIN / 2;
        stamp(&store, at);
        // Locked, so the next pass can't read it.
        let lock = Connection::open(&snap).unwrap();
        lock.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let r = store.purge_snapshots(now + 3_600, 0);
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert_eq!(journal(&store), [([1; 20], at)]);
        lock.execute_batch("ROLLBACK").unwrap();
        drop(lock);
        assert_eq!(store.purge_snapshots(now + 7_200, 0).torrents, 1);
        assert_eq!(journal(&store), []);
    }

    /// A walk is kept only while its snapshot can go on: one whose purge
    /// fails then, or that can't be checked, or that's gone, leaves none.
    #[test]
    fn a_kept_walk_ends_with_its_snapshots_purge() {
        let h = |n: u8| [n; 20];
        for then in ["fails", "unchecked", "gone"] {
            let dir = tempfile::tempdir().unwrap();
            let (mut store, db) = live(dir.path());
            crate::pairs::record(store.connection(), &[h(0x71), h(0x72)]).unwrap();
            let snap = take(&store, &db, Plan::KNOWN_THROUGH + 1, T);
            crate::pair_use::forget(store.connection(), &[h(0x71)]).unwrap();
            stamp(&store, T);
            let mut pages = 0;
            crate::pair_use::BEFORE_PAGE.set(Some(Box::new(move || {
                pages += 1;
                pages == 5
            })));
            assert_eq!(store.purge_snapshots(T + DAY, 0).pairs_left, 1);
            crate::pair_use::BEFORE_PAGE.set(None);
            assert!(store.snapshot_marks.3.is_some());
            if then == "gone" {
                std::fs::remove_file(&snap).unwrap();
                store.purge_snapshots(T + DAY + 1, 0);
            } else {
                let c = Connection::open(&snap).unwrap();
                if then == "fails" {
                    c.execute_batch("BEGIN EXCLUSIVE").unwrap();
                } else {
                    c.execute_batch("DROP TABLE unverified_items").unwrap();
                    set_modified(&snap, T).unwrap();
                }
                let r = store.purge_snapshots(T + DAY + 1, 0);
                assert_eq!((r.pairs_left, r.warnings.len()), (0, 1), "{then}");
                let left = r.warnings[0].contains("failed (it was left as it was)");
                assert_eq!(left, then == "fails", "{:?}", r.warnings);
                // Failed before its first whole pass, it holds the journal.
                assert_eq!(journal(&store).len(), 2);
            }
            assert!(store.snapshot_marks.3.is_none(), "{then}");
        }
    }

    /// What a sweep journalled goes at the journal's age, with a snapshot
    /// that still waits or with none; with none, soon after too. A row the
    /// pass didn't read stays.
    #[test]
    fn a_sweeps_journal_has_an_end() {
        let put = |s: &Store, at: i64| {
            s.connection()
                .execute(
                    "INSERT INTO settings (key, value) VALUES ('pairs.gone:' || ?1 || ':a', ?2)",
                    params![at, &[7u8; 20][..]],
                )
                .unwrap();
        };
        let kept = |s: &Store| -> Vec<i64> {
            let gone = crate::pair_use::gone(s.connection()).unwrap();
            gone.into_iter().map(|(_, at)| at).collect()
        };
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        // None left: only what a backup begun meanwhile may need stays.
        put(&store, T);
        put(&store, T + DAY - 1);
        store.purge_snapshots(T + DAY, 0);
        assert_eq!(kept(&store), [T + DAY - 1]);
        // One that can't be opened holds it back, up to that age.
        let now = T + 200 * DAY;
        let snap = crate::schema::snapshot_path(&db, 30);
        std::fs::write(&snap, b"not a store").unwrap();
        set_modified(&snap, now).unwrap();
        put(&store, now - JOURNAL_SECS - 1);
        put(&store, now - JOURNAL_SECS);
        store.purge_snapshots(now, 0);
        assert_eq!(kept(&store), [now - JOURNAL_SECS]);
        let keys = [format!("pairs.gone:{}:b", now - JOURNAL_SECS)];
        crate::pair_use::drop_gone_keys(store.connection(), keys.iter(), i64::MAX).unwrap();
        assert_eq!(kept(&store).len(), 1, "another key");
    }

    /// An adult hold that expires in a snapshot between two passes of its
    /// walk, and becomes a tombstone there, still counts: its pair stays.
    #[test]
    fn a_hold_that_moves_during_a_walk_keeps_its_pair() {
        let h = |n: u8| [n; 20];
        // Stopped before each page in turn.
        for stops in 1..=10 {
            let dir = tempfile::tempdir().unwrap();
            let (mut store, db) = live(dir.path());
            crate::pairs::record(store.connection(), &[h(0x71), h(0x72)]).unwrap();
            let snap = take(&store, &db, Plan::KNOWN_THROUGH + 1, T);
            let c = Connection::open(&snap).unwrap();
            crate::pair_key::ensure_registered(&c).unwrap();
            let ends = T + 2 * DAY;
            quarantine(&c, h(0x72), &crate::held_rule("P-1", true), b"n", ends);
            drop(c);
            set_modified(&snap, T).unwrap();
            crate::pair_use::forget(store.connection(), &[h(0x71)]).unwrap();
            stamp(&store, T);
            let mut pages = 0;
            crate::pair_use::BEFORE_PAGE.set(Some(Box::new(move || {
                pages += 1;
                pages == stops
            })));
            let r = store.purge_snapshots(ends - 1, 0);
            assert_eq!(r.pairs_left, 1);
            let r = store.purge_snapshots(ends, 0);
            crate::pair_use::BEFORE_PAGE.set(None);
            assert!(r.warnings.is_empty(), "{:?}", r.warnings);
            assert_eq!(rows(&snap, "SELECT count(*) FROM tombstones"), ["1"]);
            let left = rows(&snap, "SELECT count(*) FROM swarm_pair_keys");
            assert_eq!(left, ["2"], "stopped before page {stops}");
        }
    }

    /// A snapshot's own row of what a sweep dropped goes once the live store
    /// has let go of it.
    #[test]
    fn a_snapshots_row_of_a_sweep_follows_the_live_stores() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let c = store.connection();
        crate::pairs::record(c, &[[0x71; 20], [0x72; 20]]).unwrap();
        store.sweep_pairs(&|| false).unwrap();
        let at = crate::pair_use::gone(store.connection()).unwrap()[0].1;
        let snap = take(&store, &db, Plan::KNOWN_THROUGH + 1, at);
        let held = "SELECT count(*) FROM settings WHERE key LIKE 'pairs.gone:%'";
        store.purge_snapshots(at + DAY, 0);
        assert_eq!(rows(&snap, held), ["1"], "the live store still had it");
        let r = store.purge_snapshots(at + DAY + 1, 0);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(rows(&snap, held), ["0"]);
    }

    /// The walks of one pass share its time: what the first took is gone
    /// for the next.
    #[test]
    fn a_pass_draws_its_time_down() {
        let h = |n: u8| [n; 20];
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        crate::pairs::record(store.connection(), &[h(0x71), h(0x72)]).unwrap();
        let snaps = [1, 2].map(|n| take(&store, &db, Plan::KNOWN_THROUGH + n, T));
        crate::pair_use::forget(store.connection(), &[h(0x71)]).unwrap();
        stamp(&store, T);
        let budget = Duration::from_secs(5);
        purges::BUDGET.set(Some(budget));
        // Each walk takes three fifths of the time: the first by its last
        // page, the second by its first.
        let (mut pages, start) = (0, Instant::now());
        crate::pair_use::BEFORE_PAGE.set(Some(Box::new(move || {
            pages += 1;
            let until = match pages {
                10 => budget * 3 / 5,
                11 => budget * 6 / 5,
                _ => Duration::ZERO,
            };
            while start.elapsed() < until {
                std::hint::spin_loop();
            }
            false
        })));
        let r = store.purge_snapshots(T + DAY, 0);
        purges::BUDGET.set(None);
        crate::pair_use::BEFORE_PAGE.set(None);
        assert_eq!(r.pairs_left, 1);
        let left = |p| rows(p, "SELECT count(*) FROM swarm_pair_keys");
        let mut left = [left(&snaps[0]), left(&snaps[1])];
        left.sort();
        assert_eq!(left, [["0"], ["2"]]);
    }

    /// What a sweep dropped goes from the snapshots taken since, in both
    /// forms of the records, and the journal lets go of it; a rollback's
    /// copy gets that part of the journal too.
    #[test]
    fn a_snapshot_follows_a_sweep() {
        let h = |n: u8| [n; 20];
        for version in [25, Plan::KNOWN_THROUGH] {
            let dir = tempfile::tempdir().unwrap();
            let (mut store, db) = live(dir.path());
            let c = store.connection();
            for n in [0x71, 0x73] {
                crate::pairs::record(c, &[h(n), h(n + 1)]).unwrap();
            }
            insert_torrent(c, 1, h(0x73), "x");
            let snap = crate::schema::snapshot_path(&db, version + 1);
            let conn = fixture(&snap, version);
            for n in [0x71, 0x73] {
                if version >= 26 {
                    crate::pairs::record(&conn, &[h(n), h(n + 1)]).unwrap();
                } else {
                    conn.execute(
                        "INSERT INTO swarm_pairs (v1, v2) VALUES (?1, ?2)",
                        params![&h(n)[..], &h(n + 1)[..]],
                    )
                    .unwrap();
                }
            }
            drop(conn);
            store.sweep_pairs(&|| false).unwrap();
            // The clock the sweep wrote with.
            let at = crate::pair_use::gone(store.connection()).unwrap()[0].1;
            store.set_setting_i64("pairs.restored", 0).unwrap();
            set_modified(&snap, at).unwrap();
            let copy = dir.path().join("restore.tmp");
            drop(fixture(&copy, version));
            purge_for_restore(store.connection(), &copy, at + 1).unwrap();
            let carried = Connection::open(&copy).unwrap();
            assert_eq!(crate::pair_use::gone(&carried).unwrap().len(), 2);
            let r = store.purge_snapshots(at + DAY, 0);
            assert!(r.warnings.is_empty(), "{:?}", r.warnings);
            let left = match version {
                25 => rows(&snap, "SELECT count(*) * 2 FROM swarm_pairs"),
                _ => rows(&snap, "SELECT count(*) FROM swarm_pair_keys"),
            };
            // The live store records the other, so the plain form drops it
            // too: nothing in the snapshot uses it.
            assert_eq!(left, [if version == 25 { "0" } else { "2" }], "v{version}");
            assert!(
                crate::pair_use::gone(store.connection())
                    .unwrap()
                    .is_empty()
            );
        }
    }

    /// A snapshot from before a restore keeps a pair the live store dropped
    /// that the journal doesn't name by hash, as it can store what the live
    /// store never had; one named by hash goes, and so do both from a later
    /// snapshot. With no record of when, every snapshot counts as from before.
    #[test]
    fn a_snapshot_from_before_a_restore_keeps_what_isnt_named() {
        let h = |n: u8| [n; 20];
        for (restored, left) in [
            (None, "2"),
            (Some(T), "2"),
            (Some(T - TAKEN_MARGIN + 1), "2"),
            (Some(T - TAKEN_MARGIN), "0"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (mut store, db) = live(dir.path());
            let c = store.connection();
            crate::pairs::record(c, &[h(0x51), h(0x52)]).unwrap();
            crate::pairs::record(c, &[h(0x53), h(0x54)]).unwrap();
            insert_torrent(c, 1, h(0x53), "x");
            let snap = take(&store, &db, Plan::KNOWN_THROUGH + 1, T);
            let c = store.connection();
            c.execute("DELETE FROM settings WHERE key = 'pairs.restored'", [])
                .unwrap();
            if let Some(at) = restored {
                crate::pair_use::restored(c, at).unwrap();
            }
            assert_eq!(crate::pair_use::forget(c, &[h(0x51)]).unwrap(), 1);
            store.delete_torrents(&[h(0x53)]).unwrap();
            stamp(&store, T);
            let r = store.purge_snapshots(T + DAY, 0);
            assert!(r.warnings.is_empty(), "{:?}", r.warnings);
            assert_eq!(
                rows(&snap, "SELECT count(*) FROM swarm_pair_keys"),
                [left],
                "{restored:?}"
            );
            let c = Connection::open(&snap).unwrap();
            crate::pair_key::ensure_registered(&c).unwrap();
            let named = crate::pairs::partners(&c, &h(0x53)).unwrap();
            assert!(named.is_empty(), "{restored:?}: named by hash");
        }
    }

    /// A rollback's copy keeps the pair of a torrent it stores without its
    /// v2 hash, loses one it doesn't use, and records when it was restored:
    /// the latest of its own record, the live store's and now.
    #[test]
    fn a_restored_copy_keeps_its_stored_pairs_and_records_when() {
        let h = |n: u8| [n; 20];
        for (own, lives, want) in [
            (None, 0, T + DAY),
            (Some(1), 2, T + DAY),
            (Some(T + 2 * DAY), 0, T + 2 * DAY),
            (None, T + 3 * DAY, T + 3 * DAY),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (store, _db) = live(dir.path());
            let c = store.connection();
            crate::pair_use::restored(c, lives).unwrap();
            for n in [0x61, 0x63] {
                crate::pairs::record(c, &[h(n), h(n + 1)]).unwrap();
            }
            assert_eq!(crate::pair_use::forget(c, &[h(0x61), h(0x63)]).unwrap(), 2);
            let copy = dir.path().join("restore.tmp");
            let conn = fixture(&copy, Plan::KNOWN_THROUGH);
            for n in [0x61, 0x63] {
                crate::pairs::record(&conn, &[h(n), h(n + 1)]).unwrap();
            }
            insert_torrent(&conn, 1, h(0x61), "x");
            if let Some(at) = own {
                crate::pair_use::restored(&conn, at).unwrap();
            }
            drop(conn);
            purge_for_restore(c, &copy, T + DAY).unwrap().unwrap();
            let conn = Connection::open(&copy).unwrap();
            crate::pair_key::ensure_registered(&conn).unwrap();
            let left = |n| crate::pairs::partners(&conn, &h(n)).unwrap();
            assert_eq!((left(0x62), left(0x64)), (vec![h(0x61)], vec![]));
            let at = "SELECT value FROM settings WHERE key = 'pairs.restored'";
            assert_eq!(rows(&copy, at), [want.to_string()]);
        }
    }

    /// A hold taken in the restored build, after a rollback, under one hash
    /// of a pair whose other hash the snapshot stores reaches that stored
    /// hash: the snapshot keeps the pair record of what it stores, though
    /// nothing in it holds or lists either hash and the live store records
    /// the pair.
    #[test]
    fn a_later_hold_reaches_the_stored_partner_after_a_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let (a, b) = ([0xe1u8; 20], [0xe2u8; 20]);
        crate::pairs::record(store.connection(), &[a, b]).unwrap();
        let snap = crate::schema::snapshot_path(&db, 25);
        {
            let s = fixture(&snap, 24);
            s.execute(
                "INSERT INTO swarm_pairs (v1, v2) VALUES (?1, ?2)",
                params![&a[..], &b[..]],
            )
            .unwrap();
            s.execute(
                "INSERT INTO torrents (info_hash, name, size, piece_len, piece_count, file_count,
                     info_size, flags, discovered_at, metadata_at, last_seen_at)
                 VALUES (?1, 'x', 1, 1, 1, 1, 1, 0, 1, 1, 1)",
                [&b[..]],
            )
            .unwrap();
        }
        set_modified(&snap, T).unwrap();
        let r = store.purge_snapshots(T + DAY, 0);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(rows(&snap, "SELECT count(*) FROM swarm_pairs"), ["1"]);
        let staged = dir.path().join("restore.tmp");
        std::fs::copy(&snap, &staged).unwrap();
        purge_for_restore(store.connection(), &staged, T + DAY).unwrap();
        // The restored build holds a later: its own lookup (V19's) finds b.
        let c = Connection::open(&staged).unwrap();
        c.execute(
            "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'R-1', 1)",
            [&a[..]],
        )
        .unwrap();
        let partner: Vec<u8> = c
            .query_row(
                "SELECT v2 FROM swarm_pairs WHERE v1 = ?1 UNION SELECT v1 FROM swarm_pairs WHERE v2 = ?1",
                [&a[..]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(partner, b.to_vec());
    }

    /// With no live store to check its pair records against, the pass
    /// leaves a snapshot's plain records as they are.
    #[test]
    fn with_no_live_store_the_plain_records_stay() {
        let dir = tempfile::tempdir().unwrap();
        let (store, db) = live(dir.path());
        let (a, b) = ([0xd1u8; 20], [0xd2u8; 20]);
        crate::pairs::record(store.connection(), &[a, b]).unwrap();
        let snap = crate::schema::snapshot_path(&db, 25);
        {
            let s = fixture(&snap, 24);
            s.execute(
                "INSERT INTO swarm_pairs (v1, v2) VALUES (?1, ?2)",
                params![&a[..], &b[..]],
            )
            .unwrap();
        }
        set_modified(&snap, T).unwrap();
        let live = Live::read(store.connection(), i64::MIN, None).unwrap();
        let snapshot = Snapshot {
            path: snap.clone(),
            name: String::new(),
            kind: Kind::BeforeRollback,
            taken_at: Some(T),
        };
        let outcome = purge_one(&snapshot, &live, i64::MIN, T + DAY, 0, None, None, None).unwrap();
        assert!(matches!(outcome, Outcome::Unchanged));
        assert_eq!(rows(&snap, "SELECT count(*) FROM swarm_pairs"), ["1"]);
        // With the live store, the same pass drops it.
        let outcome = purge_one(
            &snapshot,
            &live,
            i64::MIN,
            T + DAY,
            0,
            None,
            Some(store.connection()),
            None,
        )
        .unwrap();
        assert!(matches!(outcome, Outcome::Purged(_)));
        assert_eq!(rows(&snap, "SELECT count(*) FROM swarm_pairs"), ["0"]);
    }

    mod plain_pairs_oracle {
        use super::*;
        use proptest::prelude::*;

        /// One case: 8 hashes in 4 pairs. The live store records the pairs
        /// in `live_pairs`; the snapshot, those in `snap_pairs`, in the
        /// plain form. Each hash may be held in the snapshot, held in the live
        /// store, listed in the snapshot's or the live store's lists,
        /// stored as a torrent in the snapshot, and have an unverified item
        /// and an import candidate there (what the hold tables' triggers
        /// clear under a held hash's partner).
        #[derive(Debug, Clone)]
        struct Case {
            live_pairs: Vec<bool>,
            snap_pairs: Vec<bool>,
            snap_held: Vec<u8>,
            live_held: Vec<u8>,
            snap_listed: Vec<u8>,
            live_listed: Vec<u8>,
            stored: Vec<bool>,
            unstored: Vec<bool>,
        }

        fn case() -> impl Strategy<Value = Case> {
            (
                prop::collection::vec(any::<bool>(), 4),
                prop::collection::vec(any::<bool>(), 4),
                // Values past the kinds hold or list nothing, so a hash is
                // often outside everything.
                prop::collection::vec(0u8..8, 8),
                prop::collection::vec(0u8..12, 8),
                prop::collection::vec(0u8..8, 8),
                prop::collection::vec(0u8..12, 8),
                prop::collection::vec(any::<bool>(), 8),
                prop::collection::vec(any::<bool>(), 8),
            )
                .prop_map(
                    |(
                        live_pairs,
                        snap_pairs,
                        snap_held,
                        live_held,
                        snap_listed,
                        live_listed,
                        stored,
                        unstored,
                    )| {
                        Case {
                            // Either store may record a pair the other doesn't.
                            snap_pairs,
                            live_pairs,
                            snap_held,
                            live_held,
                            snap_listed,
                            live_listed,
                            stored,
                            unstored,
                        }
                    },
                )
        }

        fn hash(i: usize) -> [u8; 20] {
            [0x30 + i as u8; 20]
        }

        /// `listed[i]`: 0 none, 1 a floor-marked list, 2 another enabled
        /// list, 3 a disabled list.
        fn lists(c: &Connection, listed: &[u8]) {
            for (kind, floor, enabled) in [(1u8, 1, 1), (2, 0, 1), (3, 0, 0)] {
                let data: Vec<u8> = listed
                    .iter()
                    .enumerate()
                    .filter(|(_, l)| **l == kind)
                    .flat_map(|(i, _)| hash(i))
                    .collect();
                c.execute(
                    "INSERT INTO subscriptions (url, name, kind, action, floor, enabled,
                         interval_secs, updated_at)
                     VALUES (?1, ?1, 0, 4, ?2, ?3, 3600, 1)",
                    params![format!("https://l{kind}.invalid/l"), floor, enabled],
                )
                .unwrap();
                c.execute(
                    "INSERT INTO subscription_data (sub_id, pending, entries, data)
                     VALUES (?1, 0, ?2, ?3)",
                    params![c.last_insert_rowid(), (data.len() / 20) as i64, data],
                )
                .unwrap();
            }
        }

        fn build(dir: &Path, k: &Case) -> (Store, PathBuf) {
            let (store, db) = live(dir);
            let c = store.connection();
            for (p, on) in k.live_pairs.iter().enumerate() {
                if *on {
                    crate::pairs::record(c, &[hash(2 * p), hash(2 * p + 1)]).unwrap();
                }
            }
            for (i, held) in k.live_held.iter().enumerate() {
                let h = &hash(i)[..];
                match held {
                    1 => c
                        .execute(
                            "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'L-1', 1)",
                            [h],
                        )
                        .map(drop),
                    2 => c
                        .execute(
                            "INSERT INTO quarantine (hash, rule, sealed, at, expires_at)
                             VALUES (?1, 'L-2', NULL, 1, ?2)",
                            params![h, T + 400 * DAY],
                        )
                        .map(drop),
                    3 => c
                        .execute(
                            "INSERT INTO cs_hashes (hash, origin, added_at) VALUES (?1, 1, 1)",
                            [h],
                        )
                        .map(drop),
                    _ => Ok(()),
                }
                .unwrap();
            }
            lists(c, &k.live_listed);
            let snap = crate::schema::snapshot_path(&db, 25);
            let s = fixture(&snap, 24);
            for (p, on) in k.snap_pairs.iter().enumerate() {
                if *on {
                    s.execute(
                        "INSERT INTO swarm_pairs (v1, v2) VALUES (?1, ?2)",
                        params![&hash(2 * p)[..], &hash(2 * p + 1)[..]],
                    )
                    .unwrap();
                }
            }
            for (i, held) in k.snap_held.iter().enumerate() {
                let h = &hash(i)[..];
                match held {
                    1 => s
                        .execute(
                            "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'S-1', 1)",
                            [h],
                        )
                        .map(drop),
                    2 => s
                        .execute(
                            "INSERT INTO quarantine (hash, rule, sealed, at, expires_at)
                             VALUES (?1, 'S-2', NULL, 1, ?2)",
                            params![h, T + 400 * DAY],
                        )
                        .map(drop),
                    3 => s
                        .execute(
                            "INSERT INTO cs_hashes (hash, origin, added_at) VALUES (?1, 1, 1)",
                            [h],
                        )
                        .map(drop),
                    _ => Ok(()),
                }
                .unwrap();
            }
            lists(&s, &k.snap_listed);
            // An odd hash is stored as the truncated v2 hash of a row under
            // another v1 hash only.
            let v2 = |i: usize| {
                let mut v = [0x5au8; 32];
                v[..20].copy_from_slice(&hash(i));
                v
            };
            let other = |i: usize| [0x90 + i as u8; 20];
            for (i, on) in k.stored.iter().enumerate() {
                if *on {
                    let (v1, v2) = if i % 2 == 1 {
                        (other(i), Some(v2(i)))
                    } else {
                        (hash(i), None)
                    };
                    s.execute(
                        "INSERT INTO torrents (info_hash, info_hash_v2, name, size, piece_len,
                             piece_count, file_count, info_size, flags, discovered_at,
                             metadata_at, last_seen_at)
                         VALUES (?1, ?2, 'x', 1, 1, 1, 1, 1, 0, 1, 1, 1)",
                        params![&v1[..], v2.as_ref().map(|v| &v[..])],
                    )
                    .unwrap();
                }
            }
            s.execute_batch(
                "INSERT INTO sources (id, plugin, version, state, added_at)
                     VALUES (0, 'dht', '1', 0, 0);
                 INSERT INTO import_sources (id, adapter, dataset, schema_sig)
                     VALUES (1, 'magnetico', x'01', x'02');
                 INSERT INTO import_jobs (id, source, adapter_ver, contract_ver, phase, control,
                     options, created_at, updated_at) VALUES (1, 1, 1, 1, 2, 0, x'', 0, 0);",
            )
            .unwrap();
            for (i, on) in k.unstored.iter().enumerate() {
                if !*on {
                    continue;
                }
                if i % 2 == 1 {
                    s.execute(
                        "INSERT INTO import_candidates (hash, hash_v2, job, name, missing,
                             privacy, at) VALUES (?1, ?2, 1, CAST('a' AS BLOB), 6, 0, 0)",
                        params![&[0xa0 + i as u8; 20][..], &v2(i)[..]],
                    )
                    .unwrap();
                    continue;
                }
                s.execute(
                    "INSERT INTO unverified_items (network, key, source_id, sources, flags,
                         claims, first_at, last_at) VALUES (0, ?1, 0, 1, 0, NULL, 0, 0)",
                    [&hash(i)[..]],
                )
                .unwrap();
                s.execute(
                    "INSERT INTO import_candidates (hash, job, name, missing, privacy, at)
                         VALUES (?1, 1, CAST('a' AS BLOB), 6, 0, 0)",
                    [&hash(i)[..]],
                )
                .unwrap();
            }
            drop(s);
            set_modified(&snap, T).unwrap();
            (store, snap)
        }

        /// Everything a rollback to the copy restores that a hold or list
        /// reaches: the copy's rows and holds, and each hash's partners in
        /// it, for the hashes it holds, stores or any of its lists names.
        /// Read here with SQL of its own, not through the code under test.
        fn reach(copy: &Path) -> Vec<String> {
            let mut out = Vec::new();
            for sql in [
                "SELECT hex(info_hash) FROM torrents ORDER BY 1",
                "SELECT hex(hash) || rule FROM tombstones ORDER BY 1",
                "SELECT hex(hash) || rule FROM quarantine ORDER BY 1",
                "SELECT hex(hash) FROM cs_hashes ORDER BY 1",
                "SELECT id FROM list_pending ORDER BY 1",
                "SELECT hex(key) FROM unverified_items ORDER BY 1",
                "SELECT hex(hash) FROM import_candidates ORDER BY 1",
            ] {
                out.push(format!("{sql}: {:?}", rows(copy, sql)));
            }
            let c = Connection::open(copy).unwrap();
            let mut keep = std::collections::BTreeSet::new();
            let mut stmt = c
                .prepare(
                    "SELECT hash FROM tombstones UNION SELECT hash FROM quarantine
                     UNION SELECT hash FROM cs_hashes UNION SELECT info_hash FROM torrents
                     UNION SELECT substr(info_hash_v2, 1, 20) FROM torrents
                         WHERE info_hash_v2 IS NOT NULL
                     UNION SELECT key FROM unverified_items WHERE network = 0
                     UNION SELECT hash FROM import_candidates
                     UNION SELECT substr(hash_v2, 1, 20) FROM import_candidates
                         WHERE hash_v2 IS NOT NULL",
                )
                .unwrap();
            for h in stmt.query_map([], |r| r.get::<_, Vec<u8>>(0)).unwrap() {
                keep.insert(h.unwrap());
            }
            drop(stmt);
            let mut stmt = c
                .prepare(
                    "SELECT data FROM subscription_data
                     UNION ALL SELECT value FROM settings WHERE key LIKE 'floor.pending:%'",
                )
                .unwrap();
            for d in stmt.query_map([], |r| r.get::<_, Vec<u8>>(0)).unwrap() {
                keep.extend(d.unwrap().chunks_exact(20).map(<[u8]>::to_vec));
            }
            drop(stmt);
            for h in keep {
                let mut stmt = c
                    .prepare(
                        "SELECT hex(v2) FROM swarm_pairs WHERE v1 = ?1
                         UNION SELECT hex(v1) FROM swarm_pairs WHERE v2 = ?1 ORDER BY 1",
                    )
                    .unwrap();
                let p: Vec<String> = stmt
                    .query_map([&h[..]], |r| r.get(0))
                    .unwrap()
                    .map(Result::unwrap)
                    .collect();
                out.push(format!("{}: {p:?}", h[0]));
            }
            out
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(64))]

            /// A rollback to a snapshot the pass trimmed reaches what a
            /// rollback to the same snapshot untrimmed reaches, and the
            /// pass leaves the same rows and reach either way.
            #[test]
            fn a_trimmed_snapshot_restores_the_same_reach(k in case()) {
                let run = |keep_plain: bool| -> (Vec<String>, Vec<String>) {
                    /// Turns the trim back on however the run ends.
                    struct On;
                    impl Drop for On {
                        fn drop(&mut self) {
                            crate::pairs::KEEP_PLAIN.with(|c| c.set(false));
                        }
                    }
                    let _on = On;
                    crate::pairs::KEEP_PLAIN.with(|c| c.set(keep_plain));
                    let dir = tempfile::tempdir().unwrap();
                    let (mut store, snap) = build(dir.path(), &k);
                    let r = store.purge_snapshots(T + DAY, 0);
                    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
                    let after_pass = reach(&snap);
                    let staged = dir.path().join("restore.tmp");
                    std::fs::copy(&snap, &staged).unwrap();
                    purge_for_restore(store.connection(), &staged, T + DAY).unwrap();
                    (after_pass, reach(&staged))
                };
                let (pass_kept, restore_kept) = run(true);
                let (pass_trimmed, restore_trimmed) = run(false);
                prop_assert_eq!(pass_trimmed, pass_kept);
                prop_assert_eq!(restore_trimmed, restore_kept);
            }
        }
    }

    /// Every table's rows, for comparing a copy's holds.
    fn rows(path: &Path, sql: &str) -> Vec<String> {
        let conn = Connection::open(path).unwrap();
        let mut stmt = conn.prepare(sql).unwrap();
        let n = stmt.column_count();
        stmt.query_map([], |r| {
            Ok((0..n)
                .map(|i| match r.get_ref(i).unwrap() {
                    rusqlite::types::ValueRef::Blob(b) if b.len() == 20 => format!("h{}", b[0]),
                    rusqlite::types::ValueRef::Blob(b) => String::from_utf8_lossy(b).into(),
                    rusqlite::types::ValueRef::Text(t) => String::from_utf8_lossy(t).into(),
                    rusqlite::types::ValueRef::Integer(i) => i.to_string(),
                    v => format!("{v:?}"),
                })
                .collect::<Vec<_>>()
                .join(" "))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    /// Rolling back to a snapshot taken before another rule replaced a
    /// worker's report keeps that rule, not the report: once the report's
    /// time is up, the key is still held.
    #[test]
    fn a_rollback_keeps_the_rule_that_replaced_a_workers_report() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        // Live: user, list and claim rules took the reports' place.
        for (h, rule) in [(30u8, "user"), (31, "LIST-2"), (32, "SRC-2")] {
            store
                .connection()
                .execute(
                    "INSERT INTO tombstones (hash, rule, at) VALUES (?1, ?2, ?3)",
                    params![&[h; 20][..], rule, T + DAY],
                )
                .unwrap();
        }
        // The snapshot still has the reports, older.
        let copy = dir.path().join("before.tmp");
        let conn = fixture(&copy, Plan::KNOWN_THROUGH);
        for h in [30u8, 31, 32] {
            conn.execute(
                "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'worker-floor:7', ?2)",
                params![&[h; 20][..], T - DAY],
            )
            .unwrap();
        }
        drop(conn);
        purge_for_restore(store.connection(), &copy, T + DAY).unwrap();
        assert_eq!(
            rows(&copy, "SELECT hash, rule FROM tombstones ORDER BY hash"),
            ["h30 user", "h31 LIST-2", "h32 SRC-2"]
        );
        // The reports' time passes, and the worker is revoked: still held.
        let mut restored = Store::open(&copy, StoreConfig::default()).unwrap();
        assert!(restored.expire_worker_floor(i64::MAX).unwrap().is_empty());
        assert!(restored.purge_worker_floor(7).unwrap().is_empty());
        assert_eq!(
            restored
                .held_among(&[[30; 20], [31; 20], [32; 20]])
                .unwrap(),
            vec![true, true, true]
        );
    }

    /// A rollback's merge ranks holds: the local floor, then a kept hold,
    /// then an adult hold, then any other of the core's, then any other,
    /// then a worker's floor report.
    #[test]
    fn carry_rank_puts_a_workers_report_below_every_other_hold() {
        let conn = Connection::open_in_memory().unwrap();
        let rank = |rule: &str| -> i64 {
            conn.query_row(&format!("SELECT {}", carry_rank("?1")), [rule], |r| {
                r.get(0)
            })
            .unwrap()
        };
        let order = [
            rank("CS-1a"),
            rank("CS-0a"),
            rank("CS-4+adult"),
            rank("CS-3"),
            rank("U-1"),
            rank("worker-floor:7"),
        ];
        assert_eq!(order, [4, 3, 2, 1, 0, -1]);
        assert_eq!(rank("WORKER-FLOOR:7"), 0, "the prefix is exact");
    }

    /// A rollback's copy gains the holds recorded since the snapshot
    /// (CS-1 entries, imported ones too, tombstones and quarantine, its
    /// sealed name still sealed), and the torrents they hold go. On a
    /// conflict the stronger hold, then the later one, wins; a hold only
    /// the copy has stays.
    #[test]
    fn purge_for_restore_carries_the_holds() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _db) = live(dir.path());
        let c = store.connection();
        let tomb = |h: u8, rule: &str, at: i64| {
            c.execute(
                "INSERT INTO tombstones (hash, rule, at) VALUES (?1, ?2, ?3)",
                params![&[h; 20][..], rule, at],
            )
            .unwrap();
        };
        // New since the snapshot.
        tomb(3, "CS-3", T + DAY);
        quarantine(c, [4; 20], "CS-2a", b"sealed-new-name", T + 30 * DAY);
        // Conflicts: a floor tombstone and an adult one outrank a later
        // one; otherwise the later wins.
        tomb(10, "CS-3", T + DAY);
        tomb(11, "CS-4", T + DAY);
        tomb(12, "CS-4", T + DAY);
        quarantine(c, [13; 20], "CS-2a", b"sealed-requeued", T + 40 * DAY);
        quarantine(c, [15; 20], "CS-2a", b"sealed-plain", T + 40 * DAY);
        // The copy's is later (rolling forward): it stays.
        tomb(17, "CS-4", T + DAY);
        quarantine(c, [18; 20], "CS-2a", b"sealed-live18", T + 10 * DAY);
        // Tombstoned here, quarantined in the copy: the tombstone wins.
        tomb(19, "CS-3", T + DAY);
        // A worker's floor report ranks below every other hold: the copy's
        // later row under another rule wins over it.
        tomb(20, "worker-floor:7", T + DAY);
        // ...and never over the locked floor's own row, which a revoke's
        // purge or the report's expiry must not be able to delete.
        tomb(21, "worker-floor:7", T + DAY);
        // Expired: carried, then turned into a tombstone as live.
        quarantine(c, [16; 20], "CS-9+adult", b"sealed-expired", T);
        store.add_cs_hashes(&[[1; 20]], 1, T + DAY).unwrap();
        store.add_cs_hashes(&[[2; 20]], 2, T + DAY).unwrap();
        store.add_cs_hashes(&[[7; 20]], 0, T + DAY).unwrap();
        store.add_cs_hashes(&[[8; 20]], 2, T + DAY).unwrap();
        store.add_cs_sig(42, T + DAY).unwrap();
        store.set_core_switch("CS-5", false).unwrap();
        store.set_core_switch("CS-6", true).unwrap();

        for version in [3, 4, 9, 12, Plan::KNOWN_THROUGH] {
            let copy = dir.path().join(format!("held-v{version}.tmp"));
            let conn = fixture(&copy, version);
            insert_torrent(&conn, 1, [3; 20], "tombstoned since");
            insert_torrent(&conn, 2, [1; 20], "reported since");
            insert_torrent(&conn, 3, [2; 20], "imported since");
            insert_torrent(&conn, 4, [9; 20], "kept");
            if version >= 4 {
                let tomb = |h: u8, rule: &str, at: i64| {
                    conn.execute(
                        "INSERT INTO tombstones (hash, rule, at) VALUES (?1, ?2, ?3)",
                        params![&[h; 20][..], rule, at],
                    )
                    .unwrap();
                };
                tomb(10, "CS-1a", T - DAY);
                tomb(11, "CS-3", T - DAY);
                tomb(12, "CS-3+adult", T - DAY);
                tomb(14, "CS-3", T - DAY);
                quarantine(&conn, [13; 20], "CS-2a", b"sealed-old", T + 5 * DAY);
                quarantine(&conn, [15; 20], "CS-9+adult", b"sealed-adult", T + 5 * DAY);
                tomb(17, "CS-3", T + 5 * DAY);
                quarantine(&conn, [18; 20], "CS-2a", b"sealed-copy18", T + 40 * DAY);
                quarantine(&conn, [19; 20], "CS-2a", b"sealed-copy19", T + 40 * DAY);
                tomb(20, "CS-3", T + 5 * DAY);
                tomb(21, "CS-1a", T - DAY);
                conn.execute_batch(
                    "INSERT INTO cs_sigs (sig, added_at) VALUES (7, 0);
                     INSERT INTO core_membership (rule, enabled)
                     VALUES ('CS-3', 0), ('CS-5', 0), ('CS-6', 0);",
                )
                .unwrap();
                for (h, origin) in [(7u8, 2i64), (8, 1)] {
                    conn.execute(
                        "INSERT INTO cs_hashes (hash, origin, added_at) VALUES (?1, ?2, ?3)",
                        params![&[h; 20][..], origin, T - DAY],
                    )
                    .unwrap();
                }
            }
            drop(conn);
            let n = purge_for_restore(store.connection(), &copy, T + 2 * DAY).unwrap();
            assert_eq!(n, Some(3), "v{version}");
            quick_check(&copy);
            assert_eq!(
                rows(&copy, "SELECT name FROM torrents"),
                ["kept"],
                "v{version}"
            );
            if version < 4 {
                // No hold tables: nothing is added to the schema.
                let conn = Connection::open(&copy).unwrap();
                assert!(!has_table(&conn, "tombstones").unwrap());
                continue;
            }
            assert_eq!(
                rows(&copy, "SELECT hash, origin FROM cs_hashes ORDER BY hash"),
                ["h1 1", "h2 2", "h7 0", "h8 1"],
                "v{version}"
            );
            let d = |n: i64| (T + n * DAY).to_string();
            assert_eq!(
                rows(&copy, "SELECT hash, rule, at FROM tombstones ORDER BY hash"),
                [
                    format!("h3 CS-3 {}", d(1)),
                    format!("h10 CS-1a {}", d(-1)),
                    format!("h11 CS-4 {}", d(1)),
                    format!("h12 CS-3+adult {}", d(-1)),
                    format!("h14 CS-3 {}", d(-1)),
                    format!("h16 CS-9+adult {}", d(-30)),
                    format!("h17 CS-3 {}", d(5)),
                    format!("h19 CS-3 {}", d(1)),
                    format!("h20 CS-3 {}", d(5)),
                    format!("h21 CS-1a {}", d(-1)),
                ],
                "v{version}"
            );
            assert_eq!(
                rows(
                    &copy,
                    "SELECT hash, rule, sealed, expires_at FROM quarantine ORDER BY hash"
                ),
                [
                    format!("h4 CS-2a sealed-new-name {}", d(30)),
                    format!("h13 CS-2a sealed-requeued {}", d(40)),
                    format!("h15 CS-9+adult sealed-adult {}", d(5)),
                    format!("h18 CS-2a sealed-copy18 {}", d(40)),
                    // Both rows stay (`purge_filter` doesn't release a
                    // tombstoned hash when its quarantine expires), but
                    // the name goes: the store holds none for it.
                    format!("h19 CS-2a Null {}", d(40)),
                ],
                "v{version}"
            );
            assert!(!contains(&copy, b"sealed-expired"), "v{version}");
            assert_eq!(
                rows(&copy, "SELECT sig FROM cs_sigs ORDER BY sig"),
                ["7", "42"],
                "v{version}"
            );
            // Off in the copy, on in the store (listed or not): on.
            assert_eq!(
                rows(
                    &copy,
                    "SELECT rule, enabled FROM core_membership ORDER BY rule"
                ),
                ["CS-3 1", "CS-5 0", "CS-6 1"],
                "v{version}"
            );
        }
    }

    /// A store that holds a carried row of its own rolls back to a copy
    /// without pack tables: the copy's carried row is written from the
    /// store's switches, once.
    #[test]
    fn purge_for_restore_writes_one_carried_row() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _db) = live(dir.path());
        store.set_pack_switch("malware", true).unwrap();
        store
            .update_settings_text(&[(crate::rules::PACKS_CARRIED_KEY, "lures=1")], &[])
            .unwrap();
        let copy = dir.path().join("carried-v6.tmp");
        drop(fixture(&copy, 6));
        let n = purge_for_restore(store.connection(), &copy, T).unwrap();
        assert_eq!(n, Some(0));
        assert_eq!(
            rows(
                &copy,
                &format!(
                    "SELECT value FROM settings WHERE key = '{}'",
                    crate::rules::PACKS_CARRIED_KEY
                )
            ),
            ["malware=1"]
        );
    }

    /// A rollback's copy keeps the store's pack state: the store's
    /// switches, overrides and applied versions, a value the copy's
    /// release may not know included. The copy's core re-judge is due. A
    /// copy without pack tables gets them in `settings`, and its upgrade's
    /// pack defaults write them first.
    #[test]
    fn purge_for_restore_carries_the_packs() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _db) = live(dir.path());
        store.set_pack_switch("malware", true).unwrap();
        store.set_pack_switch("SC-1", false).unwrap();
        store.set_pack_override("MW-2", Some("1\n2\nhide")).unwrap();
        store
            .write_pack_versions([Some("MW-1@1\nMW-2@99\nZZ-9@1"); 2], None)
            .unwrap();
        store
            .update_settings_text(&[(crate::PACKS_SEEDED_KEY, "1")], &[])
            .unwrap();
        let live_settings = |prefix: &str| -> Vec<String> {
            let mut stmt = store
                .connection()
                .prepare(
                    "SELECT key, value FROM settings WHERE substr(key, 1, ?2) = ?1 ORDER BY key",
                )
                .unwrap();
            stmt.query_map(params![prefix, prefix.len() as i64], |r| {
                Ok(format!(
                    "{} {}",
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
        };
        let want: Vec<String> = PACK_PREFIXES
            .iter()
            .flat_map(|p| live_settings(p))
            .collect();
        assert!(want.iter().any(|r| r.contains("MW-2@99")), "{want:?}");

        for version in [6, 7, Plan::KNOWN_THROUGH] {
            let copy = dir.path().join(format!("packs-v{version}.tmp"));
            let conn = fixture(&copy, version);
            if version >= 7 {
                conn.execute_batch(
                    "INSERT INTO pack_switches (id, enabled)
                     VALUES ('malware', 0), ('lures', 1), ('SC-1', 1);
                     INSERT INTO settings (key, value) VALUES
                         ('filter.packs.applied', 'MW-1@1'),
                         ('filter.pack_override:MW-1', '1\n1\nflag');",
                )
                .unwrap();
            }
            drop(conn);
            let n = purge_for_restore(store.connection(), &copy, T).unwrap();
            assert_eq!(n, Some(0), "v{version}");
            quick_check(&copy);
            if version < 7 {
                // No pack tables: the switches wait in `settings`, without
                // the defaults' markers, and the upgrade's pack defaults
                // write them before any off row.
                let conn = Connection::open(&copy).unwrap();
                assert!(!has_table(&conn, "pack_switches").unwrap());
                drop(conn);
                assert_eq!(
                    rows(
                        &copy,
                        &format!(
                            "SELECT value FROM settings WHERE key = '{}'",
                            crate::rules::PACKS_CARRIED_KEY
                        )
                    ),
                    ["SC-1=0\nmalware=1"]
                );
                assert!(
                    rows(
                        &copy,
                        &format!(
                            "SELECT key FROM settings WHERE key = '{}'",
                            crate::PACKS_DEFAULTS_KEY
                        )
                    )
                    .is_empty()
                );
                let mut upgraded = Store::open(&copy, StoreConfig::default()).unwrap();
                assert!(
                    upgraded
                        .apply_pack_defaults(false, &["malware", "lures"], None)
                        .unwrap()
                );
                drop(upgraded);
                assert_eq!(
                    rows(&copy, "SELECT id, enabled FROM pack_switches ORDER BY id"),
                    ["SC-1 0", "lures 0", "malware 1"]
                );
                continue;
            }
            assert_eq!(
                rows(&copy, "SELECT id, enabled FROM pack_switches ORDER BY id"),
                ["SC-1 0", "malware 1"],
                "v{version}"
            );
            let got: Vec<String> = PACK_PREFIXES
                .iter()
                .flat_map(|p| {
                    let len = p.len();
                    rows(
                        &copy,
                        &format!(
                            "SELECT key, value FROM settings \
                             WHERE substr(key, 1, {len}) = '{p}' ORDER BY key"
                        ),
                    )
                })
                .collect();
            assert_eq!(got, want, "v{version}");
            assert_eq!(
                rows(
                    &copy,
                    &format!(
                        "SELECT value FROM settings WHERE key = '{}'",
                        crate::CORE_PHASE_KEY
                    )
                ),
                ["1"],
                "v{version}: the re-judge is due"
            );
        }
    }

    /// One row in each table of filter rules, told apart by `n`, and a set
    /// kept for Undo.
    fn filter_rules(c: &Connection, n: i64) {
        c.execute_batch(&format!(
            "INSERT INTO filter_rules (id, position, query, action, enabled, shadow_until,
                 unless_query) VALUES ({n}, 1, 'rule{n}', 2, 1, {n}00, 'unless{n}');
             INSERT INTO override_list (id, kind, value, strength, scope, created_at, expires_at,
                 shadow_until, hits)
                 VALUES ({n}, 1, CAST('word{n}' AS BLOB), 0, 'scope{n}', {n}, {n}00, NULL, {n});
             INSERT INTO filter_exceptions (id, rule, kind, value)
                 VALUES ({n}, 'U-{n}', 2, CAST('query{n}' AS BLOB));
             INSERT INTO filter_allow (id, query) VALUES ({n}, 'allow{n}');
             INSERT INTO filter_fixtures (id, rule, must_match, tokens)
                 VALUES ({n}, 'U-{n}', 1, x'0{n}');
             INSERT INTO rule_set_prev (id, data) VALUES (1, x'0{n}');"
        ))
        .unwrap();
        if has_table(c, CLASS_RULES).unwrap() {
            c.execute(
                "INSERT INTO class_rules (id, query, adult) VALUES (?1, 'x', 1)",
                [n],
            )
            .unwrap();
        }
    }

    fn rules_in(c: &Connection) -> Vec<Vec<Vec<Raw>>> {
        (RULE_TABLES.iter())
            .filter(|(table, _)| has_table(c, table).unwrap())
            .map(|(table, columns)| {
                raw_rows(c, &format!("SELECT {columns} FROM {table} ORDER BY id")).unwrap()
            })
            .collect()
    }

    /// The copy's filter rules become the store's, none of them included,
    /// each row as it is: an override keeps its end date. The set kept for
    /// Undo goes, and both kinds of re-judge are due.
    #[test]
    fn a_rollbacks_copy_keeps_your_filter_rules() {
        let setting = |c: &Connection, key: &str| -> Option<Raw> {
            raw_rows(
                c,
                &format!("SELECT value FROM settings WHERE key = '{key}'"),
            )
            .unwrap()
            .pop()
            .and_then(|mut r| r.pop())
        };
        for (now, then) in [(Some(2), Some(1)), (Some(2), None), (None, Some(1))] {
            let dir = tempfile::tempdir().unwrap();
            let (store, _db) = live(dir.path());
            let c = store.connection();
            if let Some(n) = now {
                filter_rules(c, n);
            }
            // A rule that had id 9 is gone; its id stays taken, as does the
            // copy's own last one, below.
            set_sequence(c, "filter_rules", 9).unwrap();
            set_sequence(c, "filter_allow", 3).unwrap();
            put_setting(c, crate::rules::CLASS_GEN, &4).unwrap();
            for version in [7, 12, 26, Plan::KNOWN_THROUGH] {
                let copy = dir.path().join("rules.tmp");
                let _ = std::fs::remove_file(&copy);
                let conn = fixture(&copy, version);
                if let Some(n) = then {
                    filter_rules(&conn, n);
                }
                set_sequence(&conn, "filter_allow", 11).unwrap();
                put_setting(&conn, crate::rules::CLASS_GEN, &6).unwrap();
                put_setting(&conn, "classify.requeue_pending", &"[]").unwrap();
                drop(conn);
                let case = format!("v{version} {now:?} {then:?}");
                purge_for_restore(c, &copy, T).unwrap().unwrap();
                let conn = Connection::open(&copy).unwrap();
                let mut want = rules_in(c);
                want.truncate(rules_in(&conn).len());
                assert_eq!(rules_in(&conn), want, "{case}");
                assert_eq!(sequence(&conn, "filter_rules").unwrap(), Some(9), "{case}");
                assert_eq!(sequence(&conn, "filter_allow").unwrap(), Some(11), "{case}");
                let undo = raw_rows(&conn, "SELECT * FROM rule_set_prev").unwrap();
                assert!(undo.is_empty(), "{case}");
                let phase = setting(&conn, crate::CORE_PHASE_KEY);
                assert_eq!(phase, Some(Raw::Integer(1)), "{case}: the re-judge is due");
                if version < 9 {
                    continue;
                }
                let generation = setting(&conn, crate::rules::CLASS_GEN);
                assert_eq!(generation, Some(Raw::Integer(7)), "{case}");
                let all = setting(&conn, "classify.requeue_all");
                assert_eq!(all, Some(Raw::Text(b"1".into())), "{case}");
                assert_eq!(setting(&conn, "classify.requeue_pending"), None, "{case}");
            }
        }
    }

    /// Classification rules that don't differ have nothing classified
    /// again; and a store from before the rules' tables says nothing of
    /// the copy's.
    #[test]
    fn rules_that_dont_change_put_nothing_due() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        filter_rules(store.connection(), 1);
        let old = fixture(&dir.path().join("old.db"), 5);
        for (name, live) in [("same", store.connection()), ("old", &old)] {
            let copy = dir.path().join(format!("{name}.tmp"));
            let conn = fixture(&copy, Plan::KNOWN_THROUGH);
            filter_rules(&conn, 1);
            let before = rules_in(&conn);
            drop(conn);
            purge_for_restore(live, &copy, T).unwrap().unwrap();
            let conn = Connection::open(&copy).unwrap();
            assert_eq!(rules_in(&conn), before, "{name}");
            let requeued = rows(
                &copy,
                "SELECT key FROM settings WHERE key = 'classify.requeue_all'",
            );
            assert!(requeued.is_empty(), "{name}");
        }
    }

    /// An exception to a blocklist names the list by the id it has in the
    /// copy; one to a list that's gone stays behind.
    #[test]
    fn an_exception_follows_its_blocklist() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        let c = store.connection();
        let subscribe = |c: &Connection, id: i64, name: &str| {
            c.execute(
                "INSERT INTO subscriptions (id, url, name, kind, action, interval_secs)
                 VALUES (?1, 'https://list.example/' || ?2, ?2, 0, 0, 60)",
                params![id, name],
            )
            .unwrap();
        };
        subscribe(c, 1, "a");
        subscribe(c, 3, "c");
        for (id, rule) in [(1, "L-1"), (2, "L-2"), (3, "L-3"), (4, "U-3")] {
            c.execute(
                "INSERT INTO filter_exceptions (id, rule, kind, value) VALUES (?1, ?2, 0, x'01')",
                params![id, rule],
            )
            .unwrap();
        }
        for version in [12, 26, Plan::KNOWN_THROUGH] {
            let copy = dir.path().join(format!("lists-v{version}.tmp"));
            let conn = fixture(&copy, version);
            subscribe(&conn, 1, "z");
            subscribe(&conn, 2, "a");
            drop(conn);
            purge_for_restore(c, &copy, T).unwrap().unwrap();
            assert_eq!(
                rows(&copy, "SELECT name, id FROM subscriptions ORDER BY id"),
                ["a 2", "c 3"]
            );
            assert_eq!(
                rows(&copy, "SELECT id, rule FROM filter_exceptions ORDER BY id"),
                ["1 L-2", "3 L-3", "4 U-3"],
                "v{version}"
            );
        }
    }

    fn add_key(c: &Connection, id: i64, prefix: &str, revoked: Option<i64>) {
        c.execute(
            "INSERT INTO api_keys (id, kind, name, prefix, hash, scopes, created_at, revoked_at)
             VALUES (?1, 0, ?2, ?2, CAST(substr(?2 || printf('%032d', 0), 1, 32) AS BLOB), 1, 0,
                 ?3)",
            params![id, prefix, revoked],
        )
        .unwrap();
    }

    fn keys_in(path: &Path) -> Vec<String> {
        rows(
            path,
            "SELECT prefix, revoked_at IS NOT NULL FROM api_keys ORDER BY prefix",
        )
    }

    /// A revoked key the copy never held goes along with it, so it's
    /// revoked in the next copy too.
    #[test]
    fn a_revoked_key_stays_revoked() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        let c = store.connection();
        add_key(c, 1, "first-key", None);
        let early = dir.path().join("early.db");
        c.execute("VACUUM INTO ?1", [early.to_string_lossy()])
            .unwrap();
        // Since then: a second key, and a snapshot that holds it.
        add_key(c, 2, "second-key", None);
        add_key(c, 3, "third-key", None);
        let late = dir.path().join("late.db");
        c.execute("VACUUM INTO ?1", [late.to_string_lossy()])
            .unwrap();
        // Both are revoked, then the store goes back to before them.
        c.execute("UPDATE api_keys SET revoked_at = 77 WHERE id IN (1, 2)", [])
            .unwrap();
        purge_for_restore(c, &early, T).unwrap().unwrap();
        assert_eq!(keys_in(&early), ["first-key 1", "second-key 1"]);
        // The ids it issued are still its own: the third key wasn't
        // deleted here.
        let back = Connection::open(&early).unwrap();
        crate::pair_key::ensure_registered(&back).unwrap();
        assert_eq!(sequence(&back, "api_keys").unwrap(), Some(1));
        let r = purge_for_restore(&back, &late, T).unwrap();
        assert_eq!(r, Some(0));
        assert_eq!(
            keys_in(&late),
            ["first-key 1", "second-key 1", "third-key 0"]
        );
        // Again changes nothing.
        purge_for_restore(&back, &late, T).unwrap().unwrap();
        assert_eq!(
            keys_in(&late),
            ["first-key 1", "second-key 1", "third-key 0"]
        );
    }

    /// Only the key that was revoked is.
    #[test]
    fn a_key_is_revoked_by_its_own_hash() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        add_key(store.connection(), 1, "revoked-key", Some(77));
        for version in [12, 26, Plan::KNOWN_THROUGH] {
            let copy = dir.path().join(format!("keys-v{version}.tmp"));
            add_key(&fixture(&copy, version), 1, "other-key", None);
            purge_for_restore(store.connection(), &copy, T)
                .unwrap()
                .unwrap();
            assert_eq!(
                keys_in(&copy),
                ["other-key 0", "revoked-key 1"],
                "v{version}"
            );
            // A key made later there gets an id of its own.
            let conn = Connection::open(&copy).unwrap();
            conn.execute(
                "INSERT INTO api_keys (kind, name, prefix, hash, scopes, created_at)
                 VALUES (0, 'n', 'later-key', zeroblob(32), 1, 0)",
                [],
            )
            .unwrap();
        }
    }

    /// A rollback's copy keeps the lists subscribed to since the
    /// snapshot, a floor-marked one's pending removals under the copy's
    /// id, and a floor mark set since; a copy before V6 gets the floor
    /// lists' entries as imported CS-1 entries instead.
    #[test]
    fn purge_for_restore_carries_the_lists() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        let c = store.connection();
        let subscribe = |c: &Connection, url: &str, floor: i64| -> i64 {
            c.execute(
                "INSERT INTO subscriptions (url, name, kind, action, floor, interval_secs,
                     updated_at)
                 VALUES (?1, ?1, 0, 4, ?2, 3600, ?3)",
                params![url, floor, T],
            )
            .unwrap();
            c.last_insert_rowid()
        };
        let both = subscribe(c, "https://both.example/list", 1);
        let new = subscribe(c, "https://new.example/list", 1);
        c.execute(
            "INSERT INTO subscription_data (sub_id, pending, entries, data) VALUES (?1, 0, 1, ?2)",
            params![new, &[20u8; 20][..]],
        )
        .unwrap();
        c.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)",
            params![format!("floor.pending:list:{new}"), &[21u8; 20][..]],
        )
        .unwrap();
        c.execute(
            "INSERT INTO subscription_reads (sub_id, pending, lines, invalid, truncated)
             VALUES (?1, 0, 5, 3, 1)",
            [new],
        )
        .unwrap();
        c.execute(
            "UPDATE subscriptions SET unfinished = 1 WHERE id = ?1",
            [new],
        )
        .unwrap();
        assert_eq!((both, new), (1, 2));
        // Refreshed since the snapshot: [23] is new.
        c.execute(
            "INSERT INTO subscription_data (sub_id, pending, entries, data) VALUES (?1, 0, 2, ?2)",
            params![both, [[22u8; 20], [23; 20]].concat()],
        )
        .unwrap();

        for version in [4, 6, Plan::KNOWN_THROUGH] {
            let copy = dir.path().join(format!("lists-v{version}.tmp"));
            let conn = fixture(&copy, version);
            if version >= 6 {
                let id = subscribe(&conn, "https://both.example/list", 0);
                subscribe(&conn, "https://old.example/list", 0);
                conn.execute(
                    "INSERT INTO subscription_data (sub_id, pending, entries, data)
                     VALUES (?1, 0, 1, ?2)",
                    params![id, &[22u8; 20][..]],
                )
                .unwrap();
            }
            drop(conn);
            // Twice: again adds nothing.
            purge_for_restore(store.connection(), &copy, T + DAY).unwrap();
            purge_for_restore(store.connection(), &copy, T + DAY).unwrap();
            if version < 6 {
                assert_eq!(
                    rows(&copy, "SELECT hash, origin FROM cs_hashes ORDER BY hash"),
                    ["h20 2", "h21 2", "h22 2", "h23 2"],
                    "v{version}"
                );
                continue;
            }
            assert_eq!(
                rows(
                    &copy,
                    "SELECT id, url, floor FROM subscriptions ORDER BY id"
                ),
                [
                    "1 https://both.example/list 1",
                    "2 https://new.example/list 1",
                ],
                "v{version}"
            );
            assert_eq!(
                rows(
                    &copy,
                    "SELECT sub_id, pending, data FROM subscription_data ORDER BY sub_id"
                ),
                ["1 0 h22", "2 0 h20"],
                "v{version}"
            );
            if version >= 27 {
                let sql = "SELECT sub_id, pending, lines, invalid, truncated
                           FROM subscription_reads";
                assert_eq!(rows(&copy, sql), ["2 0 5 3 1"], "v{version}");
                let sql = "SELECT id FROM subscriptions WHERE unfinished = 1";
                assert_eq!(rows(&copy, sql), ["2"], "v{version}");
            }
            // What the store's version of the shared floor list holds and
            // the copy's doesn't waits as a pending removal: blocked.
            assert_eq!(
                rows(
                    &copy,
                    "SELECT key, value FROM settings WHERE key LIKE 'floor.%' ORDER BY key"
                ),
                [
                    "floor.lists.gen 2",
                    "floor.pending:list:1 h23",
                    "floor.pending:list:2 h21"
                ],
                "v{version}"
            );
        }
    }

    /// A list no store has floor-marked is what it is now: on or off, gone,
    /// its settings and its entries. A floor-marked one only gets stricter.
    #[test]
    fn a_rollbacks_copy_keeps_your_blocklists() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        let c = store.connection();
        let list = |c: &Connection, (id, name, floor, on, action): (i64, &str, i64, i64, i64)| {
            c.execute(
                "INSERT INTO subscriptions (id, url, name, kind, action, floor, enabled,
                     interval_secs) VALUES (?1, 'https://list.example/' || ?2, ?2, 0, ?3, ?4, ?5,
                     60)",
                params![id, name, action, floor, on],
            )
            .unwrap();
        };
        let entry = |c: &Connection, id: i64, hash: u8| {
            c.execute(
                "INSERT INTO subscription_data (sub_id, pending, entries, data)
                 VALUES (?1, 0, 1, ?2)",
                params![id, &[hash; 20][..]],
            )
            .unwrap();
        };
        for l in [
            (1, "off", 0, 0, 4),
            (2, "changed", 0, 1, 2),
            (3, "marked", 1, 0, 4),
            (4, "unmarked", 0, 0, 4),
        ] {
            list(c, l);
            entry(c, l.0, l.0 as u8);
        }
        for version in [6, 12, 26, Plan::KNOWN_THROUGH] {
            let copy = dir.path().join(format!("own-v{version}.tmp"));
            let conn = fixture(&copy, version);
            for l in [
                (1, "changed", 0, 0, 4),
                (2, "removed", 0, 1, 4),
                (3, "off", 0, 1, 4),
                (4, "marked", 0, 1, 4),
                (5, "unmarked", 1, 1, 4),
                (6, "floor", 1, 1, 4),
            ] {
                list(&conn, l);
                entry(&conn, l.0, 50 + l.0 as u8);
            }
            drop(conn);
            purge_for_restore(c, &copy, T).unwrap().unwrap();
            assert_eq!(
                rows(
                    &copy,
                    "SELECT s.id, s.name, s.floor, s.enabled, s.action, d.data
                     FROM subscriptions s JOIN subscription_data d ON d.sub_id = s.id
                     ORDER BY s.id"
                ),
                [
                    "1 changed 0 1 2 h2",
                    "3 off 0 0 4 h1",
                    "4 marked 1 1 4 h54",
                    "5 unmarked 1 1 4 h55",
                    "6 floor 1 1 4 h56",
                ],
                "v{version}"
            );
        }
    }

    fn blocklist(c: &Connection, id: i64, name: &str, floor: bool) {
        c.execute(
            "INSERT INTO subscriptions (id, url, name, kind, action, floor, interval_secs)
             VALUES (?1, 'https://list.example/' || ?2, ?2, 0, 4, ?3, 60)",
            params![id, name, floor],
        )
        .unwrap();
    }

    fn holds_in(path: &Path) -> Vec<String> {
        let mut all = rows(path, "SELECT hash, rule, 'q' FROM quarantine");
        all.extend(rows(path, "SELECT hash, rule, 't' FROM tombstones"));
        all.sort();
        all
    }

    fn tombstone(c: &Connection, hash: u8, rule: &str) {
        c.execute(
            "INSERT INTO tombstones (hash, rule, at) VALUES (?1, ?2, ?3)",
            params![&[hash; 20][..], rule, T],
        )
        .unwrap();
    }

    /// The copy's holds under a blocklist or a rule that's gone since go
    /// with it, as removing it releases them; every other hold stays.
    #[test]
    fn a_removed_lists_and_rules_holds_go_with_them() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        let c = store.connection();
        blocklist(c, 2, "kept", false);
        c.execute(
            "INSERT INTO filter_rules (id, position, query, action) VALUES (4, 1, 'x', 2)",
            [],
        )
        .unwrap();
        // Its lists 3 to 6 are gone; their ids stay taken.
        set_sequence(c, "subscriptions", 6).unwrap();
        // The store holds this one too, under the list it has no more.
        tombstone(c, 20, "L-1");
        for version in [12, 26, Plan::KNOWN_THROUGH] {
            let copy = dir.path().join(format!("gone-v{version}.tmp"));
            let conn = fixture(&copy, version);
            blocklist(&conn, 1, "removed", false);
            blocklist(&conn, 2, "kept", false);
            blocklist(&conn, 3, "marked", true);
            conn.execute_batch(
                "INSERT INTO filter_rules (id, position, query, action)
                     VALUES (3, 1, 'removed', 2), (4, 2, 'x', 2);",
            )
            .unwrap();
            for (hash, rule) in [
                (10u8, "L-1"),
                (11, "L-1+adult"),
                (12, "U-3"),
                (13, "U-3+adult"),
                (20, "L-1"),
                (21, "L-2"),
                (22, "L-3"),
                (23, "U-4"),
                (24, "CS-0a"),
                (25, "CS-0a+adult"),
                (26, "CS-1"),
                (27, "CS-4a"),
                (28, "worker-floor:1"),
                (29, "L-11"),
                (30, "U-33"),
            ] {
                if hash % 2 == 0 {
                    tombstone(&conn, hash, rule);
                } else {
                    quarantine(&conn, [hash; 20], rule, b"n", T + 20 * DAY);
                }
            }
            // Held by a removed list, and by a rule that's still there.
            quarantine(&conn, [31; 20], "L-1", b"n", T + 20 * DAY);
            tombstone(&conn, 31, "U-4");
            drop(conn);
            purge_for_restore(c, &copy, T).unwrap().unwrap();
            assert_eq!(
                holds_in(&copy),
                [
                    "h20 L-1 t",
                    "h21 L-2 q",
                    "h22 L-3 t",
                    "h23 U-4 q",
                    "h24 CS-0a t",
                    "h25 CS-0a+adult q",
                    "h26 CS-1 t",
                    "h27 CS-4a q",
                    "h28 worker-floor:1 t",
                    "h29 L-11 q",
                    "h30 U-33 t",
                    "h31 U-4 t",
                ],
                "v{version}"
            );
            let conn = Connection::open(&copy).unwrap();
            let issued = sequence(&conn, "subscriptions").unwrap();
            assert_eq!(issued, Some(6), "v{version}");
        }
    }

    /// The copy's holds under a blocklist switched off since go, as
    /// switching it off releases them. A filter rule's stay when it's
    /// switched off, and a floor-marked list's.
    #[test]
    fn a_switched_off_lists_holds_go() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        for version in [12, 26, Plan::KNOWN_THROUGH] {
            let copy = dir.path().join(format!("off-v{version}.tmp"));
            let conn = fixture(&copy, version);
            for c in [store.connection(), &conn] {
                let _ = c.execute("DELETE FROM subscriptions", []);
                let _ = c.execute("DELETE FROM filter_rules", []);
                blocklist(c, 1, "off", false);
                blocklist(c, 2, "on", false);
                blocklist(c, 3, "marked", true);
                blocklist(c, 4, "marked since", false);
                c.execute(
                    "INSERT INTO filter_rules (id, position, query, action)
                     VALUES (1, 1, 'x', 2)",
                    [],
                )
                .unwrap();
            }
            store
                .connection()
                .execute_batch(
                    "UPDATE subscriptions SET enabled = 0 WHERE id != 2;
                     UPDATE subscriptions SET floor = 1 WHERE id = 4;
                     UPDATE filter_rules SET enabled = 0;
                     INSERT OR IGNORE INTO tombstones (hash, rule, at)
                         VALUES (x'0000000000000000000000000000000000000001', 'L-1', 1);",
                )
                .unwrap();
            tombstone(&conn, 10, "L-1");
            quarantine(&conn, [11; 20], "L-1+adult", b"n", T + 20 * DAY);
            for (hash, rule) in [
                (12, "L-2"),
                (13, "L-3"),
                (14, "L-4"),
                (15, "U-1"),
                (16, "CS-4a"),
                (17, "worker-floor:1"),
            ] {
                tombstone(&conn, hash, rule);
            }
            // Held by a rule too.
            quarantine(&conn, [18; 20], "L-1", b"n", T + 20 * DAY);
            tombstone(&conn, 18, "U-1");
            drop(conn);
            purge_for_restore(store.connection(), &copy, T)
                .unwrap()
                .unwrap();
            let held: Vec<String> = rows(
                &copy,
                "SELECT hex(substr(hash, 20)), rule FROM tombstones
                 UNION ALL SELECT hex(substr(hash, 20)), rule FROM quarantine ORDER BY 1",
            );
            assert_eq!(
                held,
                [
                    "01 L-1",
                    "0C L-2",
                    "0D L-3",
                    "0E L-4",
                    "0F U-1",
                    "10 CS-4a",
                    "11 worker-floor:1",
                    "12 U-1",
                ],
                "v{version}"
            );
        }
    }

    /// The copy's holds under a pack, or a pack's rule, switched off since
    /// go, as switching it off releases them.
    #[test]
    fn a_switched_off_packs_holds_go() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        let c = store.connection();
        c.execute_batch(
            "INSERT OR REPLACE INTO pack_switches (id, enabled)
                 VALUES ('malware', 0), ('fakes', 1), ('FK-4', 0), ('CS-4a', 0);",
        )
        .unwrap();
        tombstone(c, 30, "MW-4");
        for version in [12, 26, Plan::KNOWN_THROUGH] {
            let copy = dir.path().join(format!("packs-v{version}.tmp"));
            let conn = fixture(&copy, version);
            for (hash, rule) in [
                (10, "MW-4"),
                (11, "MW-2+adult"),
                (12, "FK-4"),
                (13, "FK-1"),
                (14, "LU-1"),
                (15, "CS-4a"),
                (16, "CS-0a"),
                (17, "worker-floor:1"),
            ] {
                tombstone(&conn, hash, rule);
            }
            quarantine(&conn, [18; 20], "MW-4", b"n", T + 20 * DAY);
            tombstone(&conn, 18, "FK-1");
            drop(conn);
            purge_for_restore(c, &copy, T).unwrap().unwrap();
            assert_eq!(
                holds_in(&copy),
                [
                    "h13 FK-1 t",
                    "h14 LU-1 t",
                    "h15 CS-4a t",
                    "h16 CS-0a t",
                    "h17 worker-floor:1 t",
                    "h18 FK-1 t",
                    "h30 MW-4 t",
                ],
                "v{version}"
            );
        }
    }

    /// What a removed list held and another list still names is refused by
    /// that list's entries.
    #[test]
    fn what_another_list_names_stays_listed() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        let entries = |c: &Connection, id: i64| {
            c.execute(
                "INSERT INTO subscription_data (sub_id, pending, entries, data)
                 VALUES (?1, 0, 1, ?2)",
                params![id, &[10u8; 20][..]],
            )
            .unwrap();
        };
        blocklist(store.connection(), 2, "kept", false);
        entries(store.connection(), 2);
        let copy = dir.path().join("listed.tmp");
        let conn = fixture(&copy, Plan::KNOWN_THROUGH);
        blocklist(&conn, 1, "removed", false);
        entries(&conn, 1);
        blocklist(&conn, 2, "kept", false);
        entries(&conn, 2);
        tombstone(&conn, 10, "L-1");
        drop(conn);
        purge_for_restore(store.connection(), &copy, T)
            .unwrap()
            .unwrap();
        assert!(holds_in(&copy).is_empty());
        assert_eq!(
            rows(&copy, "SELECT sub_id, data FROM subscription_data"),
            ["2 h10"]
        );
    }

    /// A hold's mark follows it when the copy knows its list by another id,
    /// whether or not the copy holds the hash too, and never goes to the
    /// hold of the list that has the store's id there.
    #[test]
    fn a_blocklists_marks_follow_its_id() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        let mark = |c: &Connection, listed: u8| {
            c.execute_batch(&format!(
                "UPDATE tombstones SET listed = {listed}; UPDATE quarantine SET listed = {listed};"
            ))
            .unwrap();
        };
        let c = store.connection();
        blocklist(c, 1, "a", false);
        blocklist(c, 2, "b", false);
        let copy = dir.path().join("marks.tmp");
        let conn = fixture(&copy, Plan::KNOWN_THROUGH);
        blocklist(&conn, 2, "a", false);
        blocklist(&conn, 1, "b", false);
        // In both, in the store alone, and in the copy alone.
        for h in [10, 11] {
            tombstone(c, h, "L-1");
            quarantine(c, [h + 10; 20], "L-1", b"n", T + 20 * DAY);
        }
        for (h, rule) in [(10, "L-2"), (12, "L-1")] {
            tombstone(&conn, h, rule);
            quarantine(&conn, [h + 10; 20], rule, b"n", T + 20 * DAY);
        }
        mark(c, 1);
        mark(&conn, 0);
        drop(conn);
        purge_for_restore(c, &copy, T).unwrap().unwrap();
        for (table, by) in [("tombstones", 0), ("quarantine", 10)] {
            assert_eq!(
                rows(
                    &copy,
                    &format!("SELECT hash, rule, listed FROM {table} ORDER BY hash")
                ),
                [
                    format!("h{} L-2 1", 10 + by),
                    format!("h{} L-2 1", 11 + by),
                    format!("h{} L-1 0", 12 + by),
                ],
                "{table}"
            );
        }
    }

    /// An adult hold whose quarantine ended in the copy becomes a tombstone
    /// with its own mark, whatever the row it replaces had.
    #[test]
    fn an_adult_hold_ended_in_a_copy_keeps_its_mark() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        let copy = dir.path().join("ended-marks.tmp");
        let conn = fixture(&copy, Plan::KNOWN_THROUGH);
        for (h, before, now) in [(10u8, Some(0), 1), (11, Some(1), 0), (12, None, 1)] {
            if let Some(before) = before {
                conn.execute(
                    "INSERT INTO tombstones (hash, rule, at, listed) VALUES (?1, 'user', ?2, ?3)",
                    params![&[h; 20][..], T - 40 * DAY, before],
                )
                .unwrap();
            }
            conn.execute(
                "INSERT INTO quarantine (hash, rule, at, expires_at, listed)
                 VALUES (?1, 'CS-5a+adult', ?2, ?2, ?3)",
                params![&[h; 20][..], T - DAY, now],
            )
            .unwrap();
        }
        drop(conn);
        purge_for_restore(store.connection(), &copy, T).unwrap();
        assert_eq!(
            rows(
                &copy,
                "SELECT hash, rule, listed FROM tombstones ORDER BY hash"
            ),
            [
                "h10 CS-5a+adult 1",
                "h11 CS-5a+adult 0",
                "h12 CS-5a+adult 1"
            ]
        );
    }

    /// A list added since keeps its id where the copy's lists leave it
    /// free, and takes one no store has issued where they don't; its holds
    /// name it by that.
    #[test]
    fn a_blocklists_holds_follow_its_id() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        let c = store.connection();
        for (id, name) in [(1, "a"), (2, "new"), (5, "free")] {
            blocklist(c, id, name, false);
        }
        set_sequence(c, "subscriptions", 7).unwrap();
        for (hash, rule) in [(11, "L-1"), (12, "L-2"), (15, "L-5"), (16, "L-6")] {
            tombstone(c, hash, rule);
            let adult = format!("{rule}+adult");
            quarantine(c, [hash + 10; 20], &adult, b"n", T + 20 * DAY);
        }
        for (version, own) in [(12, 3), (26, 9), (Plan::KNOWN_THROUGH, 9)] {
            let copy = dir.path().join(format!("ids-v{version}.tmp"));
            let conn = fixture(&copy, version);
            blocklist(&conn, 2, "a", false);
            set_sequence(&conn, "subscriptions", own).unwrap();
            tombstone(&conn, 40, "L-2");
            drop(conn);
            purge_for_restore(c, &copy, T).unwrap().unwrap();
            let new = own.max(7) + 1;
            assert_eq!(
                rows(&copy, "SELECT name, id FROM subscriptions ORDER BY id"),
                ["a 2".to_owned(), "free 5".into(), format!("new {new}")],
                "v{version}"
            );
            let mut want = vec!["h40 L-2 t".to_owned()];
            for (hash, id) in [(11, 2), (12, new), (15, 5), (16, 6)] {
                want.push(format!("h{hash} L-{id} t"));
                want.push(format!("h{} L-{id}+adult q", hash + 10));
            }
            want.sort();
            assert_eq!(holds_in(&copy), want, "v{version}");
            // The next list takes none of theirs.
            let conn = Connection::open(&copy).unwrap();
            let issued = sequence(&conn, "subscriptions").unwrap();
            assert_eq!(issued, Some(new), "v{version}");
        }
    }

    /// A list that's floor-marked now and was one of IP ranges in the copy
    /// is the one it is now, its entries included. A gate's window follows
    /// where both stores keep one.
    #[test]
    fn a_floor_marked_list_is_of_the_kind_it_is_now() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        let c = store.connection();
        blocklist(c, 1, "a", true);
        c.execute_batch(
            "INSERT INTO subscription_data (sub_id, pending, entries, data)
                 VALUES (1, 0, 1, x'0A0A0A0A0A0A0A0A0A0A0A0A0A0A0A0A0A0A0A0A');
             UPDATE subscriptions SET format = 'text', gate = x'07';",
        )
        .unwrap();
        for version in [12, 26, Plan::KNOWN_THROUGH] {
            let copy = dir.path().join(format!("kind-v{version}.tmp"));
            let conn = fixture(&copy, version);
            blocklist(&conn, 1, "a", false);
            conn.execute_batch(
                "UPDATE subscriptions SET kind = 1, action = 0, format = 'p2p';
                 INSERT INTO subscription_data (sub_id, pending, entries, data)
                     VALUES (1, 0, 1, x'01');",
            )
            .unwrap();
            drop(conn);
            purge_for_restore(c, &copy, T).unwrap().unwrap();
            let gate = if version >= 22 { "gate" } else { "x'07'" };
            assert_eq!(
                rows(
                    &copy,
                    &format!(
                        "SELECT s.id, kind, action, floor, format, hex({gate}), d.data
                         FROM subscriptions s JOIN subscription_data d ON d.sub_id = s.id"
                    )
                ),
                ["1 0 4 1 text 07 h10"],
                "v{version}"
            );
        }
    }

    /// A store that has judged what it stores.
    fn judged(c: &Connection) {
        c.execute(
            "INSERT INTO settings (key, value) VALUES (?1, 1)",
            [crate::CORE_JUDGED_KEY],
        )
        .unwrap();
    }

    /// Adds list `id`, called `name`, with `listed`.
    fn listing(c: &Connection, id: i64, name: &str, floor: bool, listed: &[u8]) {
        blocklist(c, id, name, floor);
        let data: Vec<u8> = listed.iter().flat_map(|h| [*h; 20]).collect();
        c.execute(
            "INSERT INTO subscription_data (sub_id, pending, entries, data)
             VALUES (?1, 0, 1, ?2)",
            params![id, data],
        )
        .unwrap();
    }

    /// An older copy keeps a torrent an exception lets past every list that
    /// has it, and one the store has judged and keeps; not one another list
    /// still holds, or that waits to be judged.
    #[test]
    fn an_excepted_torrent_stays_in_an_older_copy() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        let c = store.connection();
        judged(c);
        listing(c, 1, "a", false, &[1, 2, 3, 4, 5]);
        listing(c, 2, "b", false, &[2]);
        c.execute(
            "INSERT INTO filter_exceptions (rule, kind, value) VALUES ('L-1', 0, ?1)",
            [[[1u8; 20], [2; 20]].concat()],
        )
        .unwrap();
        insert_torrent(c, 4, [4; 20], "judged");
        insert_torrent(c, 5, [5; 20], "waiting");
        c.execute(
            "UPDATE torrents SET flags = ?1 WHERE id = 5",
            [crate::flags::LIST_PENDING],
        )
        .unwrap();
        let copy = dir.path().join("excepted.tmp");
        let conn = fixture(&copy, 12);
        for n in 1..=6u8 {
            insert_torrent(&conn, n.into(), [n; 20], "x");
        }
        drop(conn);
        purge_for_restore(c, &copy, T).unwrap().unwrap();
        assert_eq!(
            rows(&copy, "SELECT id FROM torrents ORDER BY id"),
            ["1", "4", "6"]
        );
        assert_eq!(holds_in(&copy), ["h2 L-2 t", "h3 L-1 t", "h5 L-1 t"]);
    }

    /// An older copy keeps a listed torrent for the store's sake only once
    /// the store has judged what it stores.
    #[test]
    fn an_older_copy_goes_by_a_store_that_has_judged() {
        let dir = tempfile::tempdir().unwrap();
        let none: &[&str] = &[];
        for (n, version, settings, stays) in [
            (1, Plan::KNOWN_THROUGH, &[crate::CORE_JUDGED_KEY][..], true),
            (2, Plan::KNOWN_THROUGH, none, false),
            (
                3,
                Plan::KNOWN_THROUGH,
                &[crate::CORE_JUDGED_KEY, crate::CORE_PASS_KEY],
                false,
            ),
            (
                4,
                Plan::KNOWN_THROUGH,
                &[crate::CORE_JUDGED_KEY, crate::CORE_GATE_KEY],
                false,
            ),
            // These versions put nothing aside.
            (5, 12, &[crate::CORE_JUDGED_KEY], false),
            (6, 17, &[crate::CORE_JUDGED_KEY], false),
        ] {
            let c = fixture(&dir.path().join(format!("live-{n}.db")), version);
            for key in settings {
                c.execute("INSERT INTO settings (key, value) VALUES (?1, 1)", [key])
                    .unwrap();
            }
            listing(&c, 1, "a", false, &[4]);
            insert_torrent(&c, 4, [4; 20], "x");
            let copy = dir.path().join(format!("copy-{n}.tmp"));
            let conn = fixture(&copy, 12);
            insert_torrent(&conn, 4, [4; 20], "x");
            drop(conn);
            purge_for_restore(&c, &copy, T).unwrap().unwrap();
            let want: &[&str] = if stays { &[] } else { &["h4 L-1 t"] };
            assert_eq!(holds_in(&copy), want, "{n}");
            let left = rows(&copy, "SELECT id FROM torrents");
            assert_eq!(left.is_empty(), !stays, "{n}");
        }
    }

    /// What a floor-marked list holds in an older copy goes: under no other
    /// list, with an exception, kept by the store, or waiting to leave the
    /// list.
    #[test]
    fn an_older_copy_keeps_nothing_a_floor_marked_list_holds() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        let c = store.connection();
        judged(c);
        listing(c, 1, "marked", true, &[]);
        listing(c, 2, "b", false, &[2, 3, 6]);
        // Switched off in both stores, a marked list holds nothing.
        let off = |c: &Connection| {
            listing(c, 3, "off", true, &[5]);
            c.execute("UPDATE subscriptions SET enabled = 0 WHERE id = 3", [])
                .unwrap();
        };
        off(c);
        c.execute(
            "INSERT INTO filter_exceptions (rule, kind, value)
             VALUES ('L-1', 0, ?1), ('L-2', 0, ?1)",
            [[[2u8; 20], [6; 20]].concat()],
        )
        .unwrap();
        for n in 1..=5u8 {
            insert_torrent(c, n.into(), [n; 20], "x");
        }
        let copy = dir.path().join("marked.tmp");
        let conn = fixture(&copy, 12);
        listing(&conn, 1, "marked", true, &[1, 2, 3]);
        off(&conn);
        crate::floor::note_list_version(&conn, 1, Some(&[4; 20]), &[]).unwrap();
        for n in 1..=6u8 {
            insert_torrent(&conn, n.into(), [n; 20], "x");
        }
        drop(conn);
        purge_for_restore(c, &copy, T).unwrap().unwrap();
        assert_eq!(
            rows(&copy, "SELECT id FROM torrents ORDER BY id"),
            ["5", "6"]
        );
        assert_eq!(
            holds_in(&copy),
            ["h1 L-1 t", "h2 L-1 t", "h3 L-1 t", "h4 L-1 t"]
        );
    }

    /// An alert added since under an id the copy gives another one leaves
    /// that one as it is.
    #[test]
    fn an_alert_with_anothers_id_is_left_alone() {
        let alert = |c: &Connection, name: &str, added: i64| {
            c.execute(
                "INSERT INTO saved_searches (id, name, query, ast, alert, rss, channels, paused,
                     watermark, created_at, updated_at)
                 VALUES (1, ?1, ?1, json_quote(?1), 1, 1, 1, 0, 5, ?2, ?2)",
                params![name, added],
            )
            .unwrap();
        };
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        alert(store.connection(), "second", 20);
        for version in [12, Plan::KNOWN_THROUGH] {
            let copy = dir.path().join(format!("reused-v{version}.tmp"));
            let conn = fixture(&copy, version);
            alert(&conn, "first", 10);
            drop(conn);
            purge_for_restore(store.connection(), &copy, T)
                .unwrap()
                .unwrap();
            assert_eq!(
                rows(&copy, "SELECT name, query, created_at FROM saved_searches"),
                ["first first 10"],
                "v{version}"
            );
        }
    }

    /// An alert both stores hold has the settings it has now: paused, its
    /// feed and channels, and what it looks for. One added since goes, and
    /// one deleted since stays deleted.
    #[test]
    fn an_alert_keeps_the_settings_it_has_now() {
        let alert = |c: &Connection, id: i64, name: &str, (rss, channels, paused)| {
            c.execute(
                "INSERT INTO saved_searches (id, name, query, ast, alert, rss, channels, paused,
                     watermark, created_at, updated_at)
                 VALUES (?1, ?2, ?2, json_quote(?2), 1, ?3, ?4, ?5, 5, 1, ?1)",
                params![id, name, rss, channels, paused],
            )
            .unwrap();
        };
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        let c = store.connection();
        alert(c, 1, "now", (0, 2, 1));
        alert(c, 2, "resumed", (1, 3, 0));
        alert(c, 4, "new", (1, 1, 0));
        for version in [10, 12, 26, Plan::KNOWN_THROUGH] {
            let copy = dir.path().join(format!("alerts-v{version}.tmp"));
            let conn = fixture(&copy, version);
            alert(&conn, 1, "then", (1, 7, 0));
            alert(&conn, 2, "resumed", (1, 3, 1));
            alert(&conn, 3, "deleted", (1, 1, 0));
            insert_torrent(&conn, 8, [8; 20], "x");
            drop(conn);
            for _ in 0..2 {
                purge_for_restore(c, &copy, T).unwrap().unwrap();
                assert_eq!(
                    rows(
                        &copy,
                        "SELECT id, name, query, ast, rss, channels, paused, watermark
                         FROM saved_searches ORDER BY id"
                    ),
                    [
                        "1 now now \"now\" 0 2 1 5",
                        "2 resumed resumed \"resumed\" 1 3 0 8",
                    ],
                    "v{version}"
                );
            }
        }
    }

    /// A copy from before v0.6.0 takes a query that version reads; for a
    /// newer one the alert keeps the copy's, and is paused.
    #[test]
    fn an_alerts_query_is_one_the_copys_version_reads() {
        const THEN: &str = r#"{"op":"all"}"#;
        let alert = |c: &Connection, id: usize, ast: &str| {
            c.execute(
                "INSERT INTO saved_searches (id, name, query, ast, alert, rss, watermark,
                     created_at, updated_at) VALUES (?1, 'n', ?2, ?2, 1, 1, 0, 1, 1)",
                params![id as i64, ast],
            )
            .unwrap();
        };
        let known = [
            r#"{"op":"and","of":[{"op":"word","field":"any","word":"sig"},{"op":"tag","key":"res","any":["imdb"]}]}"#,
            r#"{"op":"not","of":{"op":"file","of":{"op":"ext","any":["key"]}}}"#,
        ];
        let newer = [
            r#"{"op":"verified","any":["yes"]}"#,
            r#"{"op":"not","of":{"op":"tag","key":"imdb","any":["1"]}}"#,
            r#"{"op":"or","of":[{"op":"all"},{"op":"regex","pattern":"x"}]}"#,
        ];
        let dir = tempfile::tempdir().unwrap();
        let (store, _db) = live(dir.path());
        for (i, ast) in known.iter().chain(&newer).enumerate() {
            alert(store.connection(), i, ast);
        }
        for version in [12, 26, Plan::KNOWN_THROUGH] {
            let copy = dir.path().join(format!("queries-v{version}.tmp"));
            let conn = fixture(&copy, version);
            for i in 0..known.len() + newer.len() {
                alert(&conn, i, THEN);
            }
            drop(conn);
            purge_for_restore(store.connection(), &copy, T)
                .unwrap()
                .unwrap();
            let kept = |a: &&str| format!("{a} {a} 0");
            let mut want: Vec<String> = known.iter().map(kept).collect();
            if version < 26 {
                want.extend(newer.iter().map(|_| format!("{THEN} {THEN} 1")));
            } else {
                want.extend(newer.iter().map(kept));
            }
            let sql = "SELECT query, ast, paused FROM saved_searches ORDER BY id";
            assert_eq!(rows(&copy, sql), want, "v{version}");
        }
    }

    /// The tick deletes what an interrupted rollback left.
    #[test]
    fn the_tick_deletes_an_interrupted_rollbacks_copy() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _db) = live(dir.path());
        let stage = dir.path().join("lodestar.rollback-20261030-120000.tmp");
        std::fs::write(&stage, b"copy").unwrap();
        store.purge_snapshots(T, 0);
        assert!(!stage.exists());
    }

    /// A new migration must decide what its schema means for the purge.
    #[test]
    fn every_known_schema_has_a_plan() {
        let latest = MIGRATIONS.last().unwrap().0;
        assert_eq!(
            Plan::KNOWN_THROUGH,
            latest,
            "a migration was added: say in Plan::for_version how to purge its schema"
        );
        for v in 1..=latest {
            let plan = Plan::for_version(v).unwrap();
            assert!(plan.torrents);
            assert_eq!(plan.filter, v >= 4, "v{v}");
            assert_eq!(plan.query_log, v >= 10, "v{v}");
            assert_eq!(plan.user_data, v >= 10, "v{v}");
            assert_eq!(plan.candidates, v >= 13, "v{v}");
            assert_eq!(plan.unverified, v >= 14, "v{v}");
        }
        assert_eq!(Plan::for_version(0), None);
        assert_eq!(Plan::for_version(latest + 1), None);
    }

    #[test]
    fn deletion_evidence_survives_expiry_release_restart_and_failed_snapshot() {
        for release in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (mut store, db) = live(dir.path());
            let hash = [41; 20];
            insert_torrent(store.connection(), 1, hash, "purged ordinary quarantine");
            insert_torrent(store.connection(), 2, [42; 20], "keep this torrent");
            let snap = take(&store, &db, 12, T);
            quarantine(store.connection(), hash, "U-1", b"sealed", T + 30 * DAY);
            store.delete_torrents(&[hash]).unwrap();
            stamp(&store, T + 30 * DAY);
            if release {
                store.release(&hash).unwrap();
            }
            store.purge_filter(T + 31 * DAY, 0).unwrap();
            assert!(store.quarantined(10).unwrap().is_empty());

            // A failed pass must not acknowledge the durable evidence.
            let locked = Connection::open(&snap).unwrap();
            locked.execute_batch("BEGIN EXCLUSIVE").unwrap();
            assert!(!store.purge_snapshots(T + 31 * DAY, 0).warnings.is_empty());
            locked.execute_batch("ROLLBACK").unwrap();
            drop(locked);
            drop(store);
            let mut store = Store::open(&db, StoreConfig::default()).unwrap();
            let report = store.purge_snapshots(T + 32 * DAY, 0);
            assert!(report.warnings.is_empty(), "{:?}", report.warnings);
            assert_eq!(report.torrents, 1);
            assert!(!contains(&snap, b"purged ordinary quarantine"));
            assert!(contains(&snap, b"keep this torrent"));
            assert_eq!(journal(&store), []);
            quick_check(&snap);
        }
    }

    #[test]
    fn journal_matches_hashes_across_different_snapshot_ids_and_old_schemas() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let hash = [51; 20];
        insert_torrent(store.connection(), 7, hash, "live copy");
        let snap = crate::schema::snapshot_path(&db, 2);
        let conn = fixture(&snap, 1);
        insert_torrent(&conn, 99, hash, "older copy");
        insert_torrent(&conn, 7, [52; 20], "different history");
        drop(conn);
        set_modified(&snap, T).unwrap();
        store.delete_torrents(&[hash]).unwrap();
        stamp(&store, T + DAY / 2);
        let report = store.purge_snapshots(T + DAY, 0);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert_eq!(report.torrents, 1);
        assert!(!contains(&snap, b"older copy"));
        assert!(contains(&snap, b"different history"));
    }

    #[test]
    fn rolled_back_delete_does_not_create_snapshot_obligation() {
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = live(dir.path());
        insert_torrent(store.connection(), 1, [61; 20], "retained");
        store
            .connection()
            .execute_batch("BEGIN; DELETE FROM torrents; ROLLBACK;")
            .unwrap();
        assert_eq!(journal(&store), []);
    }

    fn set_v2(conn: &Connection, id: i64, v2: [u8; 32]) {
        conn.execute(
            "UPDATE torrents SET info_hash_v2 = ?2 WHERE id = ?1",
            params![id, &v2[..]],
        )
        .unwrap();
    }

    /// V12's backfill: the holds of a V11 store go in at their own time
    /// (the later of a hash's two), except a hash that's live again,
    /// by its v1 hash or its truncated v2 one.
    #[test]
    fn migrating_v11_journals_holds_at_their_time_except_live_hashes() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let conn = fixture(&db, 11);
        let tomb = |h: u8, at: i64| {
            conn.execute(
                "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'FK-4', ?2)",
                params![&[h; 20][..], at],
            )
            .unwrap();
        };
        quarantine(&conn, [1; 20], "CS-3", b"s", 100 + 30 * DAY);
        tomb(2, 200);
        quarantine(&conn, [3; 20], "CS-3+adult", b"s", 300 + 30 * DAY);
        tomb(3, 400);
        quarantine(&conn, [4; 20], "CS-3", b"s", 500 + 30 * DAY);
        insert_torrent(&conn, 1, [4; 20], "live by v1");
        tomb(5, 600);
        insert_torrent(&conn, 2, [6; 20], "live by v2");
        let mut v2 = [5; 32];
        v2[20..].fill(9);
        set_v2(&conn, 2, v2);
        drop(conn);

        let store = Store::open(&db, StoreConfig::default()).unwrap();
        assert_eq!(
            journal(&store),
            [([1; 20], 100), ([2; 20], 200), ([3; 20], 400)]
        );
    }

    /// A store at V12's pre-release shape (builds from `a7c6d5c8` until
    /// `at` was added: no time column, a trigger that wrote none) is
    /// repaired when opened: rows dated now, live hashes dropped, the
    /// trigger replaced, and the purge runs. Opening again changes nothing.
    #[test]
    fn opening_a_pre_release_v12_store_repairs_its_journal() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let conn = fixture(&db, 11);
        conn.execute_batch(
            "CREATE TABLE snapshot_deletions (
                 hash BLOB PRIMARY KEY CHECK (length(hash) = 20)
             ) STRICT, WITHOUT ROWID;
             CREATE TRIGGER snapshot_torrent_deleted AFTER DELETE ON torrents BEGIN
                 INSERT OR IGNORE INTO snapshot_deletions (hash) VALUES (old.info_hash);
                 INSERT OR IGNORE INTO snapshot_deletions (hash)
                     SELECT substr(old.info_hash_v2, 1, 20) WHERE old.info_hash_v2 IS NOT NULL;
             END;
             INSERT INTO schema_migrations (version, applied_at) VALUES (12, 0);",
        )
        .unwrap();
        insert_torrent(&conn, 1, [81; 20], "live again");
        insert_torrent(&conn, 2, [82; 20], "deleted-marker-0c5f");
        conn.execute("DELETE FROM torrents WHERE id = 2", [])
            .unwrap();
        conn.execute(
            "INSERT INTO snapshot_deletions (hash) VALUES (?1)",
            [&[81u8; 20][..]],
        )
        .unwrap();
        drop(conn);

        let before = db_clock();
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        let after = db_clock();
        let rows = journal(&store);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].0, [82; 20]);
        assert!((before..=after).contains(&rows[0].1), "{rows:?}");
        let trigger = |conn: &Connection| -> String {
            conn.query_row(
                "SELECT sql FROM sqlite_schema WHERE name = 'snapshot_torrent_deleted'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        let fresh = Store::open_in_memory(StoreConfig::default()).unwrap();
        assert_eq!(trigger(store.connection()), trigger(fresh.connection()));
        store.delete_torrents(&[[81; 20]]).unwrap();
        let rows = journal(&store);
        assert_eq!(rows[0].0, [81; 20]);
        // Read back, not taken from `after`: the second can tick in between.
        let deleted = rows[0].1;
        assert!((before..=db_clock()).contains(&deleted), "{rows:?}");

        // The purge reads the column; a snapshot from before the deletion
        // loses the torrent. So does V13's pre-migration snapshot, taken
        // on open while `[81; 20]` was still stored.
        let snap = crate::schema::snapshot_path(&db, 12);
        let conn = fixture(&snap, 11);
        insert_torrent(&conn, 2, [82; 20], "deleted-marker-0c5f");
        drop(conn);
        set_modified(&snap, before - DAY).unwrap();
        // Past the margin rows recorded during a pass wait out.
        let r = store.purge_snapshots(deleted + RECHECK_MARGIN + 1, 0);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(r.torrents, 2);
        assert!(!contains(&snap, b"deleted-marker-0c5f"));
        journal_row(&store, [83; 20], 7);
        drop(store);
        let store = Store::open(&db, StoreConfig::default()).unwrap();
        assert_eq!(journal(&store), [([83; 20], 7)], "repaired once");
    }

    /// The trigger journals a hybrid's v1 hash and its truncated v2 one,
    /// at the time of the delete; deleting a hash again moves it forward.
    #[test]
    fn a_hybrid_delete_journals_both_hashes_and_a_repeat_moves_the_time() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _) = live(dir.path());
        let v1 = [21; 20];
        let mut v2 = [22; 32];
        v2[20..].fill(23);
        insert_torrent(store.connection(), 1, v1, "hybrid");
        set_v2(store.connection(), 1, v2);
        let before = db_clock();
        store.delete_torrents(&[v1]).unwrap();
        let after = db_clock();
        let rows = journal(&store);
        assert_eq!(
            rows.iter().map(|(h, _)| *h).collect::<Vec<_>>(),
            [v1, [22; 20]]
        );
        for (_, at) in &rows {
            assert!(
                (before..=after).contains(at),
                "{at} not in {before}..={after}"
            );
        }

        stamp(&store, 5);
        insert_torrent(store.connection(), 2, v1, "fetched again");
        store.delete_torrents(&[v1]).unwrap();
        let rows = journal(&store);
        assert!(rows[0].1 >= before, "{rows:?}");
        assert_eq!(rows[1], ([22; 20], 5), "untouched");
    }

    /// With no snapshot left, the journal goes, unless an expired one
    /// couldn't be deleted in full: then it stays for the next pass.
    #[test]
    fn with_no_snapshots_left_the_journal_clears_only_after_a_clean_pass() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        journal_row(&store, [31; 20], T);
        let r = store.purge_snapshots(T + DAY, 0);
        assert_eq!(r, PurgeReport::default());
        assert_eq!(journal(&store), []);

        journal_row(&store, [32; 20], T);
        let snap = take(&store, &db, 10, T);
        std::fs::create_dir(side(&snap, "-journal")).unwrap();
        let r = store.purge_snapshots(T + RETAIN_SECS, 0);
        assert_eq!(paths(&r.expired), vec![snap.clone()]);
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert_eq!(journal(&store), [([32; 20], T)], "a failed unlink keeps it");

        std::fs::remove_dir(side(&snap, "-journal")).unwrap();
        let r = store.purge_snapshots(T + RETAIN_SECS + 1, 0);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(journal(&store), []);
    }

    /// A snapshot of a schema this build can't purge doesn't hold the
    /// journal back, and gets no mark: it's looked at afresh each pass.
    #[test]
    fn an_unknown_schema_neither_holds_the_journal_nor_takes_a_mark() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let hash = [41; 20];
        insert_torrent(store.connection(), 1, hash, "deleted-marker-3b1e");
        let known = take(&store, &db, 12, T);
        let unknown = crate::schema::snapshot_path(&db, 100);
        let conn = fixture(&unknown, 11);
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (99, 0)",
            [],
        )
        .unwrap();
        insert_torrent(&conn, 1, hash, "deleted-marker-3b1e");
        drop(conn);
        set_modified(&unknown, T).unwrap();
        store.delete_torrents(&[hash]).unwrap();
        stamp(&store, T + DAY);

        let r = store.purge_snapshots(T + 2 * DAY, 0);
        assert_eq!(r.torrents, 1);
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert!(r.warnings[0].contains("schema v99"), "{:?}", r.warnings);
        assert!(!contains(&known, b"deleted-marker-3b1e"));
        assert!(contains(&unknown, b"deleted-marker-3b1e"));
        assert_eq!(journal(&store), []);
        assert!(store.snapshot_marks.0.contains_key(&known));
        assert!(!store.snapshot_marks.0.contains_key(&unknown));
    }

    /// A row is looked up only in snapshots taken up to a day after it:
    /// a hash deleted and fetched again stays in snapshots taken since.
    /// A snapshot dated ahead of the clock is redated to now and matched
    /// against every row, then expires 90 days after it was first seen.
    #[test]
    fn a_deletion_matches_only_snapshots_taken_up_to_a_day_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let hash = [51; 20];
        insert_torrent(store.connection(), 1, hash, "refetched-marker-6d02");
        let before = take(&store, &db, 10, T);
        let edge = take(&store, &db, 10, T + 5 * DAY);
        let after = take(&store, &db, 10, T + 5 * DAY + 1);
        let ahead = take(&store, &db, 10, T + 50 * DAY);
        // Deleted at T + 4 days, then fetched again (live, not in the
        // journal's way).
        store.delete_torrents(&[hash]).unwrap();
        stamp(&store, T + 4 * DAY);
        insert_torrent(store.connection(), 2, hash, "refetched-marker-6d02");

        let r = store.purge_snapshots(T + 6 * DAY, 0);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(r.purged, vec![before.clone(), edge.clone(), ahead.clone()]);
        for p in [&before, &edge, &ahead] {
            assert!(!contains(p, b"refetched-marker-6d02"), "{}", p.display());
        }
        assert!(contains(&after, b"refetched-marker-6d02"));
        assert_eq!(modified(&ahead), Some(T + 6 * DAY));
        let r = store.purge_snapshots(T + 6 * DAY + RETAIN_SECS, 0);
        assert_eq!(paths(&r.expired), vec![before, edge, after, ahead]);
    }

    /// Rows past the window go on every pass, even one that keeps the
    /// rest because a snapshot couldn't be purged.
    #[test]
    fn rows_older_than_the_window_go_on_every_pass() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let snap = take(&store, &db, 10, T);
        let now = T + DAY;
        journal_row(&store, [61; 20], now - JOURNAL_SECS - 1);
        journal_row(&store, [62; 20], now - JOURNAL_SECS);
        journal_row(&store, [63; 20], T);
        let locked = Connection::open(&snap).unwrap();
        locked.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let r = store.purge_snapshots(now, 0);
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert_eq!(
            journal(&store),
            [([62; 20], now - JOURNAL_SECS), ([63; 20], T)]
        );
        locked.execute_batch("ROLLBACK").unwrap();
    }

    /// A snapshot whose time can't be read (here, before 1970) can't be
    /// shown to be inside the window: it's deleted, with a warning, and
    /// doesn't hold the journal back.
    #[test]
    fn a_snapshot_with_an_unreadable_time_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let snap = take(&store, &db, 10, T);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&snap)
            .unwrap()
            .set_modified(UNIX_EPOCH - Duration::from_secs(86_400))
            .unwrap();
        assert_eq!(list(&db).unwrap()[0].taken_at, None);
        journal_row(&store, [71; 20], T);
        let r = store.purge_snapshots(T + DAY, 0);
        assert_eq!(paths(&r.expired), vec![snap.clone()]);
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert!(r.warnings[0].contains("no readable modification time"));
        assert!(!snap.exists());
        assert_eq!(journal(&store), []);
    }

    /// A snapshot whose time is unknown and whose file can't be looked at
    /// (an error other than "not found") is left as it was, with a
    /// warning, and holds back the journal rows it may still hold; a
    /// later pass that can read it purges it and acknowledges them.
    ///
    /// CI runs as root on Linux, so permissions can't make the call fail,
    /// and a symlink (a loop, say) isn't a snapshot to `list`, so it never
    /// reaches the call. The failure is a path past the system's limit
    /// instead: `list` reads the folder and sees a regular file, but
    /// `metadata` on the full path fails with ENAMETOOLONG. No symlink is
    /// crossed on the way (macOS limits a symlink's target plus the rest
    /// of the path too), so the snapshot's folder is built short and
    /// moved into place by renaming it. SQLite can't open a path that
    /// long, so the store is opened in a short folder, and only the first
    /// pass looks for its snapshots in the long one (`purge_snapshots`
    /// uses `path` for nothing else); the fix moves the snapshot, under
    /// the same name, beside the store. Linux and macOS only: Windows'
    /// long-path support reads the file.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_snapshot_that_cannot_be_looked_at_holds_the_journal() {
        // The longest path the system takes, without the terminating NUL.
        const MAX: usize = if cfg!(target_os = "macos") {
            1023
        } else {
            4095
        };
        const NAME: &str = "lodestar.pre-v10.db";
        let dir = tempfile::tempdir().unwrap();
        // macOS's temporary folder is under /var, a symlink.
        let base = dir.path().canonicalize().unwrap();
        let (mut store, live_db) = live(&base);
        // A folder whose own path fits, but not with the snapshot's name.
        let target = MAX - 2;
        let mut deep = base.join("far");
        while deep.as_os_str().len() < target - 2 {
            // Each part adds its length and a separator; the last fills
            // the rest exactly.
            let rest = target - 2 - deep.as_os_str().len();
            deep.push("d".repeat(if rest > 250 { 150 } else { rest - 1 }));
        }
        std::fs::create_dir_all(&deep).unwrap();
        let far = deep.join("s");
        assert_eq!(far.as_os_str().len(), target);
        assert!(far.join(NAME).as_os_str().len() > MAX);
        let near = base.join("s");
        std::fs::create_dir(&near).unwrap();

        let hash = [81; 20];
        insert_torrent(store.connection(), 1, hash, "unreadable-marker-9c4f");
        let snap = take(&store, &live_db, 10, T);
        assert_eq!(snap, base.join(NAME));
        std::fs::rename(&snap, near.join(NAME)).unwrap();
        std::fs::rename(&near, &far).unwrap();
        store.delete_torrents(&[hash]).unwrap();
        stamp(&store, T + DAY / 2);
        let held = journal(&store);
        assert_eq!(held.len(), 1);

        store.path = Some(far.join("lodestar.db"));
        let snaps = list(&far.join("lodestar.db")).unwrap();
        assert_eq!(paths(&snaps), vec![far.join(NAME)]);
        assert_eq!(snaps[0].taken_at, None);
        let report = store.purge_snapshots(T + DAY, 0);
        // The snapshot, and the backup folder beside it, can't be looked at.
        assert_eq!(report.warnings.len(), 2, "{:?}", report.warnings);
        let unlisted = format!(
            "listing the backups in {} failed: ",
            backups::folder(&far.join("lodestar.db")).display()
        );
        assert!(
            report.warnings[0].starts_with(&unlisted),
            "{:?}",
            report.warnings
        );
        let failed = format!("reading the snapshot {} failed: ", far.join(NAME).display());
        assert!(
            report.warnings[1].starts_with(&failed),
            "{:?}",
            report.warnings
        );
        assert!(
            report.expired.is_empty() && report.purged.is_empty(),
            "{report:?}"
        );
        assert_eq!(journal(&store), held, "not acknowledged");

        std::fs::rename(&far, &near).unwrap();
        assert!(contains(&near.join(NAME), b"unreadable-marker-9c4f"));
        std::fs::rename(near.join(NAME), &snap).unwrap();
        store.path = Some(live_db);
        let report = store.purge_snapshots(T + 2 * DAY, 0);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert_eq!(report.purged, vec![snap.clone()]);
        assert_eq!(report.torrents, 1);
        assert!(!contains(&snap, b"unreadable-marker-9c4f"));
        assert_eq!(journal(&store), []);
    }

    /// The brief's first test: a sealed name in a snapshot taken before
    /// its quarantine expired is gone from the snapshot's bytes once the
    /// purge runs. So is a torrent deleted since, and a sealed name the
    /// live store released.
    #[test]
    fn a_snapshot_loses_what_the_live_store_purged() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let expiring = b"sealed-snapshot-marker-5e1a";
        let released = b"released-snapshot-marker-77c0";
        let deleted = "deleted-torrent-snapshot-marker-90b3";
        let kept = "kept-torrent-snapshot-marker-1f2d";
        quarantine(store.connection(), [1; 20], "CS-3", expiring, T + 10 * DAY);
        quarantine(store.connection(), [2; 20], "CS-3", released, T + 20 * DAY);
        insert_torrent(store.connection(), 1, [3; 20], deleted);
        insert_torrent(store.connection(), 2, [4; 20], kept);
        let snap = take(&store, &db, 10, T);
        assert!(contains(&snap, expiring) && contains(&snap, deleted.as_bytes()));

        // After the snapshot: one torrent reported and deleted, one hold
        // released.
        store.add_cs_hashes(&[[3; 20]], 1, T + DAY).unwrap();
        store.delete_torrents(&[[3; 20]]).unwrap();
        store.release(&[2; 20]).unwrap();
        // Before expiry: the deleted torrent and the released name go.
        let r = store.purge_snapshots(T + 2 * DAY, 0);
        assert_eq!(r.warnings, Vec::<String>::new());
        assert_eq!((r.torrents, r.quarantine), (1, 1));
        assert_eq!(r.purged, vec![snap.clone()]);
        assert!(!contains(&snap, deleted.as_bytes()));
        assert!(!contains(&snap, released));
        assert!(contains(&snap, expiring), "not expired yet");
        assert!(contains(&snap, kept.as_bytes()));

        // Past expiry, on the same tick as the live purge.
        let now = T + 11 * DAY;
        store.purge_filter(now, 0).unwrap();
        let r = store.purge_snapshots(now, 0);
        assert_eq!(r.warnings, Vec::<String>::new());
        assert_eq!(r.quarantine, 1);
        assert!(!contains(&snap, expiring));
        assert!(contains(&snap, kept.as_bytes()));
        for suffix in ["-wal", "-shm", "-journal"] {
            assert!(!side(&snap, suffix).exists(), "{suffix} left behind");
        }
        quick_check(&snap);
        let conn = Connection::open(&snap).unwrap();
        let mode: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            mode, "delete",
            "a single file again, as VACUUM INTO wrote it"
        );
        let files: i64 = conn
            .query_row("SELECT count(*) FROM torrent_files", [], |r| r.get(0))
            .unwrap();
        assert_eq!(files, 1, "child rows cascade");
        drop(conn);
        assert_eq!(modified(&snap), Some(T), "the time it was taken is kept");

        // Nothing left to do: the file isn't written.
        let before = std::fs::read(&snap).unwrap();
        let r = store.purge_snapshots(now + 1, 0);
        assert_eq!(r, PurgeReport::default());
        assert_eq!(std::fs::read(&snap).unwrap(), before);
    }

    /// A kept hold the live store released loses its sealed name from a
    /// snapshot, however long past its expiry, and one still held keeps
    /// its row.
    #[test]
    fn a_snapshot_loses_a_released_kept_holds_name() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let [kept] = crate::filter::KEPT_RULES;
        let released = b"kept-released-snapshot-marker-3a9d";
        let held = b"kept-held-snapshot-marker-c41e";
        quarantine(store.connection(), [1; 20], kept, released, T + DAY);
        quarantine(store.connection(), [2; 20], kept, held, T + DAY);
        let snap = take(&store, &db, 10, T);
        assert!(contains(&snap, released) && contains(&snap, held));
        store.release(&[1; 20]).unwrap();
        // Well past both expiries, while the snapshot is still kept.
        let now = T + 30 * DAY;
        store.purge_filter(now, 0).unwrap();
        let r = store.purge_snapshots(now, 0);
        assert_eq!(r.warnings, Vec::<String>::new());
        assert!(!contains(&snap, released), "released live: cleared");
        let conn = Connection::open(&snap).unwrap();
        let rows: i64 = conn
            .query_row(
                "SELECT count(*) FROM quarantine WHERE hash = ?1",
                [&[2u8; 20][..]],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 1, "still held: kept");
    }

    /// The snapshot purge does what `purge_filter` does to the same rows:
    /// keeps the duplicated SQL (and `ADULT_HOLD`) in step.
    #[test]
    fn the_quarantine_purge_matches_the_live_one() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let c = store.connection();
        quarantine(c, [1; 20], "CS-3", b"a", T + DAY);
        quarantine(c, [2; 20], "CS-3+adult", b"b", T + DAY);
        quarantine(c, [3; 20], "CS-4+adult", b"c", T + DAY);
        quarantine(c, [4; 20], "CS-3", b"d", T + 5 * DAY);
        quarantine(c, [5; 20], "CS-4+adult", b"e", T + 5 * DAY);
        // An expiring adult hold over a worker's floor report: the adult
        // hold replaces it, in both purges (the report lasts only its hold
        // time; the adult mark doesn't expire).
        quarantine(c, [6; 20], "CS-4+adult", b"f", T + DAY);
        for (h, rule) in [
            ([3u8; 20], "CS-2"),
            ([2; 20], "CS-1a"),
            ([6; 20], "worker-floor:7"),
        ] {
            c.execute(
                "INSERT INTO tombstones (hash, rule, at) VALUES (?1, ?2, 5)",
                params![&h[..], rule],
            )
            .unwrap();
        }
        for at in [T - DAY, T + DAY] {
            c.execute(
                "INSERT INTO filter_hits (hash, rule, action, at, evidence)
                 VALUES (x'00', 'CS-3', 0, ?1, x'')",
                [at],
            )
            .unwrap();
        }
        let snap = take(&store, &db, 10, T);
        let now = T + 2 * DAY;
        store.purge_filter(now, T).unwrap();
        let r = store.purge_snapshots(now, T);
        assert_eq!(r.warnings, Vec::<String>::new());

        let dump = |conn: &Connection| -> Vec<String> {
            let mut out = Vec::new();
            for sql in [
                "SELECT hex(hash) || rule || coalesce(hex(sealed), '-') || at || ':' || expires_at
                 FROM quarantine ORDER BY hash",
                "SELECT hex(hash) || rule || at FROM tombstones ORDER BY hash",
                "SELECT at FROM filter_hits ORDER BY id",
            ] {
                let mut stmt = conn.prepare(sql).unwrap();
                let rows = stmt
                    .query_map([], |r| r.get::<_, rusqlite::types::Value>(0))
                    .unwrap();
                out.extend(rows.map(|v| format!("{:?}", v.unwrap())));
                out.push("|".into());
            }
            out
        };
        let snap_conn = Connection::open(&snap).unwrap();
        assert_eq!(dump(&snap_conn), dump(store.connection()));
        let rule_of = |conn: &Connection| -> String {
            conn.query_row(
                "SELECT rule FROM tombstones WHERE hash = ?1",
                [&[6u8; 20][..]],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(rule_of(store.connection()), "CS-4+adult");
        assert_eq!(rule_of(&snap_conn), "CS-4+adult");
    }

    /// Snapshots of older schemas purge what their schema has; unknown
    /// ones and files that aren't databases are left byte for byte.
    #[test]
    fn old_schemas_purge_and_unknown_ones_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let gone = "old-schema-torrent-marker-c4e8";
        let sealed = b"old-schema-sealed-marker-0d9f";
        // v3: torrents only, no filter tables.
        let v3 = crate::schema::snapshot_path(&db, 4);
        let conn = fixture(&v3, 3);
        insert_torrent(&conn, 1, [3; 20], gone);
        insert_torrent(&conn, 2, [4; 20], "stays");
        drop(conn);
        // v6: quarantine as well.
        let v6 = crate::schema::snapshot_path(&db, 7);
        let conn = fixture(&v6, 6);
        insert_torrent(&conn, 1, [3; 20], gone);
        quarantine(&conn, [9; 20], "CS-3", sealed, T + DAY);
        drop(conn);
        // A newer schema than this build knows, and a file that isn't a
        // database.
        let v99 = crate::schema::snapshot_path(&db, 100);
        let conn = fixture(&v99, 6);
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (99, 0)",
            [],
        )
        .unwrap();
        insert_torrent(&conn, 1, [3; 20], gone);
        drop(conn);
        let junk = crate::schema::snapshot_path(&db, 8);
        std::fs::write(&junk, b"not a database at all").unwrap();
        for p in [&v3, &v6, &v99, &junk] {
            set_modified(p, T).unwrap();
        }
        let untouched = [&v99, &junk].map(|p| std::fs::read(p).unwrap());

        store.add_cs_hashes(&[[3; 20]], 1, T + DAY).unwrap();
        let r = store.purge_snapshots(T + 2 * DAY, 0);
        assert_eq!(r.purged, vec![v3.clone(), v6.clone()]);
        assert_eq!((r.torrents, r.quarantine), (2, 1));
        assert_eq!(r.warnings.len(), 2, "{:?}", r.warnings);
        // In name order: pre-v8 (the junk), then pre-v100.
        assert!(r.warnings[0].contains("left as it was"), "{:?}", r.warnings);
        assert!(r.warnings[1].contains("schema v99"), "{:?}", r.warnings);
        for p in [&v3, &v6] {
            assert!(!contains(p, gone.as_bytes()), "{}", p.display());
            assert!(!contains(p, b"files of old-schema"), "{}", p.display());
            quick_check(p);
        }
        assert!(contains(&v3, b"stays"));
        assert!(!contains(&v6, sealed));
        assert_eq!([&v99, &junk].map(|p| std::fs::read(p).unwrap()), untouched);
        quick_check(&v99);
    }

    /// Deterministic clock: a snapshot goes when it's [`RETAIN_DAYS`] old,
    /// not a second before, with any side file SQLite left.
    #[test]
    fn expiry_deletes_only_snapshots_past_the_window() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let old = take(&store, &db, 10, T);
        let new = take(&store, &db, 10, T + DAY);
        std::fs::write(side(&old, "-journal"), b"").unwrap();
        assert_eq!(new.file_name().unwrap(), "lodestar.pre-v10.1.db");
        let listed = list(&db).unwrap();
        assert_eq!(listed[0].expires_at(), Some(T + RETAIN_SECS));

        let r = store.purge_snapshots(T + RETAIN_SECS - 1, 0);
        assert!(r.expired.is_empty() && old.exists());
        let r = store.purge_snapshots(T + RETAIN_SECS, 0);
        assert_eq!(paths(&r.expired), vec![old.clone()]);
        assert!(!old.exists() && !side(&old, "-journal").exists());
        assert!(new.exists());
        assert_eq!(list(&db).unwrap().len(), 1);
        assert!(db.exists(), "the store itself is never a snapshot");
    }

    /// Nothing to do without a file-backed writer.
    #[test]
    fn in_memory_and_read_only_stores_do_nothing() {
        let mut mem = Store::open_in_memory(StoreConfig::default()).unwrap();
        assert_eq!(mem.purge_snapshots(T, 0), PurgeReport::default());
        let dir = tempfile::tempdir().unwrap();
        let (store, db) = live(dir.path());
        let snap = take(&store, &db, 10, T);
        let mut reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
        assert_eq!(
            reader.purge_snapshots(T + RETAIN_SECS, 0),
            PurgeReport::default()
        );
        assert!(snap.exists());
    }

    /// The review's case: a hash an imported list already had (its
    /// `added_at` predates the snapshot) is reported afterwards, and the
    /// live store deletes its torrent. The report keeps the old time, so a
    /// time window alone would miss it.
    #[test]
    fn a_reported_hash_from_an_older_import_is_purged() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let marker = "reported-after-import-marker-a61c";
        store.add_cs_hashes(&[[7; 20]], 2, T - 30 * DAY).unwrap();
        // Stored behind the floor's back.
        insert_torrent(store.connection(), 1, [7; 20], marker);
        let snap = take(&store, &db, 10, T);
        // Purged once with nothing to do, so the next pass is incremental.
        assert_eq!(store.purge_snapshots(T + DAY, 0), PurgeReport::default());

        store.add_cs_hashes(&[[7; 20]], 1, T + 2 * DAY).unwrap();
        store.delete_torrents(&[[7; 20]]).unwrap();
        let r = store.purge_snapshots(T + 3 * DAY, 0);
        assert_eq!(r.torrents, 1, "{r:?}");
        assert!(!contains(&snap, marker.as_bytes()));
    }

    /// A V13 snapshot loses an import candidate whose hash the live store
    /// tombstoned after it was taken: the trigger journals it, as a
    /// deletion.
    #[test]
    fn a_held_candidate_leaves_v13_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let marker = "candidate-name-marker-5d2a";
        store
            .connection()
            .execute_batch(&format!(
                "INSERT INTO import_sources (id, adapter, dataset, schema_sig)
                     VALUES (1, 'magnetico', x'01', x'02');
                 INSERT INTO import_jobs (id, source, adapter_ver, contract_ver, phase, control,
                     options, created_at, updated_at) VALUES (1, 1, 1, 1, 2, 0, x'', 0, 0);
                 INSERT INTO import_candidates (hash, job, name, missing, privacy, at)
                     VALUES (x'{}', 1, CAST('{marker}' AS BLOB), 6, 0, 0);",
                "33".repeat(20)
            ))
            .unwrap();
        let snap = take(&store, &db, 13, T);
        store
            .connection()
            .execute(
                "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'CS-2', ?2)",
                rusqlite::params![&[0x33u8; 20][..], T + DAY],
            )
            .unwrap();
        stamp(&store, T + DAY);

        let r = store.purge_snapshots(T + 2 * DAY, 0);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(r.candidates, 1, "{r:?}");
        assert!(!contains(&snap, marker.as_bytes()));
    }

    /// A V14 snapshot loses an unverified item, claims included, whose
    /// hash the live store held after it was taken (the hold's trigger
    /// journals it), and one a source purge deleted; the torrent claims of
    /// a deleted torrent go with it. Unrelated items stay.
    #[test]
    fn held_and_purged_unverified_items_leave_v14_snapshots() {
        use crate::claims::Claims;
        use crate::unverified::{Network, NewUnverified, PurgeCursor};
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let nyaa = store.register_source("nyaa", "1", T).unwrap();
        let other = store.register_source("other", "1", T).unwrap();
        let claims = |name: &str| Claims {
            name: Some(name.into()),
            ..Claims::default()
        };
        let (held, purged, kept) = (
            claims("unverified-held-marker-9c1e"),
            claims("unverified-purged-marker-4b77"),
            claims("unverified-kept-marker-0d3a"),
        );
        let put = |store: &mut Store, key: [u8; 20], source, c: &Claims| {
            store
                .put_unverified(&[NewUnverified {
                    network: Network::Bt,
                    key: &key,
                    source,
                    private_source: false,
                    claims: Some(c),
                    at: T,
                }])
                .unwrap();
        };
        put(&mut store, [0x61; 20], other, &held);
        put(&mut store, [0x62; 20], nyaa, &purged);
        put(&mut store, [0x63; 20], other, &kept);
        insert_torrent(store.connection(), 900, [0x64; 20], "claimed torrent");
        let claim_marker = "torrent-claim-marker-77aa";
        assert!(
            store
                .put_claims(900, other, &claims(claim_marker), false)
                .unwrap()
        );
        let snap = take(&store, &db, 14, T);

        store
            .connection()
            .execute(
                "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'CS-2', ?2)",
                rusqlite::params![&[0x61u8; 20][..], T + DAY],
            )
            .unwrap();
        store
            .set_source_state(nyaa, crate::SourceState::Disabled)
            .unwrap();
        let mut cursor = Some(PurgeCursor::START);
        while let Some(c) = cursor {
            cursor = store.purge_source(nyaa, c, 100).unwrap().next;
        }
        store.delete_torrents(&[[0x64; 20]]).unwrap();
        stamp(&store, T + DAY);

        let r = store.purge_snapshots(T + 2 * DAY, 0);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(r.unverified, 2, "{r:?}");
        assert_eq!(r.torrents, 1, "{r:?}");
        assert!(!contains(&snap, b"unverified-held-marker-9c1e"));
        assert!(!contains(&snap, b"unverified-purged-marker-4b77"));
        assert!(!contains(&snap, claim_marker.as_bytes()));
        assert!(contains(&snap, b"unverified-kept-marker-0d3a"));
        quick_check(&snap);
        // A V16 snapshot's kept counts follow the purge's deletes.
        let conn = Connection::open(&snap).unwrap();
        let off: i64 = conn
            .query_row(
                "SELECT count(*) FROM unverified_counts c WHERE n != (
                     SELECT count(*) FROM unverified_items u WHERE u.network = c.network)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(off, 0);
    }

    /// After a full pass, only holds recorded since the last pass (less a
    /// margin) are looked up; a replaced file gets a full pass again.
    #[test]
    fn later_passes_look_up_only_new_holds() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        for id in 1..=3u8 {
            insert_torrent(store.connection(), i64::from(id), [id; 20], "t");
        }
        let tomb = |store: &Store, h: u8, at: i64| {
            store
                .connection()
                .execute(
                    "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'FK-4', ?2)",
                    params![&[h; 20][..], at],
                )
                .unwrap();
        };
        let snap = take(&store, &db, 10, T);
        let now = T + DAY;
        assert_eq!(store.purge_snapshots(now, 0), PurgeReport::default());
        // Recorded inside the last pass's margin: still looked up.
        tomb(&store, 1, now - RECHECK_MARGIN);
        // Before the margin: a full pass would have found it already, so
        // it isn't looked up again (here it wasn't, by construction).
        tomb(&store, 2, now - RECHECK_MARGIN - 1);
        let r = store.purge_snapshots(now + 3600, 0);
        assert_eq!(r.torrents, 1, "{r:?}");
        // The same name with another time is another file: full pass.
        set_modified(&snap, T + 1).unwrap();
        let r = store.purge_snapshots(now + 7200, 0);
        assert_eq!(r.torrents, 1, "{r:?}");
        let left: i64 = Connection::open(&snap)
            .unwrap()
            .query_row("SELECT count(*) FROM torrents", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 1);
    }

    /// The copy of the store a rollback keeps gets the same purge and
    /// expiry as a pre-migration snapshot.
    #[test]
    fn copies_kept_by_a_rollback_are_purged_and_expire() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let sealed = b"before-rollback-sealed-marker-3b8e";
        quarantine(store.connection(), [1; 20], "CS-3", sealed, T + DAY);
        let kept = dir
            .path()
            .join("lodestar.before-rollback-20270115-080000.db");
        store
            .connection()
            .execute("VACUUM INTO ?1", [kept.to_string_lossy()])
            .unwrap();
        set_modified(&kept, T).unwrap();
        let pre = take(&store, &db, 10, T);
        let listed = list(&db).unwrap();
        assert_eq!(
            listed.iter().map(|s| s.kind).collect::<Vec<_>>(),
            [
                Kind::PreMigration {
                    version: 10,
                    repeat: 0
                },
                Kind::BeforeRollback
            ]
        );

        let now = T + 2 * DAY;
        store.purge_filter(now, 0).unwrap();
        let r = store.purge_snapshots(now, 0);
        assert_eq!(r.purged, vec![pre.clone(), kept.clone()]);
        assert!(!contains(&kept, sealed));
        quick_check(&kept);
        let r = store.purge_snapshots(T + RETAIN_SECS, 0);
        assert_eq!(paths(&r.expired), vec![pre, kept.clone()]);
        assert!(!kept.exists());
    }

    /// A purge interrupted between its commit and checkpoint leaves a WAL
    /// beside the snapshot; [`settle`] (which rollback runs before copying)
    /// folds it in, so the copy holds the purge.
    #[test]
    fn settle_folds_a_left_over_wal() {
        let dir = tempfile::tempdir().unwrap();
        let (store, db) = live(dir.path());
        let open = take(&store, &db, 10, T);
        assert!(!settle(&open).unwrap(), "nothing to fold");
        // Copy the file and its WAL while a connection has them open: what
        // a process that died mid-purge leaves.
        let conn = Connection::open(&open).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        conn.execute("INSERT INTO settings (key, value) VALUES ('k', 1)", [])
            .unwrap();
        let snap = crate::schema::snapshot_path(&db, 11);
        std::fs::copy(&open, &snap).unwrap();
        std::fs::copy(side(&open, "-wal"), side(&snap, "-wal")).unwrap();
        drop(conn);
        set_modified(&snap, T).unwrap();

        assert!(settle(&snap).unwrap());
        assert!(!side(&snap, "-wal").exists());
        assert_eq!(modified(&snap), Some(T));
        let conn = Connection::open_with_flags(&snap, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let mode: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "delete");
        let v: i64 = conn
            .query_row("SELECT value FROM settings WHERE key = 'k'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(v, 1);
    }

    /// A snapshot `version` dated `T` with a WAL left beside it (a purge
    /// that died mid-way), whose `schema_migrations` has no `version`
    /// column, so the first read after the fold fails.
    fn folded_then_failing(store: &Store, db: &Path, version: i64) -> PathBuf {
        let open = take(store, db, version, T);
        let conn = Connection::open(&open).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        conn.execute_batch("ALTER TABLE schema_migrations RENAME COLUMN version TO v")
            .unwrap();
        let snap = crate::schema::snapshot_path(db, version + 1);
        std::fs::copy(&open, &snap).unwrap();
        std::fs::copy(side(&open, "-wal"), side(&snap, "-wal")).unwrap();
        drop(conn);
        std::fs::remove_file(&open).unwrap();
        set_modified(&snap, T).unwrap();
        snap
    }

    /// Folding a left-over WAL writes the file; an error after it must
    /// still put the time back, or the snapshot outlives its 90 days.
    #[test]
    fn an_error_after_the_fold_keeps_the_time() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let snap = folded_then_failing(&store, &db, 10);
        let r = store.purge_snapshots(T, 0);
        assert!(
            r.purged.is_empty() && !r.warnings.is_empty(),
            "{:?}",
            r.warnings
        );
        assert!(!side(&snap, "-wal").exists(), "the fold ran");
        assert_eq!(modified(&snap), Some(T));
        // The claims-only purge (newer schemas, the update rollback) too.
        let snap = folded_then_failing(&store, &db, 20);
        let terms = claims::LiveTerms::default();
        assert!(purge_claims_only(&snap, &terms, T, None, true, None).is_err());
        assert!(!side(&snap, "-wal").exists(), "the fold ran");
        assert_eq!(modified(&snap), Some(T));
    }

    /// A side file that can't be deleted is reported on its own; the
    /// snapshot itself still counts as deleted.
    #[test]
    fn a_stuck_side_file_does_not_hide_the_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let snap = take(&store, &db, 10, T);
        std::fs::create_dir(side(&snap, "-shm")).unwrap();
        let r = store.purge_snapshots(T + RETAIN_SECS, 0);
        assert_eq!(paths(&r.expired), vec![snap.clone()]);
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert!(r.warnings[0].contains("-shm"), "{:?}", r.warnings);
        assert!(!snap.exists());
    }

    /// The live store prunes its query log oldest first, or clears it;
    /// the snapshot loses the same searches.
    #[test]
    fn logged_searches_follow_the_live_prune_and_clear() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let log = |store: &Store, at: i64, q: &str| {
            store
                .connection()
                .execute(
                    "INSERT INTO query_log (at, query, results, latency_us) VALUES (?1, ?2, 0, 1)",
                    params![at, q],
                )
                .unwrap();
        };
        log(&store, T - 2 * DAY, "logged-search-old-marker-61d2");
        log(&store, T - DAY, "logged-search-kept-marker-0a7e");
        let snap = take(&store, &db, 11, T);
        store.prune_query_log(T - DAY, 1000).unwrap();
        let r = store.purge_snapshots(T + DAY, 0);
        assert_eq!(r.query_log, 1, "{r:?}");
        assert!(!contains(&snap, b"logged-search-old-marker-61d2"));
        assert!(contains(&snap, b"logged-search-kept-marker-0a7e"));

        store.clear_query_log().unwrap();
        // A search logged after the clear doesn't keep the old ones.
        log(&store, T + 2 * DAY, "new");
        let r = store.purge_snapshots(T + 3 * DAY, 0);
        assert_eq!(r.query_log, 1, "{r:?}");
        assert!(!contains(&snap, b"logged-search-kept-marker-0a7e"));
        quick_check(&snap);
    }

    /// A hold recorded with a time older than the last pass (the clock
    /// stepped back, or the machine slept before committing) is found by
    /// the full pass that runs when the clock went back, and by the daily
    /// one.
    #[test]
    fn full_passes_catch_holds_behind_the_mark() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        for id in 1..=2u8 {
            insert_torrent(store.connection(), i64::from(id), [id; 20], "t");
        }
        let tomb = |store: &Store, h: u8, at: i64| {
            store
                .connection()
                .execute(
                    "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'FK-4', ?2)",
                    params![&[h; 20][..], at],
                )
                .unwrap();
        };
        take(&store, &db, 10, T);
        let now = T + 10 * DAY;
        assert_eq!(store.purge_snapshots(now, 0), PurgeReport::default());

        // Behind the mark: the next incremental pass misses it...
        tomb(&store, 1, now - 2 * RECHECK_MARGIN);
        assert_eq!(store.purge_snapshots(now + 3600, 0).torrents, 0);
        // ...the daily full pass finds it.
        assert_eq!(store.purge_snapshots(now + FULL_EVERY, 0).torrents, 1);

        // The clock went back: a full pass at once.
        tomb(&store, 2, now);
        assert_eq!(store.purge_snapshots(now + FULL_EVERY - 60, 0).torrents, 1);
    }

    /// Restoring a V10 snapshot mustn't bring back API keys, feed tokens,
    /// saved searches or collections deleted live, nor keys revoked live.
    #[test]
    fn deleted_and_revoked_user_data_follows_the_live_store() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let c = store.connection();
        for (id, prefix) in [(1, "keyprefixa1"), (2, "keyprefixb2"), (3, "keyprefixc3")] {
            c.execute(
                "INSERT INTO api_keys (id, kind, name, prefix, hash, scopes, created_at)
                 VALUES (?1, 0, ?2, ?2, zeroblob(32), 1, 0)",
                params![id, prefix],
            )
            .unwrap();
        }
        for (id, name) in [(1, "saved-search-gone-marker-9c1f"), (2, "kept-search")] {
            c.execute(
                "INSERT INTO saved_searches (id, name, query, ast, alert, rss, watermark,
                     created_at, updated_at)
                 VALUES (?1, ?2, 'q', '{}', 0, 1, 0, 0, 0)",
                params![id, name],
            )
            .unwrap();
        }
        // A feed token for the search that goes: it goes with it.
        c.execute(
            "INSERT INTO api_keys (id, kind, name, prefix, hash, scopes, saved_search_id,
                 created_at)
             VALUES (4, 1, 'feed', 'feedtoken4', zeroblob(32), 1, 1, 0)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO collections (id, name, created_at, updated_at)
             VALUES (1, 'collection-gone-marker-4e0b', 0, 0)",
            [],
        )
        .unwrap();
        let snap = take(&store, &db, 11, T);
        c.execute_batch(
            "DELETE FROM api_keys WHERE id = 1;
             UPDATE api_keys SET revoked_at = 77 WHERE id = 2;
             DELETE FROM saved_searches WHERE id = 1;
             DELETE FROM collections WHERE id = 1;",
        )
        .unwrap();

        let r = store.purge_snapshots(T + DAY, 0);
        assert_eq!(r.warnings, Vec::<String>::new());
        // Keys 1 and 4 (the feed token went live with its search), key 2
        // revoked, the search and the collection.
        assert_eq!(r.user_data, 5, "{r:?}");
        assert!(!contains(&snap, b"keyprefixa1"));
        assert!(!contains(&snap, b"feedtoken4"));
        assert!(!contains(&snap, b"saved-search-gone-marker-9c1f"));
        assert!(!contains(&snap, b"collection-gone-marker-4e0b"));
        let conn = Connection::open(&snap).unwrap();
        let keys: Vec<(i64, Option<i64>)> = conn
            .prepare("SELECT id, revoked_at FROM api_keys ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(keys, vec![(2, Some(77)), (3, None)]);
        drop(conn);
        quick_check(&snap);
        assert_eq!(store.purge_snapshots(T + DAY + 1, 0).user_data, 0);
    }

    /// The hourly cost with many holds (the review's measure): 200k
    /// tombstones recorded after the snapshot of a 20k-torrent store.
    /// `cargo test -p lodestar-store --lib purge_cost -- --ignored --nocapture`
    #[test]
    #[ignore = "timing, run by hand"]
    fn purge_cost() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        {
            let conn = store.connection();
            conn.execute_batch("BEGIN").unwrap();
            for id in 1..=20_000i64 {
                let mut h = [0u8; 20];
                h[..8].copy_from_slice(&id.to_be_bytes());
                insert_torrent(conn, id, h, "t");
            }
            conn.execute_batch("COMMIT").unwrap();
        }
        take(&store, &db, 10, T);
        {
            let conn = store.connection();
            conn.execute_batch("BEGIN").unwrap();
            for i in 0..200_000u64 {
                let mut h = [0xffu8; 20];
                h[..8].copy_from_slice(&i.to_be_bytes());
                conn.execute(
                    "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'FK-4', ?2)",
                    params![&h[..], T + 600],
                )
                .unwrap();
            }
            conn.execute_batch("COMMIT").unwrap();
        }
        for (i, now) in [T + 2 * 3600, T + 3 * 3600, T + 4 * 3600]
            .into_iter()
            .enumerate()
        {
            let start = std::time::Instant::now();
            let r = store.purge_snapshots(now, 0);
            assert!(r.warnings.is_empty(), "{:?}", r.warnings);
            eprintln!("tick {}: {:?}", i + 1, start.elapsed());
        }
    }

    /// A source with a sealed credential and a consent record, then
    /// purged at `T + DAY`; a snapshot of it from before, at `T`.
    fn purged_after_snapshot(dir: &Path) -> (Store, PathBuf, PathBuf) {
        let (mut store, db) = live(dir);
        let id = store
            .register_source_as("nyaa", "1", crate::SourceState::Disabled, T)
            .unwrap();
        store
            .update_source_secrets(id, &[("api_key", b"SEALED-SECRET-1")], &[], None)
            .unwrap();
        store.enable_source(id, Some("CONSENT-ACK-1")).unwrap();
        let snap = take(&store, &db, 14, T);
        store.begin_source_purge(id, T + DAY).unwrap();
        let mut c = Some(crate::unverified::PurgeCursor::START);
        while let Some(at) = c {
            c = store.purge_source(id, at, 100).unwrap().next;
        }
        store.finish_source_purge(id, T + DAY).unwrap();
        (store, db, snap)
    }

    fn source_rows(path: &Path) -> (Vec<String>, i64) {
        let conn = Connection::open(path).unwrap();
        let keys = conn
            .prepare("SELECT key FROM settings WHERE key LIKE 'sources.%' ORDER BY key")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let state = conn
            .query_row("SELECT state FROM sources WHERE plugin = 'nyaa'", [], |r| {
                r.get(0)
            })
            .unwrap();
        (keys, state)
    }

    /// A rollback across a purge brings back none of the source's
    /// credentials or consent, whether or not the hourly pass has run
    /// (SRC-14b, runner conditions 1 and 3).
    #[test]
    fn a_rollback_across_a_purge_brings_back_no_credentials_or_consent() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _db, snap) = purged_after_snapshot(dir.path());
        assert!(contains(&snap, b"SEALED-SECRET-1"));
        // Restored before any pass: the copy is scrubbed first.
        let copy = dir.path().join("restore.tmp");
        std::fs::copy(&snap, &copy).unwrap();
        purge_for_restore(store.connection(), &copy, T + 2 * DAY).unwrap();
        let (keys, state) = source_rows(&copy);
        assert_eq!(keys, ["sources.purged.nyaa"], "the purge's record survives");
        assert_eq!(state, 3, "purged: enabling it asks for consent again");
        assert!(!contains(&copy, b"SEALED-SECRET-1"));
        assert!(!contains(&copy, b"CONSENT-ACK-1"));
        assert!(!side(&copy, "-wal").exists());
        // The hourly pass scrubs the snapshot itself.
        let r = store.purge_snapshots(T + 2 * DAY, i64::MIN);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(r.sources, 1);
        assert!(!contains(&snap, b"SEALED-SECRET-1"));
        assert!(!contains(&snap, b"CONSENT-ACK-1"));
        quick_check(&snap);
        // And a restore of it after the pass is as clean.
        std::fs::copy(&snap, &copy).unwrap();
        purge_for_restore(store.connection(), &copy, T + 2 * DAY).unwrap();
        assert_eq!(source_rows(&copy).0, ["sources.purged.nyaa"]);
        // A second pass finds nothing left to do.
        assert_eq!(store.purge_snapshots(T + 2 * DAY, i64::MIN).sources, 0);
    }

    /// A snapshot taken after the purge keeps what was saved since: a
    /// source enabled again with new credentials.
    #[test]
    fn a_snapshot_taken_after_the_purge_keeps_new_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db, _) = purged_after_snapshot(dir.path());
        let id = store.sources().unwrap()[0].id;
        store
            .update_source_secrets(id, &[("api_key", b"SEALED-SECRET-2")], &[], None)
            .unwrap();
        let later = take(&store, &db, 15, T + 3 * DAY);
        store.purge_snapshots(T + 3 * DAY, i64::MIN);
        assert!(contains(&later, b"SEALED-SECRET-2"));
    }

    /// A scrub that stops partway leaves the snapshot as it was, still
    /// holding the records, and the next pass scrubs it; one that
    /// committed but stopped before folding its WAL is folded in, scrubbed
    /// (runner condition 2).
    #[test]
    fn a_scrub_interrupted_partway_is_done_again_or_folded_in() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, _db, snap) = purged_after_snapshot(dir.path());
        {
            // Stopped before its commit: rolled back.
            let mut conn = open_rw(&snap).unwrap();
            conn.pragma_update(None, "journal_mode", "WAL").unwrap();
            let tx = conn.transaction().unwrap();
            crate::sources::drop_records(&tx, "nyaa").unwrap();
            drop(tx);
        }
        assert!(holds_source_records(&Connection::open(&snap).unwrap(), "nyaa").unwrap());
        assert_eq!(store.purge_snapshots(T + 2 * DAY, i64::MIN).sources, 1);
        assert!(!contains(&snap, b"SEALED-SECRET-1"));

        // Committed in the WAL, then stopped before the checkpoint: the
        // files as a crash leaves them, copied while the writer is open.
        std::fs::create_dir(dir.path().join("b")).unwrap();
        let (mut store, _db2, snap) = purged_after_snapshot(&dir.path().join("b"));
        let crashed = dir.path().join("b").join("lodestar.pre-v13.db");
        {
            let conn = open_rw(&snap).unwrap();
            conn.pragma_update(None, "journal_mode", "WAL").unwrap();
            conn.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
            scrub_source(&conn, "nyaa", T + DAY).unwrap();
            std::fs::copy(&snap, &crashed).unwrap();
            std::fs::copy(side(&snap, "-wal"), side(&crashed, "-wal")).unwrap();
        }
        set_modified(&crashed, T).unwrap();
        assert!(
            contains(&crashed, b"SEALED-SECRET-1"),
            "the main file isn't written yet"
        );
        // The pass folds the WAL in first: scrubbed, and one file again.
        store.purge_snapshots(T + 2 * DAY, i64::MIN);
        assert!(!side(&crashed, "-wal").exists());
        assert!(!holds_source_records(&Connection::open(&crashed).unwrap(), "nyaa").unwrap());
        quick_check(&crashed);
        assert_eq!(store.purge_snapshots(T + 2 * DAY, i64::MIN).sources, 0);
    }

    /// A backup in the default folder as `lodestar backup` writes it:
    /// stamped `stamp`, its copy of the store dated `at`.
    fn backup(store: &Store, db: &Path, stamp: &str, at: i64) -> PathBuf {
        let dir = backups::folder(db).join(format!("{}{stamp}", backups::PREFIX));
        std::fs::create_dir_all(&dir).unwrap();
        let copy = dir.join(backups::DB);
        store
            .connection()
            .execute("VACUUM INTO ?1", [copy.to_string_lossy()])
            .unwrap();
        for name in &backups::FILES[1..] {
            std::fs::write(dir.join(name), b"backup-key-marker").unwrap();
        }
        set_modified(&copy, at).unwrap();
        copy
    }

    /// Holds a folder as a running backup does.
    fn hold_as_backup(dir: &Path) -> std::fs::File {
        #[cfg(unix)]
        {
            let f = std::fs::File::open(dir).unwrap();
            f.try_lock().unwrap();
            f
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0x1 | 0x2)
                .custom_flags(0x0200_0000)
                .open(dir)
                .unwrap()
        }
    }

    const STAMP: &str = "20270115-080000";

    #[test]
    fn a_backup_made_before_a_deletion_is_scrubbed_of_it() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let hash = [61; 20];
        insert_torrent(store.connection(), 1, hash, "backup-deleted-marker-7d1e");
        insert_torrent(store.connection(), 2, [62; 20], "backup-kept-marker-7d1e");
        let sealed = b"backup-sealed-marker-7d1e";
        quarantine(store.connection(), [63; 20], "CS-3", sealed, T + DAY);
        let copy = backup(&store, &db, STAMP, T + 60);
        assert_eq!(T, backups::stamp_secs(STAMP).unwrap());
        store.delete_torrents(&[hash]).unwrap();
        stamp(&store, T + DAY / 2);

        let now = T + 2 * DAY;
        store.purge_filter(now, 0).unwrap();
        let r = store.purge_snapshots(now, 0);
        assert_eq!(r.purged, vec![copy.clone()], "{:?}", r.warnings);
        assert!(!contains(&copy, b"backup-deleted-marker-7d1e"));
        assert!(!contains(&copy, sealed));
        assert!(contains(&copy, b"backup-kept-marker-7d1e"));
        quick_check(&copy);
        assert!(journal(&store).is_empty(), "every copy is scrubbed");
        assert_eq!(modified(&copy), Some(T), "dated from its stamp");
        let folder = copy.parent().unwrap();
        for name in &backups::FILES[1..] {
            assert!(folder.join(name).exists(), "{name}");
        }
    }

    #[test]
    fn a_deletion_made_while_the_copy_was_written_is_scrubbed() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let hash = [64; 20];
        insert_torrent(store.connection(), 1, hash, "mid-copy-marker-2a9b");
        // Begun at the stamp, finished ten minutes on; the deletion fell
        // between the two.
        let copy = backup(&store, &db, STAMP, T + 600);
        store.delete_torrents(&[hash]).unwrap();
        stamp(&store, T + 300);
        let snaps = backups::list(&db).unwrap();
        assert_eq!(paths(&snaps), vec![copy.clone()]);
        assert_eq!(snaps[0].kind, Kind::Backup);
        assert_eq!(snaps[0].taken_at, Some(T));
        let r = store.purge_snapshots(T + DAY, 0);
        assert_eq!(r.purged, vec![copy.clone()], "{:?}", r.warnings);
        assert!(!contains(&copy, b"mid-copy-marker-2a9b"));
    }

    #[test]
    fn a_backup_dates_from_the_earlier_of_its_stamp_and_its_copy() {
        let dir = tempfile::tempdir().unwrap();
        let (store, db) = live(dir.path());
        let copy = backup(&store, &db, STAMP, T + 60);
        assert_eq!(backups::list(&db).unwrap()[0].taken_at, Some(T));
        set_modified(&copy, T - 100).unwrap();
        assert_eq!(backups::list(&db).unwrap()[0].taken_at, Some(T - 100));
    }

    #[test]
    fn a_backup_goes_as_a_whole_folder_at_ninety_days() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let copy = backup(&store, &db, STAMP, T + 60);
        let folder = copy.parent().unwrap().to_path_buf();
        std::fs::write(side(&copy, "-journal"), b"").unwrap();
        let r = store.purge_snapshots(T + RETAIN_SECS - 1, 0);
        assert!(r.expired.is_empty() && copy.exists(), "{:?}", r.warnings);
        let r = store.purge_snapshots(T + RETAIN_SECS, 0);
        assert_eq!(paths(&r.expired), vec![copy.clone()], "{:?}", r.warnings);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert!(!folder.exists());
        assert!(backups::folder(&db).is_dir(), "the default folder stays");
    }

    #[test]
    fn a_backup_folder_keeps_a_file_it_did_not_write_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let copy = backup(&store, &db, STAMP, T);
        let folder = copy.parent().unwrap().to_path_buf();
        std::fs::write(folder.join("notes.txt"), b"mine").unwrap();
        let r = store.purge_snapshots(T + RETAIN_SECS, 0);
        assert_eq!(paths(&r.expired), vec![copy.clone()]);
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert!(r.warnings[0].contains(&folder.display().to_string()));
        for name in backups::FILES {
            assert!(!folder.join(name).exists(), "{name}");
        }
        assert!(folder.join("notes.txt").exists());
    }

    #[test]
    fn a_backup_that_fails_closed_goes_as_a_whole_folder() {
        let dir = tempfile::tempdir().unwrap();
        let (store, db) = live(dir.path());
        let copy = backup(&store, &db, STAMP, T);
        let snap = backups::list(&db).unwrap().remove(0);
        let mut report = PurgeReport::default();
        assert!(!drop_unchecked(
            &snap,
            ("test", Lasting::of(&snap)),
            &mut report
        ));
        assert_eq!(report.unchecked, vec![copy.clone()]);
        assert!(!copy.parent().unwrap().exists());
        assert_eq!(
            report.warnings,
            [format!(
                "the backup {} can't be purged (test); it's deleted, so it can't keep what it \
                 holds past the store's purges",
                copy.display()
            )]
        );
    }

    #[test]
    fn a_backup_being_written_is_left_alone_and_holds_the_journal() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let hash = [65; 20];
        insert_torrent(store.connection(), 1, hash, "partial-marker-5c3d");
        let partial =
            backups::folder(&db).join(format!("{}{STAMP}{}", backups::PREFIX, backups::PARTIAL));
        std::fs::create_dir_all(&partial).unwrap();
        let held = hold_as_backup(&partial);
        let copy = partial.join(backups::DB);
        store
            .connection()
            .execute("VACUUM INTO ?1", [copy.to_string_lossy()])
            .unwrap();
        store.delete_torrents(&[hash]).unwrap();
        stamp(&store, T + 60);
        let held_rows = journal(&store);
        assert_eq!(held_rows.len(), 1);

        let r = store.purge_snapshots(T + DAY, 0);
        assert!(r.purged.is_empty() && r.expired.is_empty(), "{r:?}");
        assert!(contains(&copy, b"partial-marker-5c3d"), "never touched");
        assert_eq!(journal(&store), held_rows, "the journal stays");

        // Finished: renamed while held, then purged.
        let done = backups::folder(&db).join(format!("{}{STAMP}", backups::PREFIX));
        #[cfg(unix)]
        std::fs::rename(&partial, &done).unwrap();
        drop(held);
        #[cfg(windows)]
        std::fs::rename(&partial, &done).unwrap();
        let copy = done.join(backups::DB);
        set_modified(&copy, T).unwrap();
        let r = store.purge_snapshots(T + DAY, 0);
        assert_eq!(r.purged, vec![copy.clone()], "{:?}", r.warnings);
        assert!(!contains(&copy, b"partial-marker-5c3d"));
        assert!(journal(&store).is_empty());
    }

    #[test]
    fn a_backup_left_part_way_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let partial =
            backups::folder(&db).join(format!("{}{STAMP}{}", backups::PREFIX, backups::PARTIAL));
        std::fs::create_dir_all(&partial).unwrap();
        store
            .connection()
            .execute(
                "VACUUM INTO ?1",
                [partial.join(backups::DB).to_string_lossy()],
            )
            .unwrap();
        std::fs::write(partial.join("seal.key"), b"k").unwrap();
        let held = hold_as_backup(&partial);
        drop(held);
        let r = store.purge_snapshots(T, 0);
        assert!(!partial.exists(), "{:?}", r.warnings);
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert!(r.warnings[0].contains("stopped part-way"));
    }

    #[test]
    fn only_real_backup_folders_are_listed() {
        let dir = tempfile::tempdir().unwrap();
        let (store, db) = live(dir.path());
        let real = backup(&store, &db, STAMP, T);
        let folder = backups::folder(&db);
        // A file, a folder without a copy, a copy that's a folder, and
        // names that aren't a backup's.
        std::fs::write(folder.join("lodestar-backup-20270116-080000"), b"").unwrap();
        std::fs::create_dir(folder.join("lodestar-backup-20270117-080000")).unwrap();
        std::fs::create_dir_all(folder.join("lodestar-backup-20270118-080000/lodestar.db"))
            .unwrap();
        std::fs::create_dir(folder.join("lodestar-backup-2027-01-19")).unwrap();
        std::fs::create_dir(folder.join("other")).unwrap();
        #[cfg(unix)]
        {
            let elsewhere = dir.path().join("elsewhere");
            std::fs::create_dir(&elsewhere).unwrap();
            std::fs::copy(&real, elsewhere.join(backups::DB)).unwrap();
            std::os::unix::fs::symlink(&elsewhere, folder.join("lodestar-backup-20270120-080000"))
                .unwrap();
        }
        assert_eq!(paths(&backups::list(&db).unwrap()), vec![real.clone()]);
        assert!(list(&db).unwrap().is_empty(), "never a rollback's");
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_backup_folder_is_never_purged() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let elsewhere = dir.path().join("elsewhere");
        let copy = backup(&store, &elsewhere.join("lodestar.db"), STAMP, T);
        std::os::unix::fs::symlink(elsewhere.join(backups::DIR), backups::folder(&db)).unwrap();
        assert!(backups::list(&db).unwrap().is_empty());
        let r = store.purge_snapshots(T + RETAIN_SECS, 0);
        assert!(r.expired.is_empty(), "{r:?}");
        assert!(copy.exists());
    }

    /// A backup finished between the pass's scan of the ones being written
    /// and its listing is listed and purged in that pass.
    #[test]
    fn a_backup_finished_during_a_pass_is_purged_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let hash = [66; 20];
        insert_torrent(
            store.connection(),
            1,
            hash,
            "finished-meanwhile-marker-8e2f",
        );
        let partial =
            backups::folder(&db).join(format!("{}{STAMP}{}", backups::PREFIX, backups::PARTIAL));
        std::fs::create_dir_all(&partial).unwrap();
        let held = hold_as_backup(&partial);
        store
            .connection()
            .execute(
                "VACUUM INTO ?1",
                [partial.join(backups::DB).to_string_lossy()],
            )
            .unwrap();
        set_modified(&partial.join(backups::DB), T).unwrap();
        store.delete_torrents(&[hash]).unwrap();
        stamp(&store, T + 60);
        let done = backups::folder(&db).join(format!("{}{STAMP}", backups::PREFIX));
        let (from, to) = (partial.clone(), done.clone());
        AFTER_SCAN.set(Some(Box::new(move || {
            #[cfg(unix)]
            std::fs::rename(&from, &to).unwrap();
            drop(held);
            #[cfg(windows)]
            std::fs::rename(&from, &to).unwrap();
        })));
        let r = store.purge_snapshots(T + DAY, 0);
        let copy = done.join(backups::DB);
        assert_eq!(r.purged, vec![copy.clone()], "{:?}", r.warnings);
        assert!(!contains(&copy, b"finished-meanwhile-marker-8e2f"));
        // Being written at the scan, it held the journal for that pass; the
        // next one lets it go.
        assert_eq!(journal(&store).len(), 1);
        store.purge_snapshots(T + DAY + 3_600, 0);
        assert!(journal(&store).is_empty());
    }

    /// A backup begun after the pass's scan may hold the store from after
    /// it: a deletion recorded since stays in the journal for it.
    #[test]
    fn a_deletion_recorded_during_a_pass_stays_for_a_backup_begun_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let hash = [67; 20];
        insert_torrent(store.connection(), 1, hash, "begun-meanwhile-marker-4b7a");
        let now = T + DAY;
        let partial =
            backups::folder(&db).join(format!("{}{STAMP}{}", backups::PREFIX, backups::PARTIAL));
        let held = std::rc::Rc::new(std::cell::RefCell::new(None));
        let (keep, path, at) = (held.clone(), db.clone(), partial.clone());
        AFTER_SCAN.set(Some(Box::new(move || {
            // The backup begins and copies; then a torrent is deleted.
            std::fs::create_dir_all(&at).unwrap();
            *keep.borrow_mut() = Some(hold_as_backup(&at));
            let other = Connection::open(&path).unwrap();
            crate::claim_sigs::register(&other).unwrap();
            other
                .execute("VACUUM INTO ?1", [at.join(backups::DB).to_string_lossy()])
                .unwrap();
            other
                .execute("DELETE FROM torrents WHERE id = 1", [])
                .unwrap();
            other
                .execute("UPDATE snapshot_deletions SET at = ?1", [now])
                .unwrap();
        })));
        let r = store.purge_snapshots(now, 0);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(journal(&store), vec![(hash, now)], "the row stays");
        // Finished: the next pass scrubs it.
        let done = backups::folder(&db).join(format!("{}{STAMP}", backups::PREFIX));
        #[cfg(unix)]
        std::fs::rename(&partial, &done).unwrap();
        drop(held.borrow_mut().take());
        #[cfg(windows)]
        std::fs::rename(&partial, &done).unwrap();
        let copy = done.join(backups::DB);
        set_modified(&copy, now).unwrap();
        let r = store.purge_snapshots(now + 3_600, 0);
        assert_eq!(r.purged, vec![copy.clone()], "{:?}", r.warnings);
        assert!(!contains(&copy, b"begun-meanwhile-marker-4b7a"));
    }

    /// A backup folder other accounts can change is left alone, and holds
    /// the journal.
    #[cfg(unix)]
    #[test]
    fn a_backup_folder_others_can_change_is_left_alone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let hash = [68; 20];
        insert_torrent(store.connection(), 1, hash, "open-folder-marker-1f5c");
        let copy = backup(&store, &db, STAMP, T);
        let folder = backups::folder(&db);
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o777)).unwrap();
        store.delete_torrents(&[hash]).unwrap();
        stamp(&store, T + 60);
        let r = store.purge_snapshots(T + RETAIN_SECS, 0);
        assert!(r.expired.is_empty() && copy.exists(), "{r:?}");
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert!(r.warnings[0].contains("other accounts can change it"));
        assert_eq!(journal(&store).len(), 1, "the journal stays");
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o1777)).unwrap();
        let r = store.purge_snapshots(T + RETAIN_SECS, 0);
        assert_eq!(paths(&r.expired), vec![copy], "{:?}", r.warnings);
    }

    /// A backup whose pair records another key wrote (as after a
    /// `lodestar reset-pair-records`), with that key's seal.key beside it.
    fn rekeyed_backup(store: &Store, db: &Path, seal: Option<[u8; 32]>) -> PathBuf {
        let copy = backup(store, db, STAMP, T);
        let conn = Connection::open(&copy).unwrap();
        crate::pair_key::reset(&conn, &crate::pair_key::PairKey::from_seal_key(&[7; 32])).unwrap();
        drop(conn);
        let key = copy.parent().unwrap().join("seal.key");
        match seal {
            Some(seal) => std::fs::write(&key, seal).unwrap(),
            None => std::fs::remove_file(&key).unwrap(),
        }
        set_modified(&copy, T).unwrap();
        copy
    }

    #[test]
    fn a_backup_another_key_wrote_is_purged_with_its_own_seal_key() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let hash = [69; 20];
        insert_torrent(store.connection(), 1, hash, "own-key-marker-6d2a");
        let copy = rekeyed_backup(&store, &db, Some([7; 32]));
        assert!(crate::pair_key::is_key_refusal(&open_rw_folder_key(&copy)));
        store.delete_torrents(&[hash]).unwrap();
        stamp(&store, T + 60);
        let r = store.purge_snapshots(T + DAY, 0);
        assert!(r.warnings.is_empty() && r.stuck.is_empty(), "{r:?}");
        assert_eq!(r.purged, vec![copy.clone()]);
        assert!(!contains(&copy, b"own-key-marker-6d2a"));
        quick_check(&copy);
        let check: String = Connection::open(&copy)
            .unwrap()
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [crate::pair_key::CHECK_SETTING],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            check,
            crate::pair_key::PairKey::from_seal_key(&[7; 32]).check(),
            "its own key's"
        );
        assert!(journal(&store).is_empty());
    }

    #[test]
    fn a_backup_no_key_it_holds_opens_fails_closed() {
        for seal in [None, Some([8; 32])] {
            let dir = tempfile::tempdir().unwrap();
            let (mut store, db) = live(dir.path());
            let hash = [70; 20];
            insert_torrent(store.connection(), 1, hash, "no-key-marker-3e9b");
            let copy = rekeyed_backup(&store, &db, seal);
            store.delete_torrents(&[hash]).unwrap();
            stamp(&store, T + 60);
            let start = Instant::now();
            let r = store.purge_snapshots_at(T + DAY, 0, start);
            assert!(r.unchecked.is_empty() && copy.exists(), "{r:?}");
            let kept = format!(
                "the backup {} can't be opened with any key it holds (",
                copy.display()
            );
            assert!(
                r.warnings.iter().any(|w| w.starts_with(&kept)
                    && w.ends_with(
                        "); it's kept for now, and deleted if a pass an hour or more on \
                                    finds the same"
                    )),
                "{:?}",
                r.warnings
            );
            assert_eq!(journal(&store).len(), 1, "the journal stays");
            let later = start + Duration::from_secs(CONFIRM_SECS.unsigned_abs());
            let r = store.purge_snapshots_at(T + DAY + CONFIRM_SECS, 0, later);
            assert_eq!(r.unchecked, vec![copy.clone()], "{:?}", r.warnings);
            let gone = format!(
                "the backup {} can't be opened with any key it holds (",
                copy.display()
            );
            assert!(
                r.warnings.iter().any(|w| w.starts_with(&gone)
                    && w.ends_with(
                        "); it's deleted, so it can't keep what it holds past the \
                                    store's purges"
                    )),
                "{:?}",
                r.warnings
            );
            assert!(!copy.parent().unwrap().exists(), "{seal:?}");
            assert!(journal(&store).is_empty());
        }
    }

    /// What the folder's own key alone gives a rekeyed backup.
    fn open_rw_folder_key(path: &Path) -> crate::Error {
        crate::open::open_file(path, crate::open::Access::ReadWrite, SNAPSHOT_BUSY).unwrap_err()
    }

    /// A backup the server can't read holds the journal and is named.
    #[cfg(unix)]
    #[test]
    fn a_backup_that_cannot_be_read_holds_the_journal() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let hash = [71; 20];
        insert_torrent(store.connection(), 1, hash, "unreadable-backup-marker-2c8d");
        let copy = backup(&store, &db, STAMP, T);
        let folder = copy.parent().unwrap().to_path_buf();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::symlink_metadata(&copy).is_ok() {
            // Root reads it all the same: nothing to test.
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
            return;
        }
        store.delete_torrents(&[hash]).unwrap();
        stamp(&store, T + 60);
        let r = store.purge_snapshots(T + DAY, 0);
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        let unread = format!("reading the backup {} failed: ", folder.display());
        assert!(r.warnings[0].starts_with(&unread), "{:?}", r.warnings);
        assert_eq!(journal(&store).len(), 1, "the journal stays");
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
        let r = store.purge_snapshots(T + DAY + 3_600, 0);
        assert_eq!(r.purged, vec![copy.clone()], "{:?}", r.warnings);
        assert!(journal(&store).is_empty());
    }

    /// A junction in a backup's place is never followed: what it points
    /// to is never purged or deleted.
    #[cfg(windows)]
    #[test]
    fn a_junction_in_a_backups_place_is_never_followed() {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, db) = live(dir.path());
        let elsewhere = dir.path().join("elsewhere");
        let target = backup(&store, &elsewhere.join("lodestar.db"), STAMP, T);
        let folder = backups::folder(&db);
        std::fs::create_dir_all(&folder).unwrap();
        let link = folder.join(format!("{}{STAMP}", backups::PREFIX));
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(target.parent().unwrap())
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        assert!(backups::list(&db).unwrap().is_empty());
        let r = store.purge_snapshots(T + RETAIN_SECS, 0);
        assert!(r.expired.is_empty() && r.purged.is_empty(), "{r:?}");
        for name in backups::FILES {
            assert!(target.parent().unwrap().join(name).exists(), "{name}");
        }
    }
}
