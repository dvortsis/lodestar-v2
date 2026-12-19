//! Imported torrents whose metadata is still wanted (X-import-verify-refetch).
//!
//! A row is **wanted** when a verified info dict would upgrade it
//! (`upgrade_unverified`, IMP-01), and its key may be looked up in public:
//! - its file list is partial ([`flags::FILES_PARTIAL`]: an import past
//!   bitmagnet's file threshold, or a crawler backfill row), or it's an
//!   import ([`flags::IMPORTED`]) whose quality isn't verified (unknown,
//!   unverified or conflicting, by [`crate::import::quality`]'s read rule:
//!   a legacy import with a positive `info_size` reads as verified);
//! - no [`flags::PRIVACY`] bit is set: a BEP 27 private torrent, a private
//!   source's find, or a remote row whose `PRIVATE` isn't verified, never
//!   reaches the DHT (§18.7);
//! - no unverified item a private source reported is under either swarm
//!   hash, and neither hash is held (a tombstone or quarantine row): the
//!   same exclusions as [`Store::partial_hashes`].
//!
//! There's no wanted set to keep: it's this predicate over the stored
//! rows, so a verified upgrade takes a row out by itself. The verify
//! feeder walks it by id ([`Store::wanted_between`]) and checks the rows
//! the crawler sees again ([`Store::is_wanted`]) on its own connection,
//! never in the writer's transaction. Where the walk is, and when the
//! pass began, are kept in `settings` so they survive a restart.

use lodestar_metainfo::InfoHash;
use rusqlite::{Connection, OptionalExtension, params};

use crate::import::Verification;
use crate::{Error, Result, Store, flags, unverified};

/// The walk's position: the last id it read.
const CURSOR_KEY: &str = "verify_feed.cursor";
/// When the current pass began (Unix seconds), or 0 before the first.
const PASS_KEY: &str = "verify_feed.pass_started";
/// Until when the walk rests before starting over (Unix seconds), or 0.
const REST_KEY: &str = "verify_feed.rest_until";

const IMPORTED: i64 = flags::IMPORTED;
const PRIVACY: i64 = flags::PRIVACY;

const BT: i64 = unverified::Network::Bt as i64;
const ITEM_PRIVATE: i64 = unverified::PRIVATE;

/// The predicate, over `torrents t` left-joined to `import_quality q`.
/// Parameters: ?1 `IMPORTED`, ?2 `PRIVACY`, ?3 verified's code, ?4 the
/// BitTorrent network, ?5 an unverified item's private bit, ?8
/// `FILES_PARTIAL`.
const WANTED: &str = "t.flags & ?2 = 0 \
     AND (t.flags & ?8 != 0 \
         OR (t.flags & ?1 != 0 AND NOT (coalesce(q.verification = ?3, t.info_size > 0)))) \
     AND NOT EXISTS (SELECT 1 FROM unverified_items u \
         WHERE u.network = ?4 AND u.flags & ?5 != 0 \
         AND u.key IN (t.info_hash, substr(t.info_hash_v2, 1, 20))) \
     AND NOT EXISTS (SELECT 1 FROM tombstones h \
         WHERE h.hash IN (t.info_hash, substr(t.info_hash_v2, 1, 20))) \
     AND NOT EXISTS (SELECT 1 FROM quarantine h \
         WHERE h.hash IN (t.info_hash, substr(t.info_hash_v2, 1, 20)))";

/// The verify feeder's walk, as stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Walk {
    /// The last id read; the next read starts after it.
    pub cursor: i64,
    /// When this pass began (Unix seconds); 0 before the first.
    pub pass_started: i64,
    /// Until when it rests before starting over from the first id (Unix
    /// seconds), once a pass has read up to the highest id; 0 while it
    /// reads. Rows stored after the pass ended are still read as they
    /// come: the rest only holds back reading the earlier ones again.
    pub rest_until: i64,
}

/// A wanted row's swarm hashes: its own key, and its truncated v2 hash
/// when it has one that differs, so a caller checks the floor and holds
/// under both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wanted {
    pub key: InfoHash,
    pub v2: Option<[u8; 20]>,
}

impl Wanted {
    /// The row's swarm hashes, its own first.
    pub fn hashes(&self) -> impl Iterator<Item = [u8; 20]> + '_ {
        std::iter::once(self.key.0).chain(self.v2)
    }
}

/// One read of the walk ([`Store::wanted_between`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Batch {
    /// The wanted rows found, by id, with their swarm hashes.
    pub rows: Vec<(i64, Wanted)>,
    /// Where the next read starts: the last id this one covered.
    pub next: i64,
    /// The highest stored id: the pass is done once `next` reaches it.
    pub max_id: i64,
}

impl Store {
    /// The wanted rows with ids in `(after, after + span]`, oldest first,
    /// and where the next read starts. The window bounds the rows read,
    /// whether or not they're wanted, so a store that's mostly verified
    /// costs no more per call than one that's mostly wanted.
    pub fn wanted_between(&self, after: i64, span: i64) -> Result<Batch> {
        let max_id: i64 =
            self.conn
                .query_row("SELECT coalesce(max(id), 0) FROM torrents", [], |r| {
                    r.get(0)
                })?;
        let to = after.saturating_add(span.max(1)).min(max_id);
        let sql = format!(
            "SELECT t.id, t.info_hash, substr(t.info_hash_v2, 1, 20) FROM torrents t \
             LEFT JOIN import_quality q ON q.torrent_id = t.id \
             WHERE t.id > ?6 AND t.id <= ?7 AND {WANTED} ORDER BY t.id"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let rows = stmt
            .query_map(
                params![
                    IMPORTED,
                    PRIVACY,
                    Verification::Verified.code(),
                    BT,
                    ITEM_PRIVATE,
                    after,
                    to,
                    flags::FILES_PARTIAL
                ],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, Vec<u8>>(1)?,
                        r.get::<_, Option<Vec<u8>>>(2)?,
                    ))
                },
            )?
            .map(|r| {
                let (id, h, v2) = r?;
                Ok((id, wanted(h, v2)?))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Batch {
            rows,
            next: to.max(after),
            max_id,
        })
    }

    /// Whether stored torrent `id` is wanted (see the module docs), and
    /// its swarm hashes when it is.
    pub fn is_wanted(&self, id: i64) -> Result<Option<Wanted>> {
        wanted_hash(&self.conn, id)
    }

    /// The verify feeder's walk, as last saved.
    pub fn verify_walk(&self) -> Result<Walk> {
        let get = |key: &str| -> Result<i64> {
            Ok(self
                .conn
                .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
                    r.get::<_, i64>(0)
                })
                .optional()?
                .unwrap_or(0))
        };
        Ok(Walk {
            cursor: get(CURSOR_KEY)?,
            pass_started: get(PASS_KEY)?,
            rest_until: get(REST_KEY)?,
        })
    }

    /// Saves the verify feeder's walk, every key in one transaction.
    pub fn set_verify_walk(&mut self, walk: Walk) -> Result<()> {
        let tx = crate::begin_write(&mut self.conn)?;
        for (key, value) in [
            (CURSOR_KEY, walk.cursor),
            (PASS_KEY, walk.pass_started),
            (REST_KEY, walk.rest_until),
        ] {
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

/// A row's stored hashes as a [`Wanted`]; a v2 the same as the key (a
/// v2-only row) is left out.
fn wanted(primary: Vec<u8>, v2: Option<Vec<u8>>) -> Result<Wanted> {
    let len = |h: Vec<u8>| -> Result<[u8; 20]> {
        h.try_into().map_err(|_| Error::Corrupt("info_hash length"))
    };
    let key = len(primary)?;
    let v2 = v2.map(len).transpose()?.filter(|h| *h != key);
    Ok(Wanted {
        key: InfoHash(key),
        v2,
    })
}

/// What [`wanted_hash`] reads of a row.
struct Row {
    flags: i64,
    info_size: i64,
    primary: Vec<u8>,
    /// The truncated v2 hash, for a v2 or hybrid torrent.
    v2: Option<Vec<u8>>,
    verification: Option<i64>,
}

/// [`Store::is_wanted`]. The row is read first: a row that isn't an
/// import, has a privacy bit or reads verified costs that one read.
fn wanted_hash(conn: &Connection, id: i64) -> Result<Option<Wanted>> {
    // One read of the row: a row that isn't an import, has a privacy bit
    // or reads verified by IMP-1's rule costs only this.
    let row: Option<Row> = conn
        .prepare_cached(
            "SELECT t.flags, t.info_size, t.info_hash, substr(t.info_hash_v2, 1, 20),
                 q.verification
             FROM torrents t LEFT JOIN import_quality q ON q.torrent_id = t.id
             WHERE t.id = ?1",
        )?
        .query_row([id], |r| {
            Ok(Row {
                flags: r.get(0)?,
                info_size: r.get(1)?,
                primary: r.get(2)?,
                v2: r.get(3)?,
                verification: r.get(4)?,
            })
        })
        .optional()?;
    let Some(Row {
        flags: fl,
        info_size,
        primary,
        v2,
        verification,
    }) = row
    else {
        return Ok(None);
    };
    let verified = match verification {
        Some(v) => v == Verification::Verified.code(),
        None => info_size > 0,
    };
    let partial = fl & flags::FILES_PARTIAL != 0;
    if fl & PRIVACY != 0 || !(partial || (fl & IMPORTED != 0 && !verified)) {
        return Ok(None);
    }
    // Then each swarm hash by its own key: an item a private source
    // reported, a tombstone, a quarantine row.
    let hashes = std::iter::once(&primary).chain(v2.as_ref().filter(|h| **h != primary));
    for h in hashes {
        let excluded = conn
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM unverified_items
                         WHERE network = ?1 AND key = ?2 AND flags & ?3 != 0)
                     OR EXISTS (SELECT 1 FROM tombstones WHERE hash = ?2)
                     OR EXISTS (SELECT 1 FROM quarantine WHERE hash = ?2)",
            )?
            .query_row(params![BT, h, ITEM_PRIVATE], |r| r.get::<_, bool>(0))?;
        if excluded {
            return Ok(None);
        }
    }
    wanted(primary, v2).map(Some)
}
