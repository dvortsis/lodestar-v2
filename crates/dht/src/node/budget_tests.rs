//! The per-lookup query budget, against the real actor: however its
//! responders answer, one lookup sends at most [`MAX_LOOKUP_QUERIES`]
//! queries and then ends.

use std::collections::HashSet;

use super::*;
use crate::node::lookup::MAX_LOOKUP_QUERIES;
use proptest::prelude::*;
use rand::SeedableRng;

fn actor() -> (Actor, Vec<SendSocket>) {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    let addr = socket.local_addr().unwrap();
    let cfg = Config {
        bind: vec![addr],
        bootstrap: vec![],
        allow_private: true,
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
        StdRng::seed_from_u64(11),
    );
    (a, vec![SendSocket::Udp(socket)])
}

/// Queries out for lookup `lid` that haven't been answered yet.
fn out_for(a: &Actor, lid: u32, seen: &mut HashSet<u64>) -> Vec<(u64, SocketAddr, NodeId)> {
    let mut out: Vec<_> = a
        .pending
        .iter()
        .filter(|(t, p)| matches!(p.purpose, Purpose::Lookup(l) if l == lid) && !seen.contains(t))
        // A router's query has no id yet: answer as a node of its own.
        .map(|(t, p)| (*t, p.to, p.id.unwrap_or(NodeId([0xee; 20]))))
        .collect();
    out.sort_unstable_by_key(|(t, ..)| *t);
    for (t, ..) in &out {
        seen.insert(*t);
    }
    out
}

fn respond(a: &mut Actor, sockets: &[SendSocket], from: SocketAddr, tid: u64, r: &Response<'_>) {
    let bytes = tid.to_be_bytes();
    let msg = Message {
        transaction_id: &bytes,
        version: None,
        ip: None,
        read_only: false,
        body: Body::Response(r.clone()),
    };
    a.on_response(sockets, 0, &msg, Some(r), from);
}

/// An id at XOR distance `d` (in its top four bytes) from `target`: a
/// smaller `d` is closer.
fn at_distance(target: NodeId, d: u32) -> NodeId {
    let mut id = target.0;
    for (b, x) in id.iter_mut().zip(d.to_be_bytes()) {
        *b ^= x;
    }
    NodeId(id)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// However its responders answer, even when every reply names closer
    /// nodes, a lookup sends at most its budget and then ends.
    #[test]
    fn a_lookup_sends_at_most_its_budget_and_ends(
        fanout in 1usize..8,
        hosts in 1u8..6,
        get_peers: bool,
    ) {
        let (mut a, sockets) = actor();
        let target = NodeId([0x55; 20]);
        let first = NodeInfo {
            id: at_distance(target, u32::MAX),
            addr: SocketAddr::from(([127, 0, 1, 1], 9)),
        };
        let info_hash = get_peers.then_some(InfoHash(target.0));
        a.start_lookup(&sockets, 0, target, &[first], &[], info_hash);
        let lid = *a.lookups.keys().next().expect("the lookup started");
        let mut seen = HashSet::new();
        let mut next = 0u32;
        let mut sent = 0usize;
        // Far more rounds than the budget allows queries.
        for _ in 0..4 * MAX_LOOKUP_QUERIES {
            let mut out = out_for(&a, lid, &mut seen);
            if out.is_empty() && a.lookups.contains_key(&lid) {
                // Sends held back by the rate limits: drive it again.
                a.drive_lookup(&sockets, lid);
                out = out_for(&a, lid, &mut seen);
            }
            if out.is_empty() {
                break;
            }
            for (tid, to, id) in out {
                sent += 1;
                let nodes: Vec<NodeInfo> = (0..fanout)
                    .map(|_| {
                        next += 1;
                        NodeInfo {
                            id: at_distance(target, u32::MAX - next),
                            // Loopback, on ports nothing listens on.
                            addr: SocketAddr::from((
                                [127, 0, 2, (next % u32::from(hosts)) as u8 + 1],
                                1 + (next % 1000) as u16,
                            )),
                        }
                    })
                    .collect();
                let raw = compact::encode_nodes(&nodes, false);
                let r = Response {
                    id,
                    nodes: CompactNodes::v4(&raw).unwrap(),
                    token: Some(b"tok"),
                    ..Default::default()
                };
                respond(&mut a, &sockets, to, tid, &r);
            }
        }
        // Replies keep naming closer nodes: the lookup runs to its budget.
        prop_assert_eq!(sent, MAX_LOOKUP_QUERIES);
        prop_assert!(!a.lookups.contains_key(&lid), "the lookup ended");
    }

    /// Routers count against the budget too: a lookup started from more
    /// routers than its budget sends at most the budget in all.
    #[test]
    fn routers_count_against_the_budget(routers in MAX_LOOKUP_QUERIES + 1..2 * MAX_LOOKUP_QUERIES) {
        let (mut a, sockets) = actor();
        let target = NodeId([0x55; 20]);
        let seeds: Vec<SocketAddr> = (0..routers)
            .map(|i| SocketAddr::from(([127, 0, 3, 1], 1 + i as u16)))
            .collect();
        a.start_lookup(&sockets, 0, target, &[], &seeds, None);
        let lid = *a.lookups.keys().next().expect("the lookup started");
        let mut seen = HashSet::new();
        let mut next = 0u32;
        let mut sent = 0usize;
        for _ in 0..4 * MAX_LOOKUP_QUERIES {
            let mut out = out_for(&a, lid, &mut seen);
            if out.is_empty() && a.lookups.contains_key(&lid) {
                a.drive_lookup(&sockets, lid);
                out = out_for(&a, lid, &mut seen);
            }
            if out.is_empty() {
                break;
            }
            for (tid, to, id) in out {
                sent += 1;
                next += 1;
                let nodes = [NodeInfo {
                    id: at_distance(target, u32::MAX - next),
                    addr: SocketAddr::from(([127, 0, 4, 1], 1 + (next % 1000) as u16)),
                }];
                let raw = compact::encode_nodes(&nodes, false);
                let r = Response {
                    id,
                    nodes: CompactNodes::v4(&raw).unwrap(),
                    ..Default::default()
                };
                respond(&mut a, &sockets, to, tid, &r);
            }
        }
        prop_assert!(sent <= MAX_LOOKUP_QUERIES, "sent {sent}");
        prop_assert!(!a.lookups.contains_key(&lid), "the lookup ended");
    }
}
