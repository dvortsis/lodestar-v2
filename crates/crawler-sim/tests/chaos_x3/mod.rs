//! M8-CHAOS-3's helpers (architecture §19.8, §18.9): the fleet's shares,
//! revocation, what a worker can reach, and re-verification, each under a
//! seeded plan of faults, on M8-CHAOS-1's coordinator, workers and relays.
//!
//! - [`fleet`]: politeness, failover and companions, on the real planner;
//! - [`revoke`]: a worker revoked at every kind of moment;
//! - [`hostile`]: a worker with a good certificate that breaks the
//!   protocol;
//! - [`reverify`]: honest and lying workers under kills and cuts;
//! - [`state`]: the whole store and lease table, to compare.
//!
//! Every plan is a pure function of its seed, base time moves only on a
//! step, and every wait is on a condition with a deadline
//! ([`chaos::DEADLINE`]).

pub mod fleet;
pub mod hostile;
pub mod reverify;
pub mod revoke;
pub mod state;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex, MutexGuard};

use lodestar_cluster::{Clock, ClusterServer, JoinToken, ManualClock, SystemClock};
use lodestar_metainfo::Info;
use lodestar_store::{Prepared, Store, StoreConfig};

use super::chaos;
use chaos::coord::{Coord, Swarm};
use chaos::relay::Relay;
use chaos::worker::Worker;

/// §19.3's lease TTL, the server's default.
const TTL_SECS: i64 = 600;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A folder removed on drop.
pub struct Folder(pub PathBuf);

impl Folder {
    pub fn new(name: &str) -> Folder {
        let p = std::env::temp_dir().join(format!(
            "lodestar-chaos-x3-{}-{name}-{}",
            std::process::id(),
            SystemClock.now_ms()
        ));
        std::fs::create_dir_all(&p).expect("a scratch folder");
        Folder(p)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An info dict and the torrent prepared from it.
#[derive(Clone)]
pub struct Key {
    pub raw: Vec<u8>,
    pub torrent: Prepared,
}

fn prepared(prep: &Store, raw: Vec<u8>) -> Key {
    let info = Info::parse(&raw).expect("an info dict");
    let torrent = (prep.preparer().prepare(&info, Some(&raw))).expect("a prepared torrent");
    Key { raw, torrent }
}

/// `n` single-file torrents, named after `what`, so each is distinct.
fn keys(prep: &Store, what: &str, n: usize) -> Vec<Key> {
    (0..n)
        .map(|i| {
            let name = format!("Chaos {what} Key {i:03}.mkv");
            let raw = format!(
                "d6:lengthi{}e4:name{}:{name}12:piece lengthi1048576e6:pieces20:{}e",
                1_048_576 * (i + 1),
                name.len(),
                "\0".repeat(20)
            );
            prepared(prep, raw.into_bytes())
        })
        .collect()
}

fn prep(dir: &Folder) -> Store {
    Store::open(dir.0.join("prep.db"), StoreConfig::default()).expect("a store")
}

/// M8-CHAOS-1's coordinator, on base time that starts now.
struct Base {
    dir: Folder,
    clock: Arc<ManualClock>,
    swarm: Arc<Swarm>,
    coord: Option<Coord>,
}

impl Base {
    async fn start(name: &str, keys: &[Key]) -> Base {
        let dir = Folder::new(name);
        let clock = Arc::new(ManualClock::starting_now());
        let swarm = Arc::new(Swarm {
            torrents: (keys.iter())
                .map(|k| (k.torrent.info_hash, Some(k.raw.clone())))
                .collect::<HashMap<_, _>>(),
            log: Arc::default(),
            clock: clock.clone(),
            generation: AtomicU32::new(0),
            authority: Mutex::new(None),
            unleased: Mutex::new(Vec::new()),
        });
        let mut b = Base {
            dir,
            clock,
            swarm,
            coord: None,
        };
        b.open().await;
        b
    }

    async fn open(&mut self) {
        let c = Coord::start(
            &self.dir.0,
            self.clock.clone(),
            TTL_SECS,
            self.swarm.clone(),
        )
        .await;
        self.coord = Some(c);
    }

    /// A clean stop, a second of base time, and a new start.
    async fn restart(&mut self) {
        self.coord.take().expect("a coordinator").stop().await;
        self.clock.advance(std::time::Duration::from_secs(1));
        self.open().await;
    }

    fn coord(&self) -> &Coord {
        self.coord.as_ref().expect("a coordinator")
    }

    fn server(&self) -> &Arc<ClusterServer> {
        &self.coord().server
    }

    async fn token(&self, name: &str) -> JoinToken {
        token(self.server(), name).await
    }

    async fn worker(&self, i: usize) -> Result<Worker, String> {
        let token = self.token(&format!("chaos-{i}")).await;
        let relay = Relay::start(self.coord().addr).await;
        Worker::join(i, token, relay, self.clock.clone()).await
    }

    async fn stop(mut self) {
        self.coord.take().expect("a coordinator").stop().await;
    }
}

async fn token(server: &ClusterServer, name: &str) -> JoinToken {
    let t = server.create_join_token(name).await.expect("a join token");
    JoinToken::parse(&t.expose()).expect("its text")
}

/// `Err(why())` unless `ok`.
fn ensure(ok: bool, why: impl FnOnce() -> String) -> Result<(), String> {
    if ok { Ok(()) } else { Err(why()) }
}

/// Fetches every lease `w` holds, reports the results and waits until
/// each is stored: a coordinator that stops before then forgets it, and the
/// worker has dropped it (M8-CHAOS-2's `STRANDED`). A key is fetched only under a lease the coordinator
/// has for this worker, and only while it isn't stored.
async fn work(b: &Base, w: &Worker, known: &[Key]) -> Result<(), String> {
    let held = w.take_held();
    let authority = b.coord().authority();
    let store = chaos::coord::reader(&b.coord().db);
    let mut fetched = Vec::new();
    for (key, token) in held {
        let hash = lodestar_metainfo::InfoHash(key);
        let lease = authority.current(&hash, lodestar_cluster::Token(token));
        ensure(lease.is_some_and(|l| l.holder == w.id), || {
            format!("worker {} would fetch {hash:?} without its lease", w.index)
        })?;
        let stored = store.find(&hash).expect("a lookup").is_some();
        ensure(!stored, || {
            format!("worker {} would fetch {hash:?} again", w.index)
        })?;
        let torrent = (known.iter())
            .find(|k| k.torrent.info_hash == hash)
            .map(|k| k.torrent.clone())
            .ok_or_else(|| format!("worker {} holds an unknown key", w.index))?;
        fetched.push((key, token, torrent));
    }
    let hashes: Vec<_> = (fetched.iter())
        .map(|f| lodestar_metainfo::InfoHash(f.0))
        .collect();
    w.report(fetched, Vec::new(), false).await;
    accepted(w).await?;
    stored(&b.coord().db, &hashes).await
}

/// Waits until every key in `hashes` is stored.
async fn stored(
    db: &std::path::Path,
    hashes: &[lodestar_metainfo::InfoHash],
) -> Result<(), String> {
    let store = chaos::coord::reader(db);
    chaos::wait_until("the results to be stored", chaos::DEADLINE, || {
        let n = (hashes.iter())
            .filter(|h| store.find(h).expect("a lookup").is_some())
            .count();
        (n == hashes.len(), n)
    })
    .await
    .map(drop)
}

/// Waits until every batch `w` has sent is accepted; one refused for now
/// goes again.
async fn accepted(w: &Worker) -> Result<(), String> {
    let start = std::time::Instant::now();
    loop {
        let refused = w.state().refused;
        chaos::wait_until("the results' answers", chaos::DEADLINE, || {
            let s = w.state();
            let done = s.outbox.is_empty() && s.reporting == 0;
            (done || s.refused > refused || s.ended, s.outbox.len())
        })
        .await?;
        if w.state().outbox.is_empty() {
            return Ok(());
        }
        ensure(!w.state().ended, || {
            format!("worker {}'s session ended", w.index)
        })?;
        ensure(start.elapsed() < chaos::DEADLINE, || {
            format!("worker {}'s results kept being refused", w.index)
        })?;
        w.resend().await;
    }
}

/// The honest workers do everything left, then: nothing is in flight, the
/// funnel reconciles, and each of `found` was harvested once and has at
/// most one row, as many as the store counts. At most `may_lose` were lost:
/// every other one is stored.
async fn finish(
    b: &Base,
    honest: &[Worker],
    known: &[Key],
    found: usize,
    may_lose: i64,
) -> Result<(), String> {
    let coord = b.coord();
    let start = std::time::Instant::now();
    loop {
        for w in honest {
            work(b, w, known).await?;
        }
        let a = coord.authority();
        if a.len() + a.pending() == 0 {
            break;
        }
        ensure(start.elapsed() < chaos::DEADLINE, || {
            format!("{} held and {} waiting at the end", a.len(), a.pending())
        })?;
        b.server().tick().await;
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let a = coord.authority();
    let f = chaos::wait_until("the funnel to reconcile", chaos::DEADLINE, || {
        let f = chaos::check::Funnel::read(&coord.db, &a);
        (f.reconciles() && f.harvested == found as i64, f)
    })
    .await?;
    let store = chaos::coord::reader(&coord.db);
    let rows = (known.iter())
        .filter(|k| {
            store
                .find(&k.torrent.info_hash)
                .expect("a lookup")
                .is_some()
        })
        .count();
    ensure(f.stored == rows as i64 && f.late == 0, || {
        format!("{rows} rows for {f:?}")
    })?;
    ensure(f.lost <= may_lose, || {
        format!("{} keys lost, not at most {may_lose}: {f:?}", f.lost)
    })
}
