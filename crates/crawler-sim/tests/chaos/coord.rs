//! The coordinator: the real pipeline (store, writer, funnel accounting,
//! lease authority, remote intake) with the real cluster server on its
//! authority, serving mutual TLS on loopback. As `crates/pipeline/tests/
//! lease_authority.rs` and `remote_intake.rs` wire them; `serve`'s own
//! wiring lives in the binary and is WK-20's harness.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lodestar_cluster::{
    Clock, ClusterServer, Coordinator as Pki0, LeaseAuthority, Pki, ServerConfig, ServerHooks,
    StoredKeys, SystemClock, WorkerId,
};
use lodestar_integrations::SecretStore;
use lodestar_metainfo::InfoHash;
use lodestar_peer_wire::{FailureKind, Fetched};
use lodestar_pipeline::remote::{Clocks, RemoteIntake, RemoteSink, SinkParts, Standing};
use lodestar_pipeline::wire::filter_snapshot::{WireKey, WireKeys};
use lodestar_pipeline::{Pipeline, PipelineConfig};
use lodestar_sources::{BoxFuture, Fetcher, PoolConfig};
use lodestar_store::{Store, StoreConfig};
use tokio::net::TcpListener;

use super::check::{COORDINATOR, FetchRecord};
use super::{DEADLINE, wait_until};

/// The secret store's key, the same across restarts so the cluster CA
/// reloads and the workers' credentials stay valid.
const SECRETS: [u8; 32] = [3; 32];

/// The wire key results are sealed with (WK-8). The real coordinator
/// sends it to its workers; here both sides are handed it.
pub fn wire_key() -> WireKey {
    WireKey::new(1, [7; 32])
}

/// No worker is quarantined or purged.
struct Clean;
impl Standing for Clean {
    fn refuses_late(&self, _: WorkerId) -> bool {
        false
    }
    fn last_purge(&self, _: WorkerId) -> Option<i64> {
        None
    }
}

/// Every node reads the same base clock: no offsets.
struct NoOffset;
impl Clocks for NoOffset {
    fn offset_ms(&self, _: WorkerId) -> i64 {
        0
    }
}

/// The store check before a grant, on a reader of its own.
struct Reader(Mutex<Store>);
impl StoredKeys for Reader {
    fn stored(&self, keys: &[InfoHash]) -> Vec<bool> {
        let r = lock(&self.0);
        keys.iter()
            .map(|k| r.find(k).ok().flatten().is_some())
            .collect()
    }
}

/// The swarm the coordinator's built-in worker fetches from: the keys it
/// gets (leases restored at a restart) come with no peers, and it dials
/// the ones the workers' sightings relay to it. Each fetch is logged.
pub struct Swarm {
    /// Each key's info dict, or `None` for a key whose fetch fails.
    pub torrents: HashMap<InfoHash, Option<Vec<u8>>>,
    pub log: Arc<Mutex<Vec<FetchRecord>>>,
    pub clock: Arc<dyn Clock>,
    pub generation: AtomicU32,
    pub authority: Mutex<Option<Arc<LeaseAuthority>>>,
    /// Fetches the built-in worker made without holding the key's lease:
    /// each fails the seed.
    pub unleased: Mutex<Vec<String>>,
}

impl Fetcher for Swarm {
    fn fetch(
        &self,
        _peer: SocketAddr,
        key: InfoHash,
    ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
        let lease = lock(&self.authority).as_ref().and_then(|a| a.get(&key));
        let token = match lease {
            Some(l) if l.holder == WorkerId::LOCAL => l.token.0,
            other => {
                lock(&self.unleased).push(format!(
                    "the built-in worker fetched {key:?} holding no lease of it (lease {other:?})"
                ));
                other.map_or(0, |l| l.token.0)
            }
        };
        lock(&self.log).push(FetchRecord {
            key,
            node: COORDINATOR,
            token,
            generation: self.generation.load(Ordering::Acquire),
            at_ms: self.clock.now_ms(),
            lost: !self.torrents.get(&key).is_some_and(Option::is_some),
        });
        let info = self.torrents.get(&key).cloned().flatten();
        Box::pin(async move {
            match info {
                Some(info) => Ok(Fetched {
                    info,
                    v2: false,
                    encrypted: false,
                    pex: Vec::new(),
                    client: None,
                }),
                None => Err(FailureKind::Unreachable),
            }
        })
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A count nothing else makes here, as there's no search ([`Coord::written`]).
pub const OWED: u32 = lodestar_pipeline::metric::SEARCHES;

fn owed(db: &Path) -> i64 {
    let counts = (reader(db).rollup(OWED, i64::MIN, i64::MAX)).expect("the rollup");
    counts.iter().map(|c| c.value).sum()
}

pub fn reader(db: &Path) -> Store {
    Store::open_reader(db, StoreConfig::default()).expect("a store reader")
}

fn config() -> PipelineConfig {
    PipelineConfig {
        remote_workers: true,
        // The built-in worker's keys get peers only from relayed hints:
        // with no lookup to wait for, a key with none fails fast.
        pool: PoolConfig {
            lookup_wait: Duration::from_millis(100),
            retry_backoff: Duration::from_millis(10),
            max_attempts: 1,
            ..PoolConfig::default()
        },
        flush_every: Duration::from_millis(50),
        batch_wait: Duration::from_millis(10),
        ..PipelineConfig::default()
    }
}

/// A running coordinator.
pub struct Coord {
    pub db: PathBuf,
    pub pipeline: Pipeline,
    pub server: Arc<ClusterServer>,
    pub addr: SocketAddr,
    serving: tokio::task::JoinHandle<()>,
    /// Kept alive: the server holds it as a trait object.
    _sink: Arc<RemoteSink>,
}

impl Coord {
    pub async fn start(
        dir: &Path,
        clock: Arc<dyn Clock>,
        ttl_secs: i64,
        swarm: Arc<Swarm>,
    ) -> Coord {
        let db = dir.join("lodestar.db");
        let store = Store::open(&db, StoreConfig::default()).expect("the store");
        let pipeline = Pipeline::start_with(config(), store, vec![], swarm.clone())
            .await
            .expect("the pipeline");
        let monitor = pipeline.monitor();
        *lock(&swarm.authority) = Some(monitor.lease_authority().clone());
        let keys = Arc::new(WireKeys::default());
        keys.set(vec![wire_key()]);
        let sink = monitor.remote().sink(SinkParts {
            preparer: Mutex::new(reader(&db).preparer()),
            standing: Arc::new(Clean),
            keys,
            stored: Arc::new(Reader(Mutex::new(reader(&db)))),
            clocks: Arc::new(NoOffset),
            hints_allow_private: false,
        });
        let mut pki_store = Store::open(&db, StoreConfig::default()).expect("the PKI's store");
        let secrets = SecretStore::from_key(&SECRETS);
        let coordinator =
            Pki0::open(&mut pki_store, &secrets, clock.now_secs()).expect("the cluster CA");
        let hooks = ServerHooks {
            authority: monitor.lease_authority().clone(),
            stored: Some(Arc::new(Reader(Mutex::new(reader(&db))))),
            sink: Some(sink.clone()),
            admission: None,
        };
        let config = ServerConfig {
            auto_tick: false,
            lease_ttl_secs: ttl_secs,
            ..ServerConfig::default()
        };
        let pki = Pki {
            coordinator,
            store: pki_store,
            secrets,
        };
        let server = ClusterServer::with_hooks(pki, clock, config, hooks).expect("the server");
        // As `serve` does: keys waiting for a re-grant go to the workers,
        // and the built-in one doesn't take them.
        monitor.remote().serving(Some(&server), false);
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let addr = listener.local_addr().expect("its address");
        let serving = tokio::spawn(server.clone().serve(listener));
        Coord {
            db,
            pipeline,
            server,
            addr,
            serving,
            _sink: sink,
        }
    }

    pub fn authority(&self) -> Arc<LeaseAuthority> {
        self.pipeline.monitor().lease_authority().clone()
    }

    pub fn remote(&self) -> Arc<RemoteIntake> {
        self.pipeline.monitor().remote().clone()
    }

    /// Waits until every count and queue row of what has happened so far is
    /// in the store. The writer takes all it owes at one moment and writes
    /// it in one transaction, so once a count made now is in, so is
    /// everything from before it. Watching the store isn't enough: while the
    /// disk stalls it stands still, and the funnel can reconcile with a find
    /// and its end both missing.
    pub async fn written(&self) -> Result<(), String> {
        let before = owed(&self.db);
        (self.pipeline.monitor().rollups()).add_dim(SystemClock.now_secs(), OWED, 0, 0, 1);
        wait_until("the writer to write what it owes", DEADLINE, || {
            let now = owed(&self.db);
            (now > before, (before, now))
        })
        .await
        .map(drop)
    }

    /// Clean: the server stops its sessions and listener, the pipeline
    /// saves its fetch queue (the remote leases) and flushes.
    pub async fn stop(self) {
        self.remote().serving(None, false);
        self.server.shutdown();
        let _ = self.serving.await;
        drop(
            self.pipeline
                .shutdown()
                .await
                .expect("a clean pipeline stop"),
        );
    }
}
