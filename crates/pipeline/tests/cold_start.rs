//! A start doesn't wait for the have-filter (X-healthz-cold-start), and
//! nothing reads it as complete before it is: the fill is held here
//! between its scan and its mark, so
//! the pipeline is up, the intake waits, the filter answers "stored" to
//! every hash, and no key reaches the fetcher. Once the fill is let go,
//! the stored hash is a rediscovery, never fetched, and a new key is
//! fetched, only ever with the filter filled. The start-up count is held
//! the same way, before it, to see it unknown until it lands
//! (X-healthz-count-async).

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::{Info, InfoHash};
use lodestar_peer_wire::{FailureKind, Fetched};
use lodestar_pipeline::{FillGate, Monitor, Pipeline, PipelineConfig};
use lodestar_sources::{
    BoxFuture, Consent, Fetcher, Found, Kind, Manifest, Network, PluginError, Priority, Risk,
    SourceCtx, SourcePlugin,
};
use lodestar_store::{NewTorrent, Store, StoreConfig};
use tokio::sync::mpsc;

/// A source the test drives through a channel.
struct Scripted {
    manifest: Manifest,
    rx: Mutex<Option<mpsc::Receiver<Found>>>,
}

impl SourcePlugin for Scripted {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn run(&self, mut ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
        let mut rx = self.rx.lock().unwrap().take().expect("run once");
        Box::pin(async move {
            loop {
                tokio::select! {
                    _ = ctx.shutdown.requested() => return Ok(()),
                    Some(f) = rx.recv() => {
                        ctx.emitter.emit(f).await.map_err(|_| PluginError("closed".into()))?;
                    }
                }
            }
        })
    }
}

fn scripted() -> (Arc<Scripted>, mpsc::Sender<Found>) {
    let (tx, rx) = mpsc::channel(64);
    let s = Scripted {
        manifest: Manifest {
            id: "feed",
            name: "feed",
            version: "1",
            kinds: &[Kind::Discovery],
            networks: &[Network::Bt],
            endpoints: &[],
            risk: Risk::Low,
            consent: Consent::None,
            default_priority: Priority::Normal,
            enabled_by_default: true,
            always_adult: false,
            finds_private: false,
        },
        rx: Mutex::new(Some(rx)),
    };
    (Arc::new(s), tx)
}

/// Records each key it's asked for, and whether the have-filter was
/// filled when it was; fetches nothing.
#[derive(Default)]
struct Recording {
    monitor: OnceLock<Monitor>,
    asked: Mutex<Vec<(InfoHash, bool)>>,
}

struct Fetch(Arc<Recording>);

impl Fetcher for Fetch {
    fn fetch(
        &self,
        _peer: SocketAddr,
        key: InfoHash,
    ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
        let filled = self.0.monitor.get().is_some_and(|m| m.have().is_filled());
        self.0.asked.lock().unwrap().push((key, filled));
        Box::pin(async { Err(FailureKind::Refused) })
    }
}

/// A gate the fill thread waits at until the test opens it.
#[derive(Default)]
struct Gate {
    entered: AtomicBool,
    open: Mutex<bool>,
    opened: Condvar,
}

impl Gate {
    fn pass(&self) {
        self.entered.store(true, Ordering::SeqCst);
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.opened.wait(open).unwrap();
        }
    }

    fn release(&self) {
        *self.open.lock().unwrap() = true;
        self.opened.notify_all();
    }
}

/// Opens the gate when dropped, so a failed assertion doesn't leave the
/// fill thread waiting, and the runtime's shutdown with it.
struct OpenOnDrop(Arc<Gate>);

impl Drop for OpenOnDrop {
    fn drop(&mut self) {
        self.0.release();
    }
}

/// Polls until a 10 s deadline (standards §2).
async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !f() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn stored_info() -> Info {
    let mut d = BTreeMap::new();
    d.insert(b"length".to_vec(), OwnedValue::Int(1_000));
    d.insert(
        b"name".to_vec(),
        OwnedValue::from("stored before the start"),
    );
    d.insert(b"piece length".to_vec(), OwnedValue::Int(1 << 18));
    d.insert(b"pieces".to_vec(), OwnedValue::Bytes(vec![7; 20]));
    Info::parse(&to_vec(&OwnedValue::Dict(d))).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_start_doesnt_wait_for_the_fill_and_nothing_is_admitted_before_it() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let info = stored_info();
    let stored = info.v1.unwrap();
    {
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        let src = store.register_source("importer", "1", 0).unwrap();
        store
            .insert(&[NewTorrent {
                info: &info,
                raw_info: None,
                discovered_at: 1_600_000_000,
                metadata_at: 1_600_000_000,
                extra_flags: 0,
                source: src,
            }])
            .unwrap();
    }
    let fresh = InfoHash([0x42; 20]);

    let gate = Arc::new(Gate::default());
    let _open = OpenOnDrop(gate.clone());
    let config = PipelineConfig {
        fill_gate: Some(FillGate::new({
            let gate = gate.clone();
            move || gate.pass()
        })),
        batch_wait: Duration::from_millis(20),
        flush_every: Duration::from_millis(100),
        ..PipelineConfig::default()
    };
    let (source, feed) = scripted();
    let fetcher = Arc::new(Recording::default());
    let store = Store::open(&db, StoreConfig::default()).unwrap();
    // Returns with the fill held: the start doesn't wait for it.
    let pipeline = Pipeline::start_with(
        config,
        store,
        vec![source],
        Arc::new(Fetch(fetcher.clone())),
    )
    .await
    .unwrap();
    let m = pipeline.monitor();
    assert!(fetcher.monitor.set(m.clone()).is_ok());
    until("the fill to reach its gate", || {
        gate.entered.load(Ordering::SeqCst)
    })
    .await;

    // Held: not filled, and it answers "stored" to every hash, even one
    // the bloom has never seen, and never asks for a rebuild.
    let have = m.have();
    assert!(!have.is_filled());
    assert!(have.contains(&fresh) && have.contains(&stored));
    assert!(!have.is_full());

    // Both keys are sent while the fill is held. The intake is parked on
    // the fill before it reads one: an intake that didn't wait would
    // never be counted here, and this would time out.
    for key in [stored, fresh] {
        feed.send(Found::key(key, 0).with_peers(vec!["127.0.0.1:6881".parse().unwrap()]))
            .await
            .unwrap();
    }
    until("the intake to wait for the fill", || have.waiting() >= 1).await;
    assert_eq!(m.intake_stats().received.load(Ordering::Relaxed), 0);
    assert!(fetcher.asked.lock().unwrap().is_empty());

    gate.release();
    until("the fill to finish", || have.is_filled()).await;
    assert!(have.contains(&stored));
    assert!(!have.contains(&fresh));
    until("both keys through the intake", || {
        m.intake_stats().received.load(Ordering::Relaxed) == 2
    })
    .await;
    until("the new key to be fetched", || {
        fetcher
            .asked
            .lock()
            .unwrap()
            .iter()
            .any(|(k, _)| *k == fresh)
    })
    .await;
    assert_eq!(m.intake_stats().known.load(Ordering::Relaxed), 1);
    let asked = fetcher.asked.lock().unwrap().clone();
    assert!(
        asked.iter().all(|(k, filled)| *k != stored && *filled),
        "fetched a stored key, or before the fill: {asked:?}"
    );
    drop(feed);
    pipeline.shutdown().await.unwrap();
}

/// The id bound holds the count, and a start over a file store fills
/// the filter completely.
#[tokio::test]
async fn the_bound_holds_the_count_and_the_filter_is_filled() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    assert_eq!(store.torrent_bound().unwrap(), 0);
    let info = stored_info();
    let src = store.register_source("importer", "1", 0).unwrap();
    store
        .insert(&[NewTorrent {
            info: &info,
            raw_info: None,
            discovered_at: 1_600_000_000,
            metadata_at: 1_600_000_000,
            extra_flags: 0,
            source: src,
        }])
        .unwrap();
    let bound = store.torrent_bound().unwrap();
    assert!(bound >= store.count().unwrap());
    let pipeline = Pipeline::start_with(
        PipelineConfig::default(),
        store,
        Vec::new(),
        Arc::new(Fetch(Arc::default())),
    )
    .await
    .unwrap();
    let m = pipeline.monitor();
    tokio::time::timeout(Duration::from_secs(10), m.have().filled())
        .await
        .expect("filled within 10 s");
    assert!(m.have().contains(&info.v1.unwrap()));
    pipeline.shutdown().await.unwrap();
}

/// The start-up count runs on the fill thread (X-healthz-count-async):
/// held before it, the pipeline is up and the count reads as unknown,
/// never as 0 or a partial number; let go, it's exact, and the filter is
/// sized and filled after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_torrent_count_is_unknown_until_the_fill_has_counted() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let info = stored_info();
    {
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        let src = store.register_source("importer", "1", 0).unwrap();
        store
            .insert(&[NewTorrent {
                info: &info,
                raw_info: None,
                discovered_at: 1_600_000_000,
                metadata_at: 1_600_000_000,
                extra_flags: 0,
                source: src,
            }])
            .unwrap();
    }
    let gate = Arc::new(Gate::default());
    let _open = OpenOnDrop(gate.clone());
    let config = PipelineConfig {
        count_gate: Some(FillGate::new({
            let gate = gate.clone();
            move || gate.pass()
        })),
        ..PipelineConfig::default()
    };
    let store = Store::open(&db, StoreConfig::default()).unwrap();
    let pipeline = Pipeline::start_with(config, store, Vec::new(), Arc::new(Fetch(Arc::default())))
        .await
        .unwrap();
    let m = pipeline.monitor();
    until("the fill to reach the count", || {
        gate.entered.load(Ordering::SeqCst)
    })
    .await;
    assert_eq!(m.torrents(), None, "no count before it's taken");
    assert!(!m.have().is_sized() && !m.have().is_filled());

    gate.release();
    until("the count to land", || m.torrents().is_some()).await;
    assert_eq!(m.torrents(), Some(1));
    tokio::time::timeout(Duration::from_secs(10), m.have().filled())
        .await
        .expect("filled within 10 s");
    assert!(m.have().is_sized());
    assert!(m.have().contains(&info.v1.unwrap()));
    pipeline.shutdown().await.unwrap();
}

/// An in-memory store (no second connection) is still counted and filled
/// in the start: the count is known at once.
#[tokio::test]
async fn an_in_memory_store_is_counted_in_the_start() {
    let pipeline = Pipeline::start_with(
        PipelineConfig::default(),
        Store::open_in_memory(StoreConfig::default()).unwrap(),
        Vec::new(),
        Arc::new(Fetch(Arc::default())),
    )
    .await
    .unwrap();
    let m = pipeline.monitor();
    assert_eq!(m.torrents(), Some(0));
    assert!(m.have().is_filled() && m.have().is_sized());
    pipeline.shutdown().await.unwrap();
}

/// The node parses what it fetches under its own fetch bound, within a
/// pool that holds the largest such parse.
#[tokio::test]
async fn the_node_parses_under_its_fetch_bound() {
    for mib in [4, 32] {
        let mut config = PipelineConfig::default();
        config.fetch.max_metadata = mib << 20;
        let pipeline = Pipeline::start_with(
            config,
            Store::open_in_memory(StoreConfig::default()).unwrap(),
            Vec::new(),
            Arc::new(Fetch(Arc::default())),
        )
        .await
        .unwrap();
        let parses = pipeline.parses();
        assert_eq!(parses.limits().max_info_bytes, mib << 20);
        assert_eq!(
            parses.pool().capacity(),
            lodestar_pipeline::parse::reserve(parses.limits(), mib << 20)
                .max(lodestar_pipeline::parse::main_floor())
        );
        pipeline.shutdown().await.unwrap();
    }
}

/// Keeps the parse pool its kit came with.
struct KeepsKit {
    manifest: Manifest,
    parses: Mutex<Option<lodestar_pipeline::parse::Parses>>,
}

impl SourcePlugin for KeepsKit {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn run(&self, mut ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
        *self.parses.lock().unwrap() = Some(ctx.kit.parses.clone());
        Box::pin(async move {
            ctx.shutdown.requested().await;
            Ok(())
        })
    }
}

/// Every plugin parses within the node's own pool.
#[tokio::test]
async fn plugins_parse_within_the_nodes_pool() {
    let (s, _tx) = scripted();
    let plugin = Arc::new(KeepsKit {
        manifest: s.manifest.clone(),
        parses: Mutex::new(None),
    });
    let pipeline = Pipeline::start_with(
        PipelineConfig::default(),
        Store::open_in_memory(StoreConfig::default()).unwrap(),
        vec![plugin.clone() as Arc<dyn SourcePlugin>],
        Arc::new(Fetch(Arc::default())),
    )
    .await
    .unwrap();
    until("the plugin to start", || {
        plugin.parses.lock().unwrap().is_some()
    })
    .await;
    let kept = plugin.parses.lock().unwrap().clone().unwrap();
    assert!(Arc::ptr_eq(kept.pool(), pipeline.parses().pool()));
    pipeline.shutdown().await.unwrap();
}

/// Keeps the emitter it was given.
struct KeepsEmitter {
    manifest: Manifest,
    emitter: Mutex<Option<lodestar_sources::Emitter>>,
}

impl SourcePlugin for KeepsEmitter {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn run(&self, mut ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
        *self.emitter.lock().unwrap() = Some(ctx.emitter.clone());
        Box::pin(async move {
            ctx.shutdown.requested().await;
            Ok(())
        })
    }
}

/// Every plugin's discoveries with claims are charged against the
/// pipeline's claims budget as they're emitted.
#[tokio::test]
async fn plugins_charge_claims_as_they_emit() {
    let (s, _tx) = scripted();
    let plugin = Arc::new(KeepsEmitter {
        manifest: s.manifest.clone(),
        emitter: Mutex::new(None),
    });
    let pipeline = Pipeline::start_with(
        PipelineConfig::default(),
        Store::open_in_memory(StoreConfig::default()).unwrap(),
        vec![plugin.clone() as Arc<dyn SourcePlugin>],
        Arc::new(Fetch(Arc::default())),
    )
    .await
    .unwrap();
    until("the plugin to start", || {
        plugin.emitter.lock().unwrap().is_some()
    })
    .await;
    let emitter = plugin.emitter.lock().unwrap().clone().unwrap();
    let (max_kib, room) = emitter.claims_room().expect("a claims lane");
    assert_eq!(max_kib, lodestar_pipeline::unverified::CLAIMS_BUDGET_KIB);
    assert_eq!(
        room,
        lodestar_pipeline::unverified::CLAIMS_BUDGET_KIB as usize
    );
    pipeline.shutdown().await.unwrap();
}

/// A flood of plain keys doesn't hold back a find with claims: intake
/// serves both kinds while both wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn plain_keys_dont_hold_back_finds_with_claims() {
    let (s, _tx) = scripted();
    let plugin = Arc::new(KeepsEmitter {
        manifest: s.manifest.clone(),
        emitter: Mutex::new(None),
    });
    let pipeline = Pipeline::start_with(
        PipelineConfig::default(),
        Store::open_in_memory(StoreConfig::default()).unwrap(),
        vec![plugin.clone() as Arc<dyn SourcePlugin>],
        Arc::new(Fetch(Arc::default())),
    )
    .await
    .unwrap();
    until("the plugin to start", || {
        plugin.emitter.lock().unwrap().is_some()
    })
    .await;
    let emitter = plugin.emitter.lock().unwrap().clone().unwrap();
    /// Stops the flood however the test ends.
    struct Stop(Arc<AtomicBool>);
    impl Drop for Stop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let stop = Arc::new(AtomicBool::new(false));
    let _stop = Stop(stop.clone());
    let flood = {
        let (emitter, stop) = (emitter.clone(), stop.clone());
        // On a thread of its own, so intake's channel stays full.
        std::thread::spawn(move || {
            let mut n: u64 = 0;
            while !stop.load(Ordering::Relaxed) {
                n += 1;
                let mut key = [0u8; 20];
                key[..8].copy_from_slice(&n.to_le_bytes());
                emitter.try_emit(Found::key(InfoHash(key), 0));
            }
        })
    };
    let stats = pipeline.intake_stats();
    until("the flood to reach intake", || {
        stats.received.load(Ordering::Relaxed) > 1_000
    })
    .await;
    let claims = lodestar_sources::Claims {
        name: Some("one find with claims".into()),
        ..lodestar_sources::Claims::default()
    };
    assert!(emitter.try_emit(Found::key(InfoHash([0xc1; 20]), 0).with_claims(claims)));
    until("the find with claims to reach intake", || {
        stats.claims.load(Ordering::Relaxed) >= 1
    })
    .await;
    stop.store(true, Ordering::Relaxed);
    flood.join().unwrap();
    pipeline.shutdown().await.unwrap();
}

/// The writer's flush runs the unverified tier's age-out: an item no
/// source has reported for the age goes, and the drop is counted.
#[tokio::test]
async fn the_flush_ages_out_unverified_items() {
    use lodestar_store::unverified::{BT_MAX_AGE, Network as Tier, NewUnverified};
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let feed = store.register_source("feed", "1", 1).unwrap();
    let claims = lodestar_store::claims::Claims {
        name: Some("x".into()),
        ..Default::default()
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    store
        .put_unverified(&[NewUnverified {
            network: Tier::Bt,
            key: &[0xa9; 20],
            source: feed,
            private_source: false,
            claims: Some(&claims),
            at: now - BT_MAX_AGE - 60,
        }])
        .unwrap();
    let config = PipelineConfig {
        flush_every: Duration::from_millis(50),
        ..PipelineConfig::default()
    };
    let pipeline = Pipeline::start_with(config, store, Vec::new(), Arc::new(Fetch(Arc::default())))
        .await
        .unwrap();
    until("the flush to age the item out", || {
        pipeline
            .writer_stats()
            .unverified
            .evicted_aged
            .load(Ordering::Relaxed)
            == 1
    })
    .await;
    pipeline.shutdown().await.unwrap();
}
