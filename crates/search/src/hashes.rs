//! Info hashes to torrent ids, from the store (v10, X-index-bytes).
//!
//! The index holds no info-hash terms since v10: `hash:` compiles to the
//! ids SQLite's own hash indexes give, and `sig:<info hash>` finds its
//! reference torrent the same way. An older index serving during the
//! rebuild still answers from its own `hash` terms, and looks nothing up.
//!
//! - **One look-up per compile,** for every hash in the query together.
//! - **Every row a hash names:** its own (v1, or the truncated v2 hash of
//!   a pure v2 torrent) and any other torrent's truncated v2 hash. Two
//!   rows can share a hash that way, and the index matched both.
//! - **A torrent that isn't served** (`flags::UNSERVED`) **reads as not
//!   stored,** as the index, which drops it, has it.
//! - **A hash that isn't stored matches nothing.** A store that can't be
//!   read is an error, never an empty answer: a filter rule or an alert
//!   must not take a failure for "no match".
//! - **Resolved when the query is compiled,** which every search, alert
//!   run and live count does afresh, after taking its snapshot where it
//!   has one. So a torrent stored later is found by the next run. A lease
//!   keeps its resolution with its snapshot, and its later passes reuse
//!   it ([`Resolved`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use lodestar_store::open::{Access, open_file};
use lodestar_store::rusqlite::{self, Connection};
use lodestar_store::{Store, StoreConfig};

use crate::cancel::CancelToken;
use crate::index::{Error, Result};
use crate::query::Node;

/// A 20-byte swarm hash.
pub type Hash = [u8; 20];

/// The ids each looked-up hash names, sorted; none for one that isn't
/// stored.
pub type Resolved = BTreeMap<Hash, Vec<u64>>;

/// Where an index's `hash:` clauses are resolved.
pub trait HashIds: Send + Sync {
    /// Every torrent id stored under each of `hashes`, looked up together.
    /// A hash that isn't stored may be left out. Stops with `cancel`.
    fn ids(&self, hashes: &[Hash], cancel: &CancelToken) -> Result<Resolved>;
}

/// How long one wait for a busy database lasts before the search's token
/// is checked again.
const BUSY_STEP: Duration = Duration::from_millis(20);
/// How long a look-up waits for a busy database in all, when nothing else
/// stops it: as long as every other store connection does.
const BUSY_LIMIT: Duration = Duration::from_secs(5);
/// Idle connections kept: one per search running at once, usually.
const IDLE: usize = 4;
/// Hashes bound in one statement. A parsed query has at most
/// [`crate::query::MAX_CLAUSES`]; only a stored node can hold more.
const PER_STATEMENT: usize = 256;

/// The store file's hashes, over read-only connections of its own: a
/// look-up never waits for another search's, nor for the writer (WAL).
pub struct StoreHashes {
    path: PathBuf,
    idle: Mutex<Vec<Connection>>,
}

impl StoreHashes {
    /// Opens the store as every reader does, and the first connection, so
    /// one that can't be read fails here and not at the first search.
    pub fn open(path: &Path, config: StoreConfig) -> Result<StoreHashes> {
        // Checks what a later connection doesn't: that the schema is this
        // build's.
        drop(Store::open_reader(path, config)?);
        let s = StoreHashes {
            path: path.to_path_buf(),
            idle: Mutex::default(),
        };
        // Nothing can stop this one, and a store that's busy for a moment
        // mustn't fail the start: it waits as long as a look-up does.
        let first = open_file(path, Access::ReadOnly, BUSY_LIMIT)?;
        first
            .busy_timeout(BUSY_STEP)
            .map_err(lodestar_store::Error::from)?;
        s.put_back(first);
        Ok(s)
    }

    /// A connection that waits at most [`BUSY_STEP`] at a time, from its
    /// first read on.
    fn connect(&self) -> Result<Connection> {
        Ok(open_file(&self.path, Access::ReadOnly, BUSY_STEP)?)
    }

    fn put_back(&self, conn: Connection) {
        let mut idle = self.idle.lock().unwrap_or_else(PoisonError::into_inner);
        if idle.len() < IDLE {
            idle.push(conn);
        }
    }
}

impl std::fmt::Debug for StoreHashes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreHashes").finish_non_exhaustive()
    }
}

impl HashIds for StoreHashes {
    fn ids(&self, hashes: &[Hash], cancel: &CancelToken) -> Result<Resolved> {
        let held = self
            .idle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop();
        let until = Instant::now() + BUSY_LIMIT;
        // An idle connection, else a new one, whose open can meet a busy
        // database too.
        let mut conn = held;
        loop {
            cancel.check()?;
            let read = match &conn {
                Some(c) => lookup(c, hashes),
                None => match self.connect() {
                    Ok(c) => {
                        conn = Some(c);
                        continue;
                    }
                    Err(e) => Err(e),
                },
            };
            match read {
                Ok(ids) => {
                    conn.into_iter().for_each(|c| self.put_back(c));
                    return Ok(ids);
                }
                // Each try already waited `BUSY_STEP`.
                Err(Error::Store(e)) if e.is_busy() && Instant::now() < until => {}
                // The connection isn't kept: the next look-up opens anew.
                Err(e) => return Err(e),
            }
        }
    }
}

/// One shared connection, for an index over a store held in memory
/// (tests, tools).
impl HashIds for Mutex<Store> {
    fn ids(&self, hashes: &[Hash], cancel: &CancelToken) -> Result<Resolved> {
        cancel.check()?;
        let store = self.lock().unwrap_or_else(PoisonError::into_inner);
        lookup(store.connection(), hashes)
    }
}

/// Fixed answers, for tests that write raw documents.
impl HashIds for Resolved {
    fn ids(&self, hashes: &[Hash], _: &CancelToken) -> Result<Resolved> {
        Ok(hashes
            .iter()
            .filter_map(|h| Some((*h, self.get(h)?.clone())))
            .collect())
    }
}

/// The statement for `n` hashes, each bound once: a seek per hash in
/// `info_hash`'s index and in `torrents_v2`.
fn sql(n: usize) -> String {
    let marks = (1..=n)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let served = format!("flags & {} = 0", lodestar_store::flags::UNSERVED);
    format!(
        "SELECT info_hash, id FROM torrents WHERE info_hash IN ({marks}) AND {served}
         UNION ALL
         SELECT substr(info_hash_v2, 1, 20), id FROM torrents
         WHERE info_hash_v2 IS NOT NULL AND substr(info_hash_v2, 1, 20) IN ({marks})
             AND {served}"
    )
}

fn lookup(conn: &Connection, hashes: &[Hash]) -> Result<Resolved> {
    let mut out = Resolved::new();
    let read = |out: &mut Resolved| -> rusqlite::Result<()> {
        for some in hashes.chunks(PER_STATEMENT) {
            let mut stmt = conn.prepare_cached(&sql(some.len()))?;
            let mut rows = stmt.query(rusqlite::params_from_iter(some.iter().map(|h| &h[..])))?;
            while let Some(row) = rows.next()? {
                let (hash, id): (Hash, i64) = (row.get(0)?, row.get(1)?);
                if let Ok(id) = u64::try_from(id) {
                    out.entry(hash).or_default().push(id);
                }
            }
        }
        Ok(())
    };
    read(&mut out).map_err(lodestar_store::Error::from)?;
    for ids in out.values_mut() {
        ids.sort_unstable();
        ids.dedup();
    }
    Ok(out)
}

/// Every info hash `node` names, in `hash:` and `sig:<info hash>` clauses,
/// each once.
pub(crate) fn named(node: &Node) -> Vec<Hash> {
    fn walk(n: &Node, out: &mut Vec<Hash>) {
        let hash = match n {
            Node::Hash { hash } => crate::compile::hex20(hash),
            Node::Sig { sig } => crate::compile::hex20(sig),
            Node::And { of } | Node::Or { of } => {
                of.iter().for_each(|n| walk(n, out));
                None
            }
            Node::Not { of } | Node::File { of } => {
                walk(of, out);
                None
            }
            _ => None,
        };
        out.extend(hash);
    }
    let mut out = Vec::new();
    walk(node, &mut out);
    out.sort_unstable();
    out.dedup();
    out
}

/// Resolves every hash `node` names: from `kept` (a lease's), and the rest
/// in one look-up. An index with no source ([`HashIds`]) can't answer.
pub(crate) fn resolve(
    node: &Node,
    source: Option<&Arc<dyn HashIds>>,
    kept: Option<&Resolved>,
    cancel: &CancelToken,
) -> Result<Resolved> {
    let mut out = Resolved::new();
    let mut left = Vec::new();
    for h in named(node) {
        match kept.and_then(|k| k.get(&h)) {
            Some(ids) => {
                out.insert(h, ids.clone());
            }
            None => left.push(h),
        }
    }
    if left.is_empty() {
        return Ok(out);
    }
    let mut found = source.ok_or(Error::NoHashes)?.ids(&left, cancel)?;
    // One that isn't stored is kept as such, so a lease's later passes
    // read the same answer.
    out.extend(left.into_iter().map(|h| {
        let ids = found.remove(&h).unwrap_or_default();
        (h, ids)
    }));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every hash is a seek, never a scan, in both of its indexes.
    #[test]
    fn a_look_up_seeks() {
        let store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let plan: Vec<String> = store
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {}", sql(3)))
            .unwrap()
            .query_map([[0u8; 20]; 3], |r| r.get(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let seeks = plan.iter().filter(|s| s.starts_with("SEARCH")).count();
        assert_eq!(seeks, 2, "{plan:?}");
        assert!(!plan.iter().any(|s| s.starts_with("SCAN")), "{plan:?}");
        assert!(plan.iter().any(|s| s.contains("torrents_v2")), "{plan:?}");
    }

    /// More hashes than one statement binds.
    #[test]
    fn many_hashes_take_a_few_statements() {
        let store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let hashes: Vec<Hash> = (0..PER_STATEMENT * 2 + 1)
            .map(|i| {
                let mut h = [0u8; 20];
                h[..8].copy_from_slice(&(i as u64).to_be_bytes());
                h
            })
            .collect();
        assert!(lookup(store.connection(), &hashes).unwrap().is_empty());
    }

    #[test]
    fn a_querys_hashes_are_named_once_wherever_they_are() {
        let (a, b) = ("ab".repeat(20), "cd".repeat(20));
        let q = format!("x (hash:{a} | -sig:{b}) hash:{a} sig:0123456789abcdef");
        assert_eq!(named(&crate::parse(&q).unwrap()), [[0xab; 20], [0xcd; 20]]);
        assert!(named(&crate::parse("x size:>1").unwrap()).is_empty());
    }
}
