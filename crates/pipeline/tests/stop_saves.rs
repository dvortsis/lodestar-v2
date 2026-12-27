//! A source that fails at the stop makes the stop unclean, by its id: its
//! state may not be saved (X-stop-clean-on-save-fail). One whose run had
//! already ended before the stop, with an error or a panic, has nothing
//! left to save, and doesn't. Nor does one aborted for overrunning its stop
//! once its saves have landed (X-plugin-panic-status), and a panic says
//! why the source stopped.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use lodestar_metainfo::InfoHash;
use lodestar_peer_wire::{FailureKind, Fetched};
use lodestar_pipeline::{Pipeline, PipelineConfig, STOPPED_UNEXPECTEDLY};
use lodestar_sources::{
    BoxFuture, Consent, Fetcher, Kind, Manifest, Network, PluginError, Priority, Risk, SourceCtx,
    SourcePlugin,
};
use lodestar_store::{Store, StoreConfig};

/// When it fails: as soon as it runs (with an error or a panic), once
/// asked to stop, or never; or it ignores its stop, saying whether its
/// saves at the stop have landed.
#[derive(Clone, Copy)]
enum Fails {
    AtOnce,
    Panics,
    AtStop,
    Never,
    Hangs { saved: bool },
}

struct Failing {
    manifest: Manifest,
    fails: Fails,
}

/// A stop timeout short enough for a test.
fn config() -> PipelineConfig {
    PipelineConfig {
        plugin_stop_timeout: Duration::from_millis(200),
        ..PipelineConfig::default()
    }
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

    fn saved_at_stop(&self) -> bool {
        match self.fails {
            Fails::Hangs { saved } => saved,
            _ => true,
        }
    }

    fn run(&self, mut ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
        let fails = self.fails;
        Box::pin(async move {
            match fails {
                Fails::AtOnce => return Err(PluginError("bind failed".into())),
                Fails::Panics => panic!("a plugin bug"),
                Fails::Hangs { .. } => std::future::pending::<()>().await,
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

/// Only the crawler that stopped by itself says Lodestar isn't healthy: no
/// other source does, however it ends, nor one turned off.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_crawler_that_stopped_by_itself_is_down() {
    for (how, down) in [
        (Fails::AtOnce, true),
        (Fails::Panics, true),
        (Fails::Never, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
        let plugins = vec![
            failing("dht", how),
            failing("prowlarr", Fails::AtOnce),
            failing("arr_webhooks", Fails::Panics),
        ];
        let pipeline =
            Pipeline::start_with(PipelineConfig::default(), store, plugins, Arc::new(NoFetch))
                .await
                .unwrap();
        let find = |id: &str| {
            let all = pipeline.sources();
            all.into_iter().find(|s| s.plugin == id).unwrap()
        };
        until("the others end", || {
            ["prowlarr", "arr_webhooks"]
                .iter()
                .all(|id| find(id).last_error.is_some() && !find(id).running)
        })
        .await;
        until("the crawler is as expected", || find("dht").running != down).await;
        assert_eq!(find("dht").is_down(), down);
        assert!(!find("prowlarr").is_down() && !find("arr_webhooks").is_down());
        // Turned off, it's stopped and not down.
        if !down {
            pipeline.monitor().stop_source(find("dht").id).await;
            let dht = find("dht");
            assert!(dht.enabled && dht.turned_off && !dht.running, "{dht:?}");
            assert!(!dht.is_down());
        }
        pipeline.stop().await.unwrap();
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_source_that_panics_says_it_stopped_unexpectedly() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
    let plugins = vec![
        failing("panicked", Fails::Panics),
        failing("early", Fails::AtOnce),
        failing("fine", Fails::Never),
        failing("purged", Fails::Hangs { saved: false }),
    ];
    let pipeline = Pipeline::start_with(config(), store, plugins, Arc::new(NoFetch))
        .await
        .unwrap();
    let monitor = pipeline.monitor();
    let state = |id: &str| {
        let s = monitor
            .sources()
            .into_iter()
            .find(|s| s.plugin == id)
            .unwrap();
        (s.running, s.last_error)
    };
    until("the panicked source ends", || {
        matches!(state("panicked"), (false, Some(_)))
    })
    .await;
    assert_eq!(
        state("panicked").1.as_deref(),
        Some(STOPPED_UNEXPECTEDLY),
        "the panic's own message is never shown"
    );
    until("the early source ends", || {
        matches!(state("early"), (false, Some(_)))
    })
    .await;
    assert_eq!(state("early").1.as_deref(), Some("bind failed"));
    until("the others run", || state("fine").0 && state("purged").0).await;
    // A purge aborts a source that ignores its stop: not an error.
    let purged = (monitor.sources().into_iter())
        .find(|s| s.plugin == "purged")
        .unwrap()
        .id;
    monitor.stop_source(purged).await;
    assert_eq!(state("fine"), (true, None));
    let stopped = pipeline.stop().await.unwrap();
    assert!(stopped.failed.is_empty(), "{:?}", stopped.failed);
    // The stop joined every task, the aborted one included: its end
    // wrote no error.
    assert_eq!(state("purged"), (false, None));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_timeout_is_clean_only_once_the_source_has_saved() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
    let plugins = vec![
        failing("saved", Fails::Hangs { saved: true }),
        failing("unsaved", Fails::Hangs { saved: false }),
    ];
    let pipeline = Pipeline::start_with(config(), store, plugins, Arc::new(NoFetch))
        .await
        .unwrap();
    let running = || pipeline.sources().iter().all(|s| s.running);
    until("the sources run", running).await;
    let stopped = pipeline.stop().await.unwrap();
    assert_eq!(stopped.failed, ["unsaved"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_dht_has_saved_only_while_no_node_runs() {
    use lodestar_dht::node::Config;
    use lodestar_pipeline::DhtSource;
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state.bin");
    let dht = Arc::new(DhtSource::new(Config {
        bind: vec!["127.0.0.1:0".parse().unwrap()],
        bootstrap: vec![],
        state_path: Some(state.clone()),
        ..Config::default()
    }));
    assert!(dht.saved_at_stop(), "nothing to save before a node starts");
    let store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
    let plugins: Vec<Arc<dyn SourcePlugin>> = vec![dht.clone()];
    // The usual stop timeout: the node gets all of it to save.
    let pipeline =
        Pipeline::start_with(PipelineConfig::default(), store, plugins, Arc::new(NoFetch))
            .await
            .unwrap();
    until("a node runs", || dht.stats().is_some()).await;
    assert!(!dht.saved_at_stop(), "a running node's state isn't saved");
    let stopped = pipeline.stop().await.unwrap();
    assert!(stopped.failed.is_empty(), "{:?}", stopped.failed);
    assert!(state.exists(), "routing state saved");
    assert!(dht.saved_at_stop(), "saved by the node's shutdown");
}

/// A short stop (X-crfix-platform, a Windows console closing) cuts each
/// plugin's wait to its own: two plugins that ignore their stop are
/// aborted after it, not after the configured 15 s each, and count as for
/// any stop that timed out. A longer wait never extends the configured one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_within_cuts_each_plugins_wait_and_never_extends_it() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let hanging = || {
        vec![
            failing("saved", Fails::Hangs { saved: true }),
            failing("unsaved", Fails::Hangs { saved: false }),
        ]
    };
    // (the configured wait, the stop's): each ends well inside 10 s,
    // where the configured 15 s would take 30 s.
    let waits = [
        (
            lodestar_pipeline::PLUGIN_STOP_TIMEOUT,
            Duration::from_millis(200),
        ),
        (Duration::from_millis(200), Duration::from_secs(60)),
    ];
    for (configured, wait) in waits {
        let store = Store::open(&db, StoreConfig::default()).unwrap();
        let config = PipelineConfig {
            plugin_stop_timeout: configured,
            ..PipelineConfig::default()
        };
        let pipeline = Pipeline::start_with(config, store, hanging(), Arc::new(NoFetch))
            .await
            .unwrap();
        let running = || pipeline.sources().iter().all(|s| s.running);
        until("the sources run", running).await;
        let began = std::time::Instant::now();
        let stopped = pipeline.stop_within(wait).await.unwrap();
        assert!(
            began.elapsed() < Duration::from_secs(10),
            "{configured:?}, {wait:?}: took {:?}",
            began.elapsed()
        );
        assert_eq!(stopped.failed, ["unsaved"]);
    }
}

/// A short stop gives every plugin one shared deadline (the runner's
/// review of X-crfix-platform): three plugins that ignore their stop end
/// within one wait, not three in turn, and each counts as timed out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_within_shares_one_deadline_between_plugins() {
    const WAIT: Duration = Duration::from_secs(4);
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
    let plugins = vec![
        failing("one", Fails::Hangs { saved: false }),
        failing("two", Fails::Hangs { saved: false }),
        failing("three", Fails::Hangs { saved: false }),
    ];
    let pipeline =
        Pipeline::start_with(PipelineConfig::default(), store, plugins, Arc::new(NoFetch))
            .await
            .unwrap();
    let running = || pipeline.sources().iter().all(|s| s.running);
    until("the sources run", running).await;
    let began = std::time::Instant::now();
    let stopped = pipeline.stop_within(WAIT).await.unwrap();
    // One wait, with room for a slow runner; three in turn would be 12 s.
    assert!(began.elapsed() < WAIT * 2, "took {:?}", began.elapsed());
    assert_eq!(stopped.failed, ["one", "two", "three"]);
}
