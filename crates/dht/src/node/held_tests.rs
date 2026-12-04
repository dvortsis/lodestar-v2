//! [`Config::held`], against the real actor: the node doesn't serve
//! hashes the content filter holds, and serves every other hash as
//! before. The filter is read per query, so a hash held after the node
//! learned it is covered at once.

use std::collections::HashSet;
use std::sync::Mutex;

use super::*;
use crate::node::HeldFilter;
use proptest::prelude::*;
use rand::SeedableRng;

type Shared = Arc<Mutex<HashSet<[u8; 20]>>>;

fn actor(held: &Shared) -> (Actor, Vec<SendSocket>) {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    let addr = socket.local_addr().unwrap();
    let set = held.clone();
    let cfg = Config {
        bind: vec![addr],
        bootstrap: vec![],
        allow_private: true,
        held: Some(HeldFilter::new(move |h| set.lock().unwrap().contains(&h.0))),
        ..Default::default()
    };
    let a = Actor::new(
        cfg,
        Arc::new(Stats::default()),
        vec![addr],
        None,
        vec![],
        None,
        Instant::now(),
        StdRng::seed_from_u64(13),
    );
    (a, vec![SendSocket::Udp(socket)])
}

/// A loopback querier's socket.
fn querier() -> std::net::UdpSocket {
    let p = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    p.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    p
}

/// Sends `method` to the node from `p`; returns the reply's bytes, if one
/// is expected.
fn ask(
    a: &mut Actor,
    sockets: &[SendSocket],
    p: &std::net::UdpSocket,
    method: Method<'_>,
) -> Vec<u8> {
    let msg = Message {
        transaction_id: b"qq",
        version: None,
        ip: None,
        read_only: true,
        body: Body::Query(Query {
            id: NodeId([9; 20]),
            method,
        }),
    };
    let Body::Query(q) = &msg.body else {
        unreachable!()
    };
    a.on_query(sockets, 0, &msg, q, p.local_addr().unwrap());
    let mut buf = vec![0u8; 4096];
    let (n, _) = p.recv_from(&mut buf).expect("a reply within the deadline");
    buf.truncate(n);
    buf
}

fn hash(i: u8) -> InfoHash {
    let mut h = [0x70; 20];
    h[0] = i;
    InfoHash(h)
}

fn get_peers(h: InfoHash) -> Method<'static> {
    Method::GetPeers {
        info_hash: h,
        want: Want::default(),
        scrape: true,
        noseed: false,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    /// The node learns `n` hashes and has peers for each; then some of them
    /// become held. Samples, `num`, `get_peers` values and BEP 33 filters
    /// leave out exactly the held ones, and an announce for a held hash
    /// isn't stored.
    #[test]
    fn the_node_serves_no_held_hash(held_mask in proptest::collection::vec(any::<bool>(), 1..20)) {
        let held: Shared = Arc::default();
        let (mut a, sockets) = actor(&held);
        let p = querier();
        let me = p.local_addr().unwrap();
        // A proven querier, so BEP 33 filters would be sent.
        a.answered.insert(me.ip(), Instant::now());
        let now = Instant::now();
        let hashes: Vec<InfoHash> = (0..held_mask.len() as u8).map(hash).collect();
        for (i, h) in hashes.iter().enumerate() {
            a.harvest_hash(*h, Source::Sample, Vec::new());
            for port in 0..3u16 {
                let peer = SocketAddr::from(([10, 3, i as u8, 1], 2000 + port));
                a.peer_store.announce(*h, peer, port == 0, now);
            }
        }
        // Held after the node learned them.
        for (h, on) in hashes.iter().zip(&held_mask) {
            if *on {
                held.lock().unwrap().insert(h.0);
            }
        }
        let open: HashSet<InfoHash> = hashes
            .iter()
            .zip(&held_mask)
            .filter(|(_, on)| !**on)
            .map(|(h, _)| *h)
            .collect();

        let raw = ask(&mut a, &sockets, &p, Method::SampleInfohashes {
            target: NodeId([1; 20]),
            want: Want::default(),
        });
        let Body::Response(r) = krpc::parse(&raw).unwrap().body else {
            panic!("a response");
        };
        let samples: HashSet<InfoHash> = r.samples.expect("samples").iter().collect();
        prop_assert_eq!(&samples, &open);
        prop_assert_eq!(r.num, Some(open.len() as u32));

        for h in &hashes {
            let raw = ask(&mut a, &sockets, &p, get_peers(*h));
            let Body::Response(r) = krpc::parse(&raw).unwrap().body else {
                panic!("a response");
            };
            let served = open.contains(h);
            prop_assert_eq!(!r.values.is_empty(), served, "values for {:?}", h);
            prop_assert_eq!(r.seeds_bloom.is_some(), served, "filters for {:?}", h);
            prop_assert!(r.token.is_some(), "a token either way");
        }

        // A new announce: stored when open, not when held.
        let token = a.tokens.issue(&me.ip());
        for h in &hashes {
            let before = a.peer_store.peers(h, false, false, Instant::now()).len();
            ask(&mut a, &sockets, &p, Method::AnnouncePeer {
                info_hash: *h,
                port: 7000,
                implied_port: false,
                token: &token,
                seed: false,
            });
            let after = a.peer_store.peers(h, false, false, Instant::now()).len();
            if open.contains(h) {
                prop_assert_eq!(after, before + 1);
            } else {
                prop_assert_eq!(after, before, "an announce for a held hash isn't stored");
            }
        }
    }
}

/// A hash held before the node sees it never enters the sample window.
#[test]
fn a_held_hash_never_enters_the_samples() {
    let held: Shared = Arc::default();
    held.lock().unwrap().insert(hash(1).0);
    let (mut a, _sockets) = actor(&held);
    a.harvest_hash(hash(1), Source::Sample, Vec::new());
    a.harvest_hash(hash(2), Source::Sample, Vec::new());
    assert_eq!(a.recent.iter().copied().collect::<Vec<_>>(), vec![hash(2)]);
}
