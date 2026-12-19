//! The coordinator: the real pipeline (store, writer, funnel accounting,
//! lease authority, remote intake) with the real cluster server on its
//! authority, serving mutual TLS on loopback. As `crates/pipeline/tests/
//! lease_authority.rs` and `remote_intake.rs` wire them; `serve`'s own
//! wiring lives in the binary and is WK-20's harness.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lodestar_cluster::{
    Clock, ClusterServer, Coordinator as Pki0, LeaseAuthority, Pki, ServerConfig, ServerHooks,
    StoredKeys, WorkerId,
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
        let r = self.0.lock().unwrap_or_else(|e| e.into_inner());
        keys.iter()
            .map(|k| r.find(k).ok().flatten().is_some())
            .collect()
    }
}

/// The built-in worker's fetcher. Keys it gets (leases restored at a
/// restart) come with no peers and no node runs a DHT, so it is never
/// asked; if it were, the fetch fails.
struct NoPeers;
impl Fetcher for NoPeers {
    fn fetch(
        &self,
        _peer: SocketAddr,
        _key: InfoHash,
    ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
        Box::pin(async { Err(FailureKind::Unreachable) })
    }
}

pub fn reader(db: &Path) -> Store {
    Store::open_reader(db, StoreConfig::default()).expect("a store reader")
}

fn config() -> PipelineConfig {
    PipelineConfig {
        remote_workers: true,
        // Keys the built-in worker gets have no peers: lost at once, not
        // after the default 30 s lookup wait.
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
    pub async fn start(dir: &Path, clock: Arc<dyn Clock>, ttl_secs: i64) -> Coord {
        let db = dir.join("lodestar.db");
        let store = Store::open(&db, StoreConfig::default()).expect("the store");
        let pipeline = Pipeline::start_with(config(), store, vec![], Arc::new(NoPeers))
            .await
            .expect("the pipeline");
        let monitor = pipeline.monitor();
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

    pub fn authority(&self) -> &Arc<LeaseAuthority> {
        self.pipeline.monitor().lease_authority()
    }

    pub fn remote(&self) -> &Arc<RemoteIntake> {
        self.pipeline.monitor().remote()
    }

    /// Clean: the server stops its sessions and listener, the pipeline
    /// saves its fetch queue (the remote leases) and flushes.
    pub async fn stop(self) {
        self.server.shutdown();
        let _ = self.serving.await;
        drop(self.pipeline.shutdown().await.expect("a clean pipeline stop"));
    }
}
