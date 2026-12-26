//! X-import-verify-refetch, end to end: imports whose metadata isn't
//! verified get their verified info dicts through a running pipeline,
//! from the verify feeder's walk and from the crawler's sightings, and a
//! verified row is never queued.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::{Info, InfoHash};
use lodestar_peer_wire::testing::{Accept, Behavior, FakePeer, Seed};
use lodestar_pipeline::{Pipeline, PipelineConfig};
use lodestar_sources::{
    BoxFuture, Consent, Found, Kind, Manifest, Network, PluginError, PoolConfig, Priority, Risk,
    SourceCtx, SourcePlugin,
};
use lodestar_store::import::Verification;
use lodestar_store::wanted::Walk;
use lodestar_store::{NewTorrent, Store, StoreConfig, flags};
use tokio::sync::mpsc;

fn info_dict(name: &str) -> Vec<u8> {
    let mut f = BTreeMap::new();
    f.insert(b"length".to_vec(), OwnedValue::Int(1_000_000));
    f.insert(
        b"path".to_vec(),
        OwnedValue::List(vec![OwnedValue::from(format!("{name}.mkv").as_str())]),
    );
    let mut d = BTreeMap::new();
    d.insert(
        b"files".to_vec(),
        OwnedValue::List(vec![OwnedValue::Dict(f)]),
    );
    d.insert(b"name".to_vec(), OwnedValue::from(name));
    d.insert(b"piece length".to_vec(), OwnedValue::Int(1 << 18));
    d.insert(b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 80]));
    to_vec(&OwnedValue::Dict(d))
}

fn manifest(id: &'static str, kinds: &'static [Kind]) -> Manifest {
    Manifest {
        id,
        name: id,
        version: "1",
        kinds,
        networks: &[Network::Bt],
        endpoints: &[],
        risk: Risk::Low,
        consent: Consent::None,
        default_priority: Priority::Normal,
        enabled_by_default: true,
        always_adult: false,
        finds_private: false,
    }
}

/// A source the test drives through a channel: the crawler's sightings.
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

/// Stands in for the DHT's peer finding, recording what it was asked.
struct PeerTable {
    manifest: Manifest,
    peers: HashMap<InfoHash, Vec<SocketAddr>>,
    asked: Arc<Mutex<Vec<InfoHash>>>,
}

impl SourcePlugin for PeerTable {
    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn run(&self, mut ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
        Box::pin(async move {
            let mut requests = ctx.peer_requests.take().expect("a peer finder");
            loop {
                tokio::select! {
                    _ = ctx.shutdown.requested() => return Ok(()),
                    Some(request) = requests.recv() => {
                        self.asked.lock().unwrap().push(request.key);
                        let (done, rx) = tokio::sync::oneshot::channel();
                        let _ = request.admit.send(Some(rx));
                        let _ = done.send(self.peers.get(&request.key).cloned().unwrap_or_default());
                    }
                }
            }
        })
    }
}

fn config() -> PipelineConfig {
    PipelineConfig {
        fetch: lodestar_peer_wire::FetchOptions {
            allow_private: true,
            ..Default::default()
        },
        pool: PoolConfig {
            lookup_wait: Duration::from_millis(300),
            retry_backoff: Duration::from_millis(100),
            max_attempts: 2,
            ..PoolConfig::default()
        },
        flush_every: Duration::from_millis(100),
        batch_wait: Duration::from_millis(20),
        verify_tick: Duration::from_millis(50),
        ..PipelineConfig::default()
    }
}

/// Polls for 10 s (standards §2), so the slowest runner passes.
async fn until(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..400 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {what}");
}

/// Stores another indexer's record of the torrent whose dict is `real`:
/// its own name, its whole file list, and no dict, so it isn't verified.
/// Returns its key and id.
fn import_whole(store: &mut Store, real: &[u8]) -> (InfoHash, i64) {
    let key = Info::parse(real).unwrap().primary_hash();
    let mut info = Info::parse(&info_dict("Imported Text")).unwrap();
    info.v1 = Some(key);
    info.info_size = 0;
    let src = store.register_source("magnetico", "1", 0).unwrap();
    let id = store
        .insert(&[NewTorrent {
            info: &info,
            raw_info: None,
            discovered_at: 1_600_000_000,
            metadata_at: 1_600_000_000,
            extra_flags: flags::IMPORTED,
            source: src,
        }])
        .unwrap()[0]
        .id();
    assert_ne!(
        store.import_quality(id).unwrap().unwrap().verification,
        Verification::Verified
    );
    (key, id)
}

fn finder(
    peers: HashMap<InfoHash, Vec<SocketAddr>>,
    asked: &Arc<Mutex<Vec<InfoHash>>>,
) -> Arc<PeerTable> {
    Arc::new(PeerTable {
        manifest: manifest("finder", &[Kind::PeerFinder]),
        peers,
        asked: asked.clone(),
    })
}

/// The row is the real torrent's now, verified, still an import.
fn assert_upgraded(store: &Store, id: i64, name: &str) {
    let row = store.torrent(id).unwrap().unwrap();
    assert_eq!(row.name, name);
    assert_ne!(row.flags & flags::IMPORTED, 0);
    assert_eq!(
        store.import_quality(id).unwrap().unwrap().verification,
        Verification::Verified
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_walk_verifies_a_complete_unverified_import() {
    let dir = tempfile::tempdir().unwrap();
    let raw = info_dict("Real Name");
    let peer = FakePeer::spawn(
        vec![Seed::v1(raw.clone())],
        Accept::Both,
        Behavior::Honest,
        vec![],
    )
    .await;
    let mut store = Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
    let (key, id) = import_whole(&mut store, &raw);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let pipeline = Pipeline::start(
        config(),
        store,
        vec![finder(HashMap::from([(key, vec![peer.addr()])]), &asked)],
    )
    .await
    .unwrap();
    let m = pipeline.monitor();
    until("the import upgraded", || {
        m.verify_stats().upgraded.load(Ordering::Relaxed) == 1
    })
    .await;
    let v = m.verify_stats();
    assert_eq!(v.queued_sweep.load(Ordering::Relaxed), 1);
    assert_eq!(v.queued_sighting.load(Ordering::Relaxed), 0);
    assert_eq!(v.lost_no_metadata.load(Ordering::Relaxed), 0);
    let store = pipeline.shutdown().await.unwrap();
    assert_upgraded(&store, id, "Real Name");
    assert_eq!(asked.lock().unwrap().as_slice(), [key]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sighting_queues_an_import_the_walk_has_passed() {
    let dir = tempfile::tempdir().unwrap();
    let raw = info_dict("Seen Again");
    let peer = FakePeer::spawn(
        vec![Seed::v1(raw.clone())],
        Accept::Both,
        Behavior::Honest,
        vec![],
    )
    .await;
    let mut store = Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
    let (key, id) = import_whole(&mut store, &raw);
    // The walk read past it and rests: only a sighting can queue it.
    store
        .set_verify_walk(Walk {
            cursor: id,
            pass_started: 1,
            rest_until: i64::MAX,
        })
        .unwrap();
    let (tx, rx) = mpsc::channel(16);
    let crawl = Arc::new(Scripted {
        manifest: manifest("crawl", &[Kind::Discovery]),
        rx: Mutex::new(Some(rx)),
    });
    let asked = Arc::new(Mutex::new(Vec::new()));
    let pipeline = Pipeline::start(
        config(),
        store,
        vec![
            crawl,
            finder(HashMap::from([(key, vec![peer.addr()])]), &asked),
        ],
    )
    .await
    .unwrap();
    let m = pipeline.monitor();
    // Nothing goes until the crawler sees it again.
    until("the walk at rest", || {
        m.verify_stats().max_id.load(Ordering::Relaxed) == id as u64
    })
    .await;
    assert_eq!(m.verify_stats().queued_sweep.load(Ordering::Relaxed), 0);
    tx.send(Found::key(key, 0)).await.unwrap();
    until("the sighted import upgraded", || {
        m.verify_stats().upgraded.load(Ordering::Relaxed) == 1
    })
    .await;
    let v = m.verify_stats();
    assert_eq!(v.queued_sighting.load(Ordering::Relaxed), 1);
    assert_eq!(v.queued_sweep.load(Ordering::Relaxed), 0);
    let store = pipeline.shutdown().await.unwrap();
    assert_upgraded(&store, id, "Seen Again");
}

/// X-verify-opened-first: a torrent somebody opens is asked for, though
/// the walk has passed it and the crawl doesn't see it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_opened_import_is_queued() {
    let dir = tempfile::tempdir().unwrap();
    let raw = info_dict("Just Opened");
    let peer = FakePeer::spawn(
        vec![Seed::v1(raw.clone())],
        Accept::Both,
        Behavior::Honest,
        vec![],
    )
    .await;
    let mut store = Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
    let (key, id) = import_whole(&mut store, &raw);
    store
        .set_verify_walk(Walk {
            cursor: id,
            pass_started: 1,
            rest_until: i64::MAX,
        })
        .unwrap();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let pipeline = Pipeline::start(
        config(),
        store,
        vec![finder(HashMap::from([(key, vec![peer.addr()])]), &asked)],
    )
    .await
    .unwrap();
    let m = pipeline.monitor();
    until("the walk at rest", || {
        m.verify_stats().max_id.load(Ordering::Relaxed) == id as u64
    })
    .await;
    m.verify_opened().expect("the feeder runs").ask(id);
    until("the opened import upgraded", || {
        m.verify_stats().upgraded.load(Ordering::Relaxed) == 1
    })
    .await;
    let v = m.verify_stats();
    assert_eq!(v.queued_opened.load(Ordering::Relaxed), 1);
    assert_eq!(v.queued_sighting.load(Ordering::Relaxed), 0);
    assert_eq!(v.queued_sweep.load(Ordering::Relaxed), 0);
    let store = pipeline.shutdown().await.unwrap();
    assert_upgraded(&store, id, "Just Opened");
    assert_eq!(asked.lock().unwrap().as_slice(), [key]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_verified_row_is_never_queued() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
    // A network fetch, and an import a fetch has verified since.
    let src = store.register_source("dht", "1", 0).unwrap();
    let mut last = 0;
    for (name, extra) in [("Fetched", 0), ("Imported Fetched", flags::IMPORTED)] {
        let raw = info_dict(name);
        let info = Info::parse(&raw).unwrap();
        last = store
            .insert(&[NewTorrent {
                info: &info,
                raw_info: Some(&raw),
                discovered_at: 1_600_000_000,
                metadata_at: 1_600_000_000,
                extra_flags: extra,
                source: src,
            }])
            .unwrap()[0]
            .id();
    }
    let asked = Arc::new(Mutex::new(Vec::new()));
    let pipeline = Pipeline::start(config(), store, vec![finder(HashMap::new(), &asked)])
        .await
        .unwrap();
    let m = pipeline.monitor();
    until("the walk through every row", || {
        m.verify_stats().cursor.load(Ordering::Relaxed) == last as u64
    })
    .await;
    let v = m.verify_stats();
    assert_eq!(v.queued_sweep.load(Ordering::Relaxed), 0);
    assert_eq!(v.in_flight.load(Ordering::Relaxed), 0);
    pipeline.shutdown().await.unwrap();
    assert!(asked.lock().unwrap().is_empty(), "nothing looked up");
}

/// A wanted import whose hash the filter's floor lists (here only in
/// memory, so the start's held sweep leaves the row) is never queued, nor
/// looked up: the feeder checks the floor and the held set before it
/// leases a key (§20.5.2), under each of the row's hashes: a hybrid whose
/// v2 hash alone is listed stays out too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_on_the_floor_is_never_queued() {
    let dir = tempfile::tempdir().unwrap();
    let raw = info_dict("Floored");
    let mut store = Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
    let (key, _) = import_whole(&mut store, &raw);
    let (_, id) = import_whole(&mut store, &info_dict("Hybrid Floored"));
    let v2 = [0x5a; 32];
    store
        .connection()
        .execute(
            "UPDATE torrents SET info_hash_v2 = ?2 WHERE id = ?1",
            lodestar_store::rusqlite::params![id, &v2[..]],
        )
        .unwrap();
    let config = config();
    config.filter.update(|c| {
        c.cs.add_hash(key.0, lodestar_filter::Origin::Confirmed);
        let mut truncated = [0; 20];
        truncated.copy_from_slice(&v2[..20]);
        c.cs.add_hash(truncated, lodestar_filter::Origin::Confirmed);
    });
    let asked = Arc::new(Mutex::new(Vec::new()));
    let pipeline = Pipeline::start(config, store, vec![finder(HashMap::new(), &asked)])
        .await
        .unwrap();
    let m = pipeline.monitor();
    until("the walk past it", || {
        m.verify_stats().cursor.load(Ordering::Relaxed) == id as u64
    })
    .await;
    assert_eq!(m.verify_stats().queued_sweep.load(Ordering::Relaxed), 0);
    assert_eq!(m.verify_stats().in_flight.load(Ordering::Relaxed), 0);
    pipeline.shutdown().await.unwrap();
    assert!(asked.lock().unwrap().is_empty(), "never looked up");
}

/// X-verify-opened-first: opening a torrent on the floor asks for nothing.
/// One opened after it is asked for, so the feeder had read both. Opened
/// again once its lookup found nobody, it isn't asked for a second time:
/// the running feeder remembers it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_opened_torrent_on_the_floor_is_never_queued() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
    let (floored, first) = import_whole(&mut store, &info_dict("Floored And Opened"));
    let (key, second) = import_whole(&mut store, &info_dict("Only Opened"));
    let (after, last) = import_whole(&mut store, &info_dict("Opened After"));
    store
        .set_verify_walk(Walk {
            cursor: last,
            pass_started: 1,
            rest_until: i64::MAX,
        })
        .unwrap();
    let config = config();
    config.filter.update(|c| {
        c.cs.add_hash(floored.0, lodestar_filter::Origin::Confirmed);
    });
    let asked = Arc::new(Mutex::new(Vec::new()));
    let pipeline = Pipeline::start(config, store, vec![finder(HashMap::new(), &asked)])
        .await
        .unwrap();
    let m = pipeline.monitor();
    let opened = m.verify_opened().expect("the feeder runs");
    opened.ask(first);
    opened.ask(second);
    let v = m.verify_stats();
    until("the other one's lookup over", || {
        v.lost_no_metadata.load(Ordering::Relaxed) == 1
    })
    .await;
    assert_eq!(v.queued_opened.load(Ordering::Relaxed), 1);
    opened.ask(second);
    opened.ask(last);
    until("the last one asked for", || {
        asked.lock().unwrap().contains(&after)
    })
    .await;
    assert_eq!(v.queued_opened.load(Ordering::Relaxed), 2);
    pipeline.shutdown().await.unwrap();
    assert_eq!(
        asked.lock().unwrap().as_slice(),
        [key, after],
        "never the first, and each other one once"
    );
}

/// Your correction of an import holds when the running node verifies it
/// and rewrites its metadata: its type is the one you set.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_corrected_import_keeps_its_type_when_verified() {
    let own = |adult, not_junk| lodestar_store::ClassCorrection { adult, not_junk };
    for own in [own(Some(true), false), own(None, true)] {
        let dir = tempfile::tempdir().unwrap();
        let raw = info_dict("Real Name 1080p");
        let peer = FakePeer::spawn(
            vec![Seed::v1(raw.clone())],
            Accept::Both,
            Behavior::Honest,
            vec![],
        )
        .await;
        let path = dir.path().join("lodestar.db");
        let mut store = Store::open(&path, StoreConfig::default()).unwrap();
        let (key, id) = import_whole(&mut store, &raw);
        assert!(store.set_correction(id, own).unwrap());
        // Nothing waits for the pass a start runs.
        let filter = lodestar_pipeline::default_filter();
        let ctx = lodestar_pipeline::enrich::Backfill {
            filter: Some(&filter),
            sealer: None,
            quarantine_secs: 0,
            adult: Default::default(),
        };
        lodestar_pipeline::enrich::enrich_stored_with(&mut store, 0, 10, &ctx).unwrap();
        let version = lodestar_classify::ENRICHMENT_VERSION;
        assert!(store.unenriched(0, version, 10).unwrap().is_empty());
        let reader = Store::open(&path, StoreConfig::default()).unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let pipeline = Pipeline::start(
            config(),
            store,
            vec![finder(HashMap::from([(key, vec![peer.addr()])]), &asked)],
        )
        .await
        .unwrap();
        let m = pipeline.monitor();
        until("the import upgraded", || {
            m.verify_stats().upgraded.load(Ordering::Relaxed) == 1
        })
        .await;
        until("the pass over the rewritten row", || {
            reader.unenriched(0, version, 10).unwrap().is_empty()
        })
        .await;
        let store = pipeline.shutdown().await.unwrap();
        assert_upgraded(&store, id, "Real Name 1080p");
        let e = store.enrichment(id).unwrap().unwrap();
        let adult = lodestar_classify::ContentType::Adult.code();
        assert_eq!(e.content_type == adult, own.adult == Some(true), "{own:?}");
        if own.not_junk {
            assert_eq!(e.junk_score, 0);
        }
    }
}
