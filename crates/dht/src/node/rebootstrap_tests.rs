//! X-crfix-dht: bootstrap and table maintenance that stays polite.
//!
//! - DHT-07: only a thin family re-bootstraps, on a schedule of its own
//!   that backs off (30 s, 1, 2, 4, 8 min, then every 15 min) unless its
//!   table grows past its largest size since it turned thin; churn
//!   doesn't hold it at 30 s.
//! - DHT-06: a re-bootstrap of an empty table asks the saved nodes again,
//!   and the routers' names are looked up again, on the same backoff,
//!   while there's no router to ask or none answered.
//! - DHT-08: a stale bucket's refresh starts once per interval, not on
//!   every tick.
//!
//! Time is tokio's paused clock, moved a tick at a time; the end-to-end
//! run waits for a condition with a deadline, never a fixed sleep.

use super::tests::{ROUTER_WARNING, fixture, unbound};
use super::*;
use crate::routing::REFRESH_AFTER_SECS;

/// `own` with bit `bit` flipped and `tag` in the last byte: shares
/// exactly `bit` leading bits, so each level fills its own bucket.
fn at_level(own: NodeId, bit: usize, tag: u8) -> NodeId {
    let mut id = own.0;
    id[bit / 8] ^= 0x80 >> (bit % 8);
    id[19] ^= tag;
    NodeId(id)
}

/// A node at `level` in family `f`'s table, at a loopback port nothing
/// listens on.
fn add_node(a: &mut Actor, f: usize, level: usize, port: u16) -> NodeInfo {
    let ipv6 = a.families[f].ipv6;
    let n = NodeInfo {
        id: at_level(a.ids[0], level, port as u8),
        addr: unbound(ipv6, port),
    };
    let now = a.now_secs();
    let got = a.families[f].table.insert(n, Contact::Response, now);
    assert_eq!(got, Inserted::Added, "level {level}");
    n
}

/// Fills family `f` to [`HEALTHY_NODES`], one node per level.
fn make_healthy(a: &mut Actor, f: usize, first_port: u16) {
    for level in 0..HEALTHY_NODES {
        add_node(a, f, level, first_port + level as u16);
    }
    assert!(a.families[f].table.len() >= HEALTHY_NODES);
}

/// Adds an IPv6 family. Its socket is `[::1]`, or where the host has no
/// IPv6 an IPv4 one whose sends fail: the family's rounds still run, and
/// the test reads them from its schedule rather than its packets.
fn add_v6(a: &mut Actor, sockets: &mut Vec<SendSocket>) -> usize {
    let socket = std::net::UdpSocket::bind("[::1]:0")
        .or_else(|_| std::net::UdpSocket::bind("127.0.0.1:0"))
        .unwrap();
    socket.set_nonblocking(true).unwrap();
    sockets.push(SendSocket::Udp(socket));
    a.families.push(Family {
        table: RoutingTable::new(a.ids[0], true),
        ipv6: true,
    });
    a.families.len() - 1
}

/// Runs `secs` one-second ticks and returns the seconds (since the call)
/// at which family `f` started a bootstrap round. `forbid` must not be
/// asked again.
async fn watch_rounds(
    a: &mut Actor,
    sockets: &[SendSocket],
    f: usize,
    forbid: SocketAddr,
    secs: u64,
) -> Vec<u64> {
    let mut times = Vec::new();
    let mut last = a.rebootstrap[f].last;
    let mut out = a.pending_addrs.contains_key(&forbid);
    for t in 1..=secs {
        tokio::time::advance(Duration::from_secs(1)).await;
        a.maintain(sockets);
        let now_out = a.pending_addrs.contains_key(&forbid);
        assert!(!now_out || out, "{forbid} asked again at {t} s");
        out = now_out;
        if a.rebootstrap[f].last != last {
            times.push(t);
            last = a.rebootstrap[f].last;
        }
    }
    times
}

/// Runs `secs` one-second ticks and returns the seconds (since the
/// call) at which a query to `watch` went out. `forbid` must never be
/// asked. `on_query` runs after each new query to `watch`.
async fn watch_queries(
    a: &mut Actor,
    sockets: &[SendSocket],
    watch: SocketAddr,
    forbid: Option<SocketAddr>,
    secs: u64,
    mut on_query: impl FnMut(&mut Actor),
) -> Vec<u64> {
    let mut times = Vec::new();
    let mut out = a.pending_addrs.contains_key(&watch);
    for t in 1..=secs {
        tokio::time::advance(Duration::from_secs(1)).await;
        a.maintain(sockets);
        if let Some(f) = forbid {
            assert!(!a.pending_addrs.contains_key(&f), "{f} asked at {t} s");
        }
        let now_out = a.pending_addrs.contains_key(&watch);
        if now_out && !out {
            times.push(t);
            on_query(a);
        }
        out = now_out;
    }
    times
}

/// The gaps between `start` and each time, and between the times.
fn gaps(times: &[u64]) -> Vec<u64> {
    let mut prev = 0;
    times
        .iter()
        .map(|t| {
            let g = t - prev;
            prev = *t;
            g
        })
        .collect()
}

/// Each gap is the expected wait, or a little more: a maintenance
/// lookup still out (a bucket refresh) holds a round back a few ticks.
fn assert_gaps(got: &[u64], want: &[u64]) {
    assert!(got.len() >= want.len(), "gaps {got:?}, want {want:?}");
    for (g, w) in got.iter().zip(want) {
        assert!(
            *g >= *w && *g < *w + 30,
            "gaps {got:?}, want about {want:?}"
        );
    }
}

/// The routers of `fixture()`'s actor, one per family.
fn routers() -> (SocketAddr, SocketAddr) {
    (unbound(false, 7), unbound(true, 7))
}

#[tokio::test(start_paused = true)]
// The lock is held across ticks on purpose: see [`ROUTER_WARNING`].
#[allow(clippy::await_holding_lock)]
async fn only_the_thin_family_rebootstraps_and_it_backs_off() {
    // Its rounds can warn `dht.bootstrap_unreachable`: see [`ROUTER_WARNING`].
    let _lock = ROUTER_WARNING.lock().unwrap_or_else(|e| e.into_inner());
    let warnings = || crate::log_events::BOOTSTRAP_UNREACHABLE::EVENT.count();
    let (mut a, mut sockets) = fixture();
    a.cfg.bootstrap = vec!["router.invalid:6881".into()];
    let warned = warnings();
    let v6 = add_v6(&mut a, &mut sockets);
    let (r4, r6) = routers();
    a.bootstrap = vec![r4, r6];
    make_healthy(&mut a, 0, 100);
    a.start_bootstrap(&sockets, Vec::new());
    assert!(
        a.pending_addrs.contains_key(&r4),
        "the start asks every family's routers"
    );
    let start = a.rebootstrap[0].last;
    assert!(start.is_some() && a.rebootstrap[v6].last == start);
    // IPv6 never fills; IPv4 is healthy, so neither its routers nor a
    // round of its own come again. The v6 rounds back off to 15 minutes.
    let times = watch_rounds(&mut a, &sockets, v6, r4, 3000).await;
    assert_eq!(a.rebootstrap[0].last, start, "no IPv4 round");
    // IPv4 joined: IPv6's silent routers don't make the bootstrap
    // unreachable.
    assert_eq!(warnings(), warned, "no dht.bootstrap_unreachable");
    assert_gaps(&gaps(&times), &[30, 60, 120, 240, 480, 900, 900]);
}

#[tokio::test(start_paused = true)]
async fn churn_doesnt_hold_a_thin_family_at_the_shortest_wait() {
    let (mut a, sockets) = fixture();
    let (r4, _) = routers();
    a.bootstrap = vec![r4];
    let mut last = add_node(&mut a, 0, 0, 200);
    a.start_bootstrap(&sockets, Vec::new());
    // Each round, one node joins and another leaves: the size stays put.
    let mut port = 201;
    let times = watch_queries(&mut a, &sockets, r4, None, 2000, |a| {
        let n = add_node(a, 0, (port - 200) as usize, port);
        a.families[0].table.remove(&last.id);
        last = n;
        port += 1;
    })
    .await;
    assert_gaps(&gaps(&times), &[30, 60, 120, 240, 480, 900]);
}

/// The size goes up one round and back down the next (n, n+1, n, …):
/// only passing its high-water mark, not growth since the last round,
/// resets the wait, so it still backs off.
#[tokio::test(start_paused = true)]
async fn a_thin_family_whose_size_oscillates_still_backs_off() {
    let (mut a, sockets) = fixture();
    let (r4, _) = routers();
    a.bootstrap = vec![r4];
    add_node(&mut a, 0, 0, 250);
    a.start_bootstrap(&sockets, Vec::new());
    let mut extra: Option<NodeInfo> = None;
    let times = watch_queries(&mut a, &sockets, r4, None, 2500, |a| match extra.take() {
        Some(n) => {
            a.families[0].table.remove(&n.id);
        }
        None => extra = Some(add_node(a, 0, 1, 251)),
    })
    .await;
    // The first rise (to 2) passes the high-water mark once; after that
    // the size never passes 2 again.
    assert_gaps(&gaps(&times), &[30, 60, 30, 60, 120, 240, 480, 900]);
}

/// A table flapping around [`HEALTHY_NODES`] (healthy a tick, thin
/// again) still backs off: a short healthy spell doesn't start its
/// schedule over.
#[tokio::test(start_paused = true)]
async fn a_family_flapping_around_healthy_still_backs_off() {
    let (mut a, sockets) = fixture();
    let (r4, _) = routers();
    a.bootstrap = vec![r4];
    for level in 0..HEALTHY_NODES - 1 {
        add_node(&mut a, 0, level, 800 + level as u16);
    }
    let last = NodeInfo {
        id: at_level(a.ids[0], HEALTHY_NODES - 1, 0xee),
        addr: unbound(false, 900),
    };
    a.start_bootstrap(&sockets, Vec::new());
    let mut times = Vec::new();
    let (mut out, mut healthy) = (true, false);
    for t in 1..=2500u64 {
        tokio::time::advance(Duration::from_secs(1)).await;
        a.maintain(&sockets);
        if healthy {
            // One tick seen healthy, then thin again.
            assert!(!a.rebootstrap[0].thin);
            a.families[0].table.remove(&last.id);
            healthy = false;
        }
        let now_out = a.pending_addrs.contains_key(&r4);
        if now_out && !out {
            times.push(t);
            // Everyone answers, so no bad entry gives up its slot to
            // `last` instead of the table growing.
            let now = a.now_secs();
            let known: Vec<NodeInfo> = a.families[0].table.entries().map(|e| e.info).collect();
            for n in known.into_iter().chain([last]) {
                a.families[0].table.insert(n, Contact::Response, now);
            }
            assert!(a.families[0].table.len() >= HEALTHY_NODES);
            healthy = true;
        }
        out = now_out;
    }
    let g = gaps(&times);
    assert!(g.len() >= 6, "rounds at {times:?}");
    assert!(g.iter().any(|g| *g >= 480), "backed off: gaps {g:?}");
}

#[tokio::test(start_paused = true)]
async fn a_growing_thin_family_keeps_the_shortest_wait_and_a_new_thin_spell_starts_over() {
    let (mut a, sockets) = fixture();
    let (r4, _) = routers();
    a.bootstrap = vec![r4];
    a.start_bootstrap(&sockets, Vec::new());
    // After the first round, a node joins each round: every round from
    // the second on finds the table past its high-water mark. The first
    // found nothing new since the start, so it backed off once.
    let mut level = 0;
    let times = watch_queries(&mut a, &sockets, r4, None, 180, |a| {
        // The nodes so far answer (none goes bad and loses its slot).
        let now = a.now_secs();
        let known: Vec<NodeInfo> = a.families[0].table.entries().map(|e| e.info).collect();
        for n in known {
            a.families[0].table.insert(n, Contact::Response, now);
        }
        add_node(a, 0, level, 300 + level as u16);
        level += 1;
    })
    .await;
    assert_gaps(&gaps(&times), &[30, 60, 30, 30, 30]);

    // Let it back off, then fill it, then empty it: thin again, its
    // schedule starts over at once and then at 30 s.
    let times = watch_queries(&mut a, &sockets, r4, None, 1000, |_| {}).await;
    assert!(
        gaps(&times).iter().any(|g| *g >= 240),
        "backed off: {times:?}"
    );
    a.families[0].table = RoutingTable::new(a.ids[0], false);
    make_healthy(&mut a, 0, 400);
    // Healthy for good (15 min), not a flap.
    for _ in 0..=MAX_REBOOTSTRAP_TICKS {
        tokio::time::advance(Duration::from_secs(1)).await;
        a.maintain(&sockets);
    }
    let ids: Vec<NodeId> = a.families[0].table.entries().map(|e| e.info.id).collect();
    for id in ids.iter().skip(4) {
        a.families[0].table.remove(id);
    }
    let times = watch_queries(&mut a, &sockets, r4, None, 100, |_| {}).await;
    assert!(
        times.first().is_some_and(|t| *t <= 30),
        "at once: {times:?}"
    );
    assert_gaps(&gaps(&times[..2])[1..], &[30]);
}

#[tokio::test(start_paused = true)]
async fn an_empty_table_asks_its_saved_nodes_again_until_it_is_healthy() {
    let (mut a, sockets) = fixture();
    let saved = NodeInfo {
        id: NodeId([0x99; 20]),
        addr: unbound(false, 11),
    };
    a.start_bootstrap(&sockets, vec![saved]);
    assert!(a.pending_addrs.contains_key(&saved.addr));
    // The start timed out on it (no network yet); the re-bootstrap asks
    // it again rather than no one.
    let times = watch_queries(&mut a, &sockets, saved.addr, None, 100, |_| {}).await;
    assert!(!times.is_empty(), "the saved node is asked again");
    assert_eq!(times[0], 30);
    // Once healthy, its saved nodes are let go.
    make_healthy(&mut a, 0, 500);
    tokio::time::advance(Duration::from_secs(1)).await;
    a.maintain(&sockets);
    assert!(a.seed_nodes.is_empty());
    // And a table that isn't empty isn't seeded with them anyway.
    let (mut b, sockets) = fixture();
    b.start_bootstrap(&sockets, vec![saved]);
    add_node(&mut b, 0, 0, 600);
    let times = watch_queries(&mut b, &sockets, saved.addr, None, 100, |_| {}).await;
    assert!(times.is_empty(), "asked at {times:?}");
}

#[tokio::test(start_paused = true)]
async fn a_bucket_with_no_live_node_is_refreshed_once_per_interval() {
    let (mut a, sockets) = fixture();
    // Only refresh lookups: no sampling's exploration.
    a.cfg.harvest.sample = false;
    make_healthy(&mut a, 0, 700);
    tokio::time::advance(Duration::from_secs(REFRESH_AFTER_SECS + 1)).await;
    let before = a.next_lookup;
    a.maintain(&sockets);
    let started = a.next_lookup - before;
    assert_eq!(started, 2, "two stale buckets' refreshes per tick");
    // Every lookup ends (nobody answers), and the next ticks refresh
    // other buckets, never the same one again within the interval.
    let mut targets = Vec::new();
    for _ in 0..60 {
        for l in a.lookups.values() {
            if !targets.contains(&l.target) {
                targets.push(l.target);
            }
        }
        tokio::time::advance(Duration::from_secs(1)).await;
        a.maintain(&sockets);
    }
    let buckets = a.families[0].table.bucket_count();
    let mut levels: Vec<usize> = targets
        .iter()
        .map(|t| crate::routing::prefix_len(&a.ids[0], t).min(buckets - 1))
        .collect();
    let all = levels.len();
    levels.sort_unstable();
    levels.dedup();
    assert_eq!(levels.len(), all, "a bucket refreshed twice: {targets:?}");
    let now = a.now_secs();
    assert!(
        a.families[0]
            .table
            .refresh_targets(now, || [0; 20])
            .is_empty(),
        "every bucket refreshed, none due again"
    );
}

/// The routers' names are looked up again on the rebootstrap backoff
/// while no router is known; an empty answer keeps the list, a new one
/// replaces it and starts a round at once.
#[tokio::test(start_paused = true)]
// The lock is held across ticks on purpose: see [`ROUTER_WARNING`].
#[allow(clippy::await_holding_lock)]
async fn router_names_are_looked_up_again_with_backoff() {
    // Its rounds can warn `dht.bootstrap_unreachable`: see [`ROUTER_WARNING`].
    let _lock = ROUTER_WARNING.lock().unwrap_or_else(|e| e.into_inner());
    let (mut a, sockets) = fixture();
    a.cfg.bootstrap = vec!["router.invalid:6881".into()];
    a.start_bootstrap(&sockets, Vec::new());
    assert!(!a.take_resolve(), "the start's own lookup was the run's");
    let mut asked = Vec::new();
    for t in 1..=1000u64 {
        tokio::time::advance(Duration::from_secs(1)).await;
        a.maintain(&sockets);
        if a.take_resolve() {
            asked.push(t);
            a.on_resolved(Vec::new());
        }
    }
    assert_eq!(asked, [30, 90, 210, 450, 930]);
    assert!(a.bootstrap.is_empty());

    // The next lookup answers: the round starts on the next tick and the
    // warning is re-armed.
    let router = unbound(false, 12);
    for _ in 0..1000 {
        tokio::time::advance(Duration::from_secs(1)).await;
        a.maintain(&sockets);
        if a.take_resolve() {
            break;
        }
    }
    a.seed_warned = true;
    a.on_resolved(vec![router]);
    assert_eq!(a.bootstrap, [router]);
    assert!(!a.seed_warned);
    tokio::time::advance(Duration::from_secs(1)).await;
    a.maintain(&sockets);
    assert!(a.pending_addrs.contains_key(&router));

    // The router answers (an error reply proves it's there): the name
    // lookups' backoff starts over.
    assert!(a.resolve.step > 1);
    let tid = super::tests::pretend_seed_sent(&mut a, router);
    let bytes = tid.to_be_bytes();
    let msg = Message {
        transaction_id: &bytes,
        version: None,
        ip: None,
        read_only: false,
        body: Body::Error(ErrorBody {
            code: error_code::GENERIC,
            message: b"busy",
        }),
    };
    a.on_response(&sockets, 0, &msg, None, router);
    assert_eq!(a.resolve.step, 0);
    // And its wait too: if the router goes silent again, the next lookup
    // may start at once, then waits 30 s, not the old 15 minutes.
    let now = Instant::now();
    a.want_resolve(now);
    assert!(a.take_resolve(), "the old wait still held");
    assert_eq!(a.resolve.next, Some(now + backoff(a.cfg.tick, 0)));
}

/// A DNS answer in another order, or missing a name that timed out,
/// isn't a new router list: no extra round, no re-armed warning.
#[test]
fn a_reordered_or_partial_answer_is_not_a_new_router_list() {
    let (mut a, _sockets) = fixture();
    let (r1, r2) = (unbound(false, 13), unbound(false, 14));
    a.bootstrap = vec![r1, r2];
    a.rebootstrap = vec![Rebootstrap {
        last: Some(Instant::now()),
        thin: true,
        ..Rebootstrap::default()
    }];
    a.seed_warned = true;
    for answer in [vec![r2, r1], vec![r1], vec![r2, r2]] {
        a.on_resolved(answer);
        assert_eq!(a.bootstrap, [r1, r2]);
        assert!(a.seed_warned && a.rebootstrap[0].last.is_some());
    }
    // A router it didn't have is new: the list changes and the warning
    // re-arms, but the family already had routers, so its schedule holds.
    let r3 = unbound(false, 15);
    a.on_resolved(vec![r1, r3]);
    assert_eq!(a.bootstrap, [r1, r3]);
    assert!(!a.seed_warned && a.rebootstrap[0].last.is_some());
    // A family with no router asks its first ones at once.
    a.bootstrap.clear();
    a.on_resolved(vec![r1]);
    assert_eq!(a.bootstrap, [r1]);
    assert!(a.rebootstrap[0].last.is_none());
}

#[tokio::test(start_paused = true)]
// The lock is held across ticks on purpose: see [`ROUTER_WARNING`].
#[allow(clippy::await_holding_lock)]
async fn addresses_alone_or_a_guard_never_look_names_up() {
    // Its rounds can warn `dht.bootstrap_unreachable`: see [`ROUTER_WARNING`].
    let _lock = ROUTER_WARNING.lock().unwrap_or_else(|e| e.into_inner());
    let guard = lodestar_network_policy::iface::Guard::new(
        lodestar_network_policy::iface::Interface::parse("lo").unwrap(),
    );
    for (names, guard) in [
        (vec!["192.0.2.1:6881".to_string()], None),
        (vec!["router.invalid:6881".to_string()], Some(guard)),
    ] {
        let (mut a, sockets) = fixture();
        a.cfg.bootstrap = names;
        a.cfg.guard = guard;
        a.start_bootstrap(&sockets, Vec::new());
        for _ in 0..1000 {
            tokio::time::advance(Duration::from_secs(1)).await;
            a.maintain(&sockets);
            assert!(!a.take_resolve());
        }
    }
}

/// DHT-06 end to end: a start whose lookup fails (DNS not up yet) looks
/// the name up again and joins through the router it then finds.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
// The lock spans the run on purpose: its other holder is a plain test
// on another thread, so no task of this runtime can wait on it.
#[allow(clippy::await_holding_lock)]
async fn a_start_without_dns_joins_once_the_names_resolve() {
    // This run's first round warns `dht.bootstrap_unreachable`, whose
    // count is process-wide; hold the lock that keeps it apart from the
    // test that counts it exactly.
    let _lock = ROUTER_WARNING.lock().unwrap_or_else(|e| e.into_inner());
    let router = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    router.set_nonblocking(true).unwrap();
    let router_addr = router.local_addr().unwrap();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let lookup: Arc<LookupFn> = Arc::new({
        let calls = Arc::clone(&calls);
        move |_: &str| {
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                Err(std::io::Error::other("no network yet"))
            } else {
                Ok(vec![router_addr])
            }
        }
    });
    let cfg = Config {
        bind: vec![SocketAddr::from(([127, 0, 0, 1], 0))],
        bootstrap: vec!["router.invalid:6881".into()],
        allow_private: true,
        // Rounds and lookups back off from 30 ticks: 300 ms here.
        tick: Duration::from_millis(10),
        ..Config::default()
    };
    let (recv, send) = super::super::bind(cfg.bind[0], None).unwrap();
    let node = recv.local_addr().unwrap();
    let sockets = vec![(RecvSocket::Udp(recv), SendSocket::Udp(send))];
    let (_commands, command_rx) = mpsc::channel(8);
    let (stop, stop_rx) = watch::channel(false);
    let rng = <StdRng as rand::SeedableRng>::seed_from_u64(5);
    let task = tokio::spawn(run_with(
        cfg,
        sockets,
        rng,
        Arc::new(Stats::default()),
        command_rx,
        stop_rx,
        None,
        lookup,
        LOOKUP_TIMEOUT,
    ));
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut buf = [0u8; 1500];
    let query = loop {
        // Only this node's packets: another test's node may send here.
        if let Ok((n, from)) = router.recv_from(&mut buf)
            && from == node
        {
            break buf[..n].to_vec();
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the router was never asked; lookups: {}",
            calls.load(Ordering::SeqCst)
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert!(calls.load(Ordering::SeqCst) >= 2, "looked up again");
    let msg = crate::krpc::parse(&query).unwrap();
    assert!(
        matches!(&msg.body, Body::Query(q) if matches!(q.method, Method::FindNode { .. })),
        "a find_node to the router"
    );
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("the run ends at the stop")
        .unwrap()
        .unwrap();
}
