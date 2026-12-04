//! A plugin's panic is logged once, when it happens (`pipeline.source_failed`),
//! and not again at the stop (X-plugin-panic-status). A binary of its own:
//! the events' counters are the process's, so no other test may move them.

use std::net::SocketAddr;
use std::sync::Arc;

use lodestar_metainfo::InfoHash;
use lodestar_peer_wire::{FailureKind, Fetched};
use lodestar_pipeline::log_events::{SOURCE_FAILED, SOURCE_STOP_FAILED};
use lodestar_pipeline::{Pipeline, PipelineConfig, STOPPED_UNEXPECTEDLY};
use lodestar_sources::{
    BoxFuture, Consent, Fetcher, Kind, Manifest, Network, PluginError, Priority, Risk, SourceCtx,
    SourcePlugin,
};
use lodestar_store::{Store, StoreConfig};

struct Panics(Manifest);

impl SourcePlugin for Panics {
    fn manifest(&self) -> &Manifest {
        &self.0
    }

    fn run(&self, _ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
        Box::pin(async { panic!("a plugin bug") })
    }
}

struct NoFetch;

impl Fetcher for NoFetch {
    fn fetch(
        &self,
        _peer: SocketAddr,
        _key: InfoHash,
    ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
        Box::pin(async { Err(FailureKind::Refused) })
    }
}

/// Polls `done` every 25 ms for at most 20 s.
async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !done() {
        assert!(std::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_panic_is_logged_once() {
    let failed = SOURCE_FAILED::EVENT.count();
    let stop_failed = SOURCE_STOP_FAILED::EVENT.count();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
    let plugin: Arc<dyn SourcePlugin> = Arc::new(Panics(Manifest {
        id: "panicked",
        name: "panicked",
        version: "1",
        kinds: &[Kind::Discovery],
        networks: &[Network::Bt],
        endpoints: &[],
        risk: Risk::High,
        consent: Consent::None,
        default_priority: Priority::Low,
        enabled_by_default: true,
        always_adult: false,
        finds_private: false,
    }));
    let pipeline = Pipeline::start_with(
        PipelineConfig::default(),
        store,
        vec![plugin],
        Arc::new(NoFetch),
    )
    .await
    .unwrap();
    until("the panic's reason", || {
        pipeline.sources()[0].last_error.as_deref() == Some(STOPPED_UNEXPECTEDLY)
    })
    .await;
    assert!(!pipeline.sources()[0].running);
    let stopped = pipeline.stop().await.unwrap();
    assert!(stopped.failed.is_empty(), "it ended long before the stop");
    assert_eq!(
        SOURCE_FAILED::EVENT.count() - failed,
        1,
        "logged when it panicked"
    );
    assert_eq!(
        SOURCE_STOP_FAILED::EVENT.count() - stop_failed,
        0,
        "not again at the stop"
    );
}
