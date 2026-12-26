//! Swarm scrapes follow the crawler's pause (X-pause-trackers): while it's
//! paused, whatever the reason, no tracker is asked; afterwards the lanes
//! go on as they were; and a crawler that isn't paused scrapes the same
//! rounds in the same order.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_dht::node::Intensity;
use lodestar_metainfo::{Info, InfoHash};
use lodestar_network_policy::iface::{Down, Guard, Interface, Link};
use lodestar_pipeline::health::{HealthConfig, HealthHandle};
use lodestar_pipeline::{Control, HealthSetup, Pipeline, PipelineConfig};
use lodestar_store::{
    Col, HotColumns, NEVER, NewTorrent, Store, StoreConfig, SwarmUpdate, WriteBatch,
};
use lodestar_tracker_scrape::testing::{Fake, http_tracker, udp_tracker};
use lodestar_tracker_scrape::{Counts, HttpConfig, TrackerUrl};

/// The longest any condition here is waited for.
const DEADLINE: Duration = Duration::from_secs(60);

const SWARM: Counts = Counts {
    seeders: 12,
    completed: 300,
    leechers: 4,
};

/// Waits for `ok`, up to [`DEADLINE`].
async fn until(what: &str, mut ok: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ok() {
        assert!(start.elapsed() < DEADLINE, "timed out waiting: {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn load(n: &AtomicU64) -> u64 {
    n.load(Ordering::Relaxed)
}

/// Stores `n` torrents, in id order.
fn seed(db: &std::path::Path, n: usize) -> Vec<(i64, InfoHash)> {
    let mut store = Store::open(db, StoreConfig::default()).unwrap();
    let source = store.register_source("test", "1", 1).unwrap();
    (0..n)
        .map(|i| {
            let mut d = BTreeMap::new();
            d.insert(b"length".to_vec(), OwnedValue::Int(5));
            d.insert(b"name".to_vec(), OwnedValue::from(&*format!("torrent {i}")));
            d.insert(b"piece length".to_vec(), OwnedValue::Int(16_384));
            d.insert(b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20]));
            let raw = to_vec(&OwnedValue::Dict(d));
            let info = Info::parse(&raw).unwrap();
            let id = store
                .insert(&[NewTorrent {
                    info: &info,
                    raw_info: Some(&raw),
                    discovered_at: 1,
                    metadata_at: 1,
                    extra_flags: 0,
                    source,
                }])
                .unwrap()[0]
                .id();
            (id, info.primary_hash())
        })
        .collect()
}

/// Why a crawler starts paused, and how that ends.
#[derive(Default)]
struct Hold {
    paused: bool,
    setup_done: Option<tokio::sync::watch::Receiver<bool>>,
    vpn: Option<Arc<Guard>>,
}

/// A pipeline as it starts, before any control: `Control` takes over what
/// this set up.
struct Uncontrolled {
    pipeline: Pipeline,
    paused: bool,
    hot: Arc<HotColumns>,
    torrents: Vec<(i64, InfoHash)>,
    dir: tempfile::TempDir,
}

struct Started {
    pipeline: Pipeline,
    control: Control,
    health: HealthHandle,
    hot: Arc<HotColumns>,
    torrents: Vec<(i64, InfoHash)>,
    dir: tempfile::TempDir,
}

impl Started {
    fn seeders(&self, i: usize) -> u32 {
        self.hot.get(Col::Seeders, self.torrents[i].0 as u64)
    }
}

/// [`start_alone`], and its control.
async fn start(
    n: usize,
    trackers: &[String],
    hold: Hold,
    before: impl FnOnce(&mut Store, &[(i64, InfoHash)]),
    with: impl FnOnce(&mut HealthConfig),
) -> Started {
    start_alone(n, trackers, hold, before, with)
        .await
        .control()
        .await
}

/// A pipeline with `n` stored torrents and these trackers. `before` changes
/// the store first, `with` the scrape settings.
async fn start_alone(
    n: usize,
    trackers: &[String],
    hold: Hold,
    before: impl FnOnce(&mut Store, &[(i64, InfoHash)]),
    with: impl FnOnce(&mut HealthConfig),
) -> Uncontrolled {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("t.db");
    let torrents = seed(&db, n);
    let mut store = Store::open(&db, StoreConfig::default()).unwrap();
    before(&mut store, &torrents);
    let mut health = HealthConfig {
        interval: Duration::from_millis(50),
        http_interval: Duration::from_millis(50),
        round_size: 1,
        refill_every: Duration::from_millis(50),
        dht: false,
        ..HealthConfig::default()
    };
    with(&mut health);
    let hot = Arc::new(HotColumns::with_epoch_every(Duration::ZERO));
    let mut config = PipelineConfig {
        flush_every: Duration::from_millis(50),
        batch_wait: Duration::from_millis(10),
        hot: Some(hot.clone()),
        health: Some(HealthSetup {
            config: health,
            trackers: trackers
                .iter()
                .map(|t| TrackerUrl::parse(t).unwrap())
                .collect(),
            db: db.clone(),
            store: StoreConfig::default(),
            dht: None,
        }),
        setup_done: hold.setup_done,
        vpn: hold.vpn,
        ..PipelineConfig::default()
    };
    config.pool.paused = hold.paused;
    let pipeline = Pipeline::start(config, store, Vec::new()).await.unwrap();
    Uncontrolled {
        pipeline,
        paused: hold.paused,
        hot,
        torrents,
        dir,
    }
}

impl Uncontrolled {
    async fn control(self) -> Started {
        let store = Arc::new(Mutex::new(
            Store::open(self.dir.path().join("t.db"), StoreConfig::default()).unwrap(),
        ));
        let monitor = self.pipeline.monitor();
        let health = monitor.health().unwrap().clone();
        let control = Control::start(monitor, None, store, self.paused, Intensity::Balanced)
            .await
            .unwrap();
        Started {
            pipeline: self.pipeline,
            control,
            health,
            hot: self.hot,
            torrents: self.torrents,
            dir: self.dir,
        }
    }
}

fn nothing(_: &mut Store, _: &[(i64, InfoHash)]) {}

/// Scraped long ago, and due again at `next`.
fn scraped_once(store: &mut Store, torrents: &[(i64, InfoHash)], next: impl Fn(usize) -> i64) {
    let swarm: Vec<_> = torrents
        .iter()
        .enumerate()
        .map(|(i, t)| SwarmUpdate {
            torrent_id: t.0,
            at: 1,
            seeders: 5,
            leechers: 9,
            completed: 0,
            trackers_reporting: 1,
            trackers_checked: 1,
            dht: None,
            per_tracker: Vec::new(),
            next_scrape_at: next(i),
            flags: 0,
            interest: false,
        })
        .collect();
    store
        .write(&WriteBatch {
            swarm: &swarm,
            ..WriteBatch::default()
        })
        .unwrap();
}

/// The interface the crawl is limited to, and the switch it follows at the
/// next poll.
fn interface(up: bool) -> (Arc<Guard>, Arc<AtomicBool>) {
    let up = Arc::new(AtomicBool::new(up));
    let u = up.clone();
    let guard = Guard::with_probe(Interface::parse("wg0").unwrap(), move |_| {
        if u.load(Ordering::SeqCst) {
            Ok(Link::default())
        } else {
            Err(Down::Missing)
        }
    });
    guard.poll();
    (guard, up)
}

/// Rounds another crawler, not paused, gets done with the same settings
/// while one that's paused must do none.
async fn while_another_scrapes(rounds: usize) {
    let tracker = udp_tracker().await;
    let running = start(
        rounds,
        &[tracker.url(true)],
        Hold::default(),
        nothing,
        |_| {},
    )
    .await;
    until("the other crawler's rounds", || {
        load(&tracker.state.scrapes) >= rounds as u64
    })
    .await;
    running.pipeline.shutdown().await.unwrap();
}

/// Paused by `s`'s hold, no packet reaches `tracker`, for a background
/// round or for a torrent somebody looks at.
async fn asks_nobody(s: &Started, tracker: &Fake) {
    assert!(s.control.status().paused);
    let before = (
        load(&tracker.state.connects),
        load(&tracker.state.scrapes),
        load(&s.health.stats().rounds),
    );
    for (id, _) in &s.torrents {
        s.health.interest(*id);
    }
    while_another_scrapes(10).await;
    let after = (
        load(&tracker.state.connects),
        load(&tracker.state.scrapes),
        load(&s.health.stats().rounds),
    );
    assert_eq!(after, before, "a paused crawler asked a tracker");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_tracker_is_asked_while_paused_whatever_the_reason() {
    // The setting.
    let tracker = udp_tracker().await;
    let hold = Hold {
        paused: true,
        ..Hold::default()
    };
    let s = start(3, &[tracker.url(true)], hold, nothing, |_| {}).await;
    asks_nobody(&s, &tracker).await;
    s.control.set_paused(false).await;
    until("every torrent scraped", || {
        (0..3).all(|i| s.seeders(i) != NEVER)
    })
    .await;
    s.pipeline.shutdown().await.unwrap();

    // Setup not done yet, and the setting changed meanwhile.
    let tracker = udp_tracker().await;
    let (setup, rx) = tokio::sync::watch::channel(false);
    let hold = Hold {
        setup_done: Some(rx),
        ..Hold::default()
    };
    let s = start(3, &[tracker.url(true)], hold, nothing, |_| {}).await;
    asks_nobody(&s, &tracker).await;
    s.control.set_paused(true).await;
    setup.send_replace(true);
    until("the hold to lift", || !s.control.status().waiting_for_setup).await;
    asks_nobody(&s, &tracker).await;
    s.control.set_paused(false).await;
    until("every torrent scraped", || {
        (0..3).all(|i| s.seeders(i) != NEVER)
    })
    .await;
    s.pipeline.shutdown().await.unwrap();

    // The crawl's interface is down. The trackers' own guard isn't set, so
    // only the pause can hold them.
    let tracker = udp_tracker().await;
    let (guard, up) = interface(false);
    let hold = Hold {
        vpn: Some(guard.clone()),
        ..Hold::default()
    };
    let s = start(3, &[tracker.url(true)], hold, nothing, |_| {}).await;
    asks_nobody(&s, &tracker).await;
    up.store(true, Ordering::SeqCst);
    guard.poll();
    until("every torrent scraped", || {
        (0..3).all(|i| s.seeders(i) != NEVER)
    })
    .await;
    s.pipeline.shutdown().await.unwrap();
}

/// Held from the start, not one packet leaves before a control is there to
/// hold it, and the control goes by how things are when it starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_pipeline_asks_nobody_before_its_control_starts() {
    for by_vpn in [false, true] {
        let tracker = udp_tracker().await;
        let (setup, rx) = tokio::sync::watch::channel(false);
        let (guard, up) = interface(false);
        let hold = if by_vpn {
            Hold {
                vpn: Some(guard.clone()),
                ..Hold::default()
            }
        } else {
            Hold {
                setup_done: Some(rx),
                ..Hold::default()
            }
        };
        let s = start_alone(3, &[tracker.url(true)], hold, nothing, |_| {}).await;
        while_another_scrapes(10).await;
        let monitor = s.pipeline.monitor();
        let asked = (
            load(&tracker.state.connects),
            load(&tracker.state.scrapes),
            load(&monitor.health().unwrap().stats().rounds),
        );
        assert_eq!(asked, (0, 0, 0), "by the VPN: {by_vpn}");
        // The hold ends before the control starts, which then lifts it.
        setup.send_replace(true);
        up.store(true, Ordering::SeqCst);
        guard.poll();
        let s = s.control().await;
        until("every torrent scraped", || {
            (0..3).all(|i| s.seeders(i) != NEVER)
        })
        .await;
        s.pipeline.shutdown().await.unwrap();
    }
}

/// An interface that went between the pipeline's start and its control's
/// is a pause from then on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_interface_lost_before_the_control_starts_pauses_the_scrapes() {
    let tracker = udp_tracker().await;
    let (guard, up) = interface(true);
    let hold = Hold {
        vpn: Some(guard.clone()),
        ..Hold::default()
    };
    // Nothing is due, so only what somebody looks at could be asked about.
    let s = start_alone(
        3,
        &[tracker.url(true)],
        hold,
        |store, torrents| scraped_once(store, torrents, |_| i64::from(u32::MAX)),
        |_| {},
    )
    .await;
    up.store(false, Ordering::SeqCst);
    guard.poll();
    let s = s.control().await;
    asks_nobody(&s, &tracker).await;
    assert_eq!(load(&tracker.state.connects), 0);
    s.pipeline.shutdown().await.unwrap();
}

/// After a resume the first round comes a whole interval later.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_first_round_after_a_resume_waits_an_interval() {
    let tracker = udp_tracker().await;
    let every = Duration::from_secs(2);
    let hold = Hold {
        paused: true,
        ..Hold::default()
    };
    let s = start(1, &[tracker.url(true)], hold, nothing, |h| {
        h.interval = every;
    })
    .await;
    let resumed = Instant::now();
    s.control.set_paused(false).await;
    until("the first request", || load(&tracker.state.connects) > 0).await;
    let took = resumed.elapsed();
    assert!(took >= every, "{took:?}");
    s.pipeline.shutdown().await.unwrap();
}

/// A pause between two parts of a round: what was asked is stored, and a
/// torrent one tracker knows nothing of while the other wasn't asked keeps
/// what it had, rather than reading as dead. It's asked again afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pause_in_a_round_stores_no_half_answer() {
    let knows_none = udp_tracker().await;
    let knows_both = http_tracker().await;
    let trackers = [knows_none.url(true), knows_both.url(false)];
    // Paused until everything runs, so only the pause below races the second
    // request.
    let hold = Hold {
        paused: true,
        ..Hold::default()
    };
    let s = start(2, &trackers, hold, nothing, |h| {
        h.round_size = 2;
        // One torrent a request, far enough apart for the pause to land
        // between them on the slowest machine.
        h.http = HttpConfig {
            max_hashes: 1,
            ..HttpConfig::default()
        };
        h.http_interval = Duration::from_secs(12);
    })
    .await;
    s.control.set_paused(false).await;
    until("the first part asked", || {
        load(&knows_both.state.scrapes) >= 1
    })
    .await;
    s.control.set_paused(true).await;
    assert_eq!(
        load(&knows_both.state.scrapes),
        1,
        "the pause came too late to test"
    );
    until("the round's end", || s.seeders(0) != NEVER).await;
    assert_eq!(s.seeders(0), 0, "asked of both: stored");
    assert_eq!(s.seeders(1), NEVER, "asked of one: not stored");
    asks_nobody(&s, &knows_both).await;
    for (_, hash) in &s.torrents {
        knows_both.state.set(*hash, SWARM);
    }
    s.control.set_paused(false).await;
    until("the second one asked again", || s.seeders(1) != NEVER).await;
    assert_eq!(s.seeders(1), 12);
    s.pipeline.shutdown().await.unwrap();
}

/// What was looked at during a pause isn't worked off at the resume.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interest_during_a_pause_isnt_saved_up() {
    let tracker = udp_tracker().await;
    let s = start(
        5,
        &[tracker.url(true)],
        Hold::default(),
        |store, torrents| scraped_once(store, torrents, |_| i64::from(u32::MAX)),
        |_| {},
    )
    .await;
    s.control.set_paused(true).await;
    for (id, _) in &s.torrents {
        s.health.interest(*id);
    }
    s.control.set_paused(false).await;
    // Asked for afterwards, so behind any that was kept.
    s.health.interest(s.torrents[4].0);
    until("the one asked for since", || {
        s.hot.get(Col::Trackers, s.torrents[4].0 as u64) == 0
    })
    .await;
    assert_eq!(load(&tracker.state.hashes), 1, "that one alone");
    let store = s.pipeline.shutdown().await.unwrap();
    for (id, _) in &s.torrents[..4] {
        let row = store.swarm(*id).unwrap().unwrap();
        assert_eq!((row.seeders, row.last_scrape_at), (5, 1), "as it was");
    }
    drop(s.dir);
}

/// The hashes the tracker below was asked about, and when.
static ASKED: Mutex<Vec<(InfoHash, Instant)>> = Mutex::new(Vec::new());

/// Not paused, the scheduler asks what it always did: new and due torrents
/// once each, in their lanes' shares and order, a round per interval.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_crawler_scrapes_every_round_in_order_and_paced() {
    let tracker = udp_tracker().await;
    *tracker.state.answer.lock().unwrap() = Some(|h| {
        ASKED.lock().unwrap().push((*h, Instant::now()));
        SWARM
    });
    let every = Duration::from_millis(400);
    let s = start(
        24,
        &[tracker.url(true)],
        Hold::default(),
        |store, torrents| scraped_once(store, &torrents[12..], |i| 2 + i as i64),
        |h| {
            h.round_size = 8;
            h.interval = every;
        },
    )
    .await;
    until("every torrent scraped", || {
        (0..24).all(|i| s.seeders(i) == 12)
    })
    .await;
    let asked = ASKED.lock().unwrap().clone();
    let hashes: Vec<_> = asked.iter().map(|a| a.0).collect();
    let order: Vec<_> = hashes
        .iter()
        .map(|h| s.torrents.iter().position(|t| t.1 == *h).unwrap())
        .collect();
    // 0 to 11 are new, 12 to 23 due: four new ones for every three due,
    // and a round cut off in a lane's share gives it the rest in the next.
    let rounds = [
        [0, 1, 2, 3, 12, 13, 14, 4],
        [5, 6, 7, 8, 9, 10, 11, 15],
        [16, 17, 18, 19, 20, 21, 22, 23],
    ];
    assert_eq!(order, rounds.concat());
    assert_eq!(load(&tracker.state.scrapes), 3, "eight a round");
    // The third request starts two intervals after the first; the first's
    // own delay on the way can take at most the slack off.
    let took = asked[16].1.duration_since(asked[0].1);
    assert!(took >= every, "{took:?}");
    s.pipeline.shutdown().await.unwrap();
}
