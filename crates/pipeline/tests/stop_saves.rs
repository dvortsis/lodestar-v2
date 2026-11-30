//! A source that fails at the stop makes the stop unclean, by its id: its
//! state may not be saved (X-stop-clean-on-save-fail). One whose run had
//! already ended before the stop, with an error or a panic, has nothing
//! left to save, and doesn't.

use std::net::SocketAddr;
use std::sync::Arc;

use lodestar_metainfo::InfoHash;
use lodestar_peer_wire::{FailureKind, Fetched};
use lodestar_pipeline::{Pipeline, PipelineConfig};
use lodestar_sources::{
    BoxFuture, Consent, Fetcher, Kind, Manifest, Network, PluginError, Priority, Risk, SourceCtx,
    SourcePlugin,
};
use lodestar_store::{Store, StoreConfig};

/// When it fails: as soon as it runs (with an error or a panic), or once
/// asked to stop.
#[derive(Clone, Copy)]
enum Fails {
    AtOnce,
    Panics,
    AtStop,
    Never,
}

struct Failing {
    manifest: Manifest,
    fails: Fails,
}

fn failing(id: &'static str, fails: Fails) -> Arc<dyn SourcePlugin> {
    Arc::new(Failing {
        manifest: Manifest {
            id,
            name: id,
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
        },
        fails,
    })
}

impl SourcePlugin for Failing {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn run(&self, mut ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
        let fails = self.fails;
        Box::pin(async move {
            match fails {
                Fails::AtOnce => return Err(PluginError("bind failed".into())),
                Fails::Panics => panic!("a plugin bug"),
                _ => {}
            }
            ctx.shutdown.requested().await;
            match fails {
                Fails::AtStop => Err(PluginError("saving state failed".into())),
                _ => Ok(()),
            }
        })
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
async fn only_a_source_that_fails_at_the_stop_makes_it_unclean() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
    let plugins = vec![
        failing("early", Fails::AtOnce),
        failing("panicked", Fails::Panics),
        failing("late", Fails::AtStop),
        failing("fine", Fails::Never),
    ];
    let pipeline =
        Pipeline::start_with(PipelineConfig::default(), store, plugins, Arc::new(NoFetch))
            .await
            .unwrap();
    let state = |id: &str| {
        let s = pipeline
            .sources()
            .into_iter()
            .find(|s| s.plugin == id)
            .unwrap();
        (s.running, s.last_error)
    };
    until("the early source ends", || {
        matches!(state("early"), (false, Some(_)))
    })
    .await;
    // A panic ends its run too, and reads as not running.
    until("the panicked source ends", || !state("panicked").0).await;
    until("the others run", || state("late").0 && state("fine").0).await;
    let stopped = pipeline.stop().await.unwrap();
    assert_eq!(stopped.failed, ["late"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_records_no_stop_event_when_a_source_fails_at_the_stop() {
    use lodestar_pipeline::event::{START, STOP};
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    for (fails, unclean) in [(Fails::AtStop, true), (Fails::Never, false)] {
        let store = Store::open(&db, StoreConfig::default()).unwrap();
        let plugins = vec![failing("late", fails)];
        let pipeline =
            Pipeline::start_with(PipelineConfig::default(), store, plugins, Arc::new(NoFetch))
                .await
                .unwrap();
        let running = || pipeline.sources().iter().all(|s| s.running);
        until("the source runs", running).await;
        let store = pipeline.shutdown().await.unwrap();
        assert_eq!(store.stopped_uncleanly(START, STOP).unwrap(), unclean);
    }
}
