//! Which queries the node answers, what its replies carry, and what a
//! failed reply changes.

use super::*;
use lodestar_network_policy::iface::{self, Guard, Interface, Link};
use rand::SeedableRng;

fn actor_with(allow_private: bool, sockets: Option<Vec<SendSocket>>) -> (Actor, Vec<SendSocket>) {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    let addr = socket.local_addr().unwrap();
    let cfg = Config {
        bind: vec![addr],
        bootstrap: vec![],
        allow_private,
        sample_start_delay: Some(Duration::ZERO),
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
    (a, sockets.unwrap_or_else(|| vec![SendSocket::Udp(socket)]))
}

fn encoded(method: Method<'_>, read_only: bool) -> Vec<u8> {
    Message {
        transaction_id: b"rq",
        version: None,
        ip: None,
        read_only,
        body: Body::Query(Query {
            id: NodeId([0x5a; 20]),
            method,
        }),
    }
    .encode()
}

/// What the node did with one query: packets sent, send errors, and
/// routing-table entries.
fn outcome(a: &Actor) -> (u64, u64, usize) {
    let s = a.stats.snapshot();
    (s.packets_out, s.send_errors, a.families[0].table.len())
}

/// A loopback socket standing in for a querier, and its reply.
fn ask(a: &mut Actor, sockets: &[SendSocket], method: Method<'_>) -> Vec<u8> {
    let p = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    p.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    a.on_packet(sockets, 0, &encoded(method, true), p.local_addr().unwrap());
    let mut buf = vec![0u8; 4096];
    let (n, _) = p.recv_from(&mut buf).expect("a reply");
    buf.truncate(n);
    buf
}

fn response(raw: &[u8]) -> Response<'_> {
    let Body::Response(r) = krpc::parse(raw).unwrap().body else {
        panic!("a response");
    };
    r
}

#[test]
fn a_query_from_an_unusable_source_gets_no_answer() {
    let (mut a, sockets) = actor_with(true, None);
    let before = outcome(&a);
    for from in [
        "0.0.0.0:6881",
        "192.0.2.7:0",
        "255.255.255.255:6881",
        "224.0.0.1:6881",
        "[::]:6881",
        "0.1.2.3:6881",
        "240.0.0.1:6881",
        "[::ffff:0.1.2.3]:6881",
        "[ff02::1]:6881",
        "[::ffff:0.0.0.0]:6881",
    ] {
        let from: SocketAddr = from.parse().unwrap();
        a.on_packet(&sockets, 0, &encoded(Method::Ping, false), from);
        assert_eq!(outcome(&a), before, "{from}");
    }
    assert_eq!(a.stats.snapshot().queries_in, 0);
}

#[test]
fn a_query_from_a_private_source_gets_no_answer_by_default() {
    let (mut a, sockets) = actor_with(false, None);
    let before = outcome(&a);
    for from in [
        "10.9.0.1:6881",
        "100.64.0.1:6881",
        "127.0.0.1:6881",
        "[fd00::1]:6881",
        "[::ffff:10.0.0.1]:6881",
        "[fe80::1%2]:6881",
    ] {
        let from: SocketAddr = from.parse().unwrap();
        a.on_packet(&sockets, 0, &encoded(Method::Ping, false), from);
        assert_eq!(outcome(&a), before, "{from}");
    }
    assert_eq!(a.stats.snapshot().queries_in_unsolicited, 0);
    let from: SocketAddr = "10.9.0.1:6881".parse().unwrap();
    let token = a.tokens.issue(&from.ip());
    let announce = Method::AnnouncePeer {
        info_hash: InfoHash([0x61; 20]),
        port: 7000,
        implied_port: false,
        token: &token,
        seed: false,
    };
    a.on_packet(&sockets, 0, &encoded(announce, true), from);
    assert_eq!(a.peer_store.len(), 0);
    assert_eq!(outcome(&a), before);
}

#[test]
fn failed_sends_a_query_prompts_leave_the_interface_up() {
    let link = || Link {
        index: Some(1),
        addrs: vec!["127.0.0.1".parse().unwrap()],
    };
    let guard = Guard::with_probe(Interface::parse("lo").unwrap(), move |_| Ok(link()));
    assert!(matches!(guard.state(), iface::State::Up { .. }));
    let failing = vec![SendSocket::Failing(std::io::ErrorKind::NetworkDown)];
    let (mut a, sockets) = actor_with(true, Some(failing));
    a.cfg.guard = Some(guard.clone());
    let querier: SocketAddr = "192.0.2.7:6881".parse().unwrap();
    // Not read-only, so the node also pings the querier back.
    a.on_packet(&sockets, 0, &encoded(Method::Ping, false), querier);
    assert_eq!(
        a.stats.snapshot().send_errors,
        2,
        "the reply and the ping back were tried"
    );
    assert!(matches!(guard.state(), iface::State::Up { .. }));
    // A query the node starts itself that fails the same way still counts.
    let other: SocketAddr = "192.0.2.8:6881".parse().unwrap();
    a.try_query(&sockets, 0, other, None, Method::Ping, Purpose::Ping);
    assert_eq!(guard.state(), iface::State::Down(iface::Down::Down));
}

#[test]
fn a_reply_carries_no_filters_and_one_family() {
    let (mut a, sockets) = actor_with(true, None);
    a.families.push(Family {
        table: RoutingTable::new(a.ids[0], true),
        ipv6: true,
    });
    let now = a.now_secs();
    let v6 = NodeInfo {
        id: NodeId([0x12; 20]),
        addr: "[2001:db8::1]:6881".parse().unwrap(),
    };
    a.families[1].table.insert(v6, Contact::Response, now);
    let h = InfoHash([0x66; 20]);
    a.peer_store
        .announce(h, "192.0.2.8:6881".parse().unwrap(), true, Instant::now());
    // Whatever the querier's history with the node.
    let peer: SocketAddr = "127.0.0.1:9".parse().unwrap();
    let tid = a.tids.next_id().unwrap();
    a.pending.insert(
        tid,
        Pending {
            to: peer,
            id: None,
            sent: Instant::now(),
            family: 0,
            purpose: Purpose::Ping,
            hinted: false,
        },
    );
    let r = Response {
        id: NodeId([7; 20]),
        ..Default::default()
    };
    let bytes = tid.to_be_bytes();
    let msg = Message {
        transaction_id: &bytes,
        version: None,
        ip: None,
        read_only: false,
        body: Body::Response(r.clone()),
    };
    a.on_response(&sockets, 0, &msg, Some(&r), peer);

    let both = Want { v4: true, v6: true };
    let raw = ask(
        &mut a,
        &sockets,
        Method::GetPeers {
            info_hash: h,
            want: both,
            scrape: true,
            noseed: false,
        },
    );
    let got = response(&raw);
    assert_eq!(got.values.len(), 1);
    assert!(got.seeds_bloom.is_none() && got.peers_bloom.is_none());
    assert!(got.nodes6.is_empty());
    let raw = ask(
        &mut a,
        &sockets,
        Method::SampleInfohashes {
            target: NodeId([0x10; 20]),
            want: both,
        },
    );
    assert!(response(&raw).nodes6.is_empty());
}

#[test]
fn only_hashes_the_node_looked_up_or_sampled_are_offered() {
    let (mut a, sockets) = actor_with(true, None);
    let asked = InfoHash([0x71; 20]);
    let announced = InfoHash([0x72; 20]);
    let sampled = InfoHash([0x73; 20]);
    let looked_up = InfoHash([0x74; 20]);
    let from: SocketAddr = "192.0.2.9:6881".parse().unwrap();
    a.on_packet(
        &sockets,
        0,
        &encoded(
            Method::GetPeers {
                info_hash: asked,
                want: Want::default(),
                scrape: false,
                noseed: false,
            },
            true,
        ),
        from,
    );
    let token = a.tokens.issue(&from.ip());
    a.on_packet(
        &sockets,
        0,
        &encoded(
            Method::AnnouncePeer {
                info_hash: announced,
                port: 7000,
                implied_port: false,
                token: &token,
                seed: false,
            },
            true,
        ),
        from,
    );
    assert_eq!(a.stats.snapshot().harvested_get_peers, 1);
    assert_eq!(a.stats.snapshot().harvested_announce, 1);
    a.harvest_hash(sampled, Source::Sample, Vec::new());
    a.harvest_hash(looked_up, Source::Lookup, Vec::new());
    let raw = ask(
        &mut a,
        &sockets,
        Method::SampleInfohashes {
            target: NodeId([0x10; 20]),
            want: Want::default(),
        },
    );
    let got = response(&raw);
    let samples: Vec<InfoHash> = got.samples.expect("samples").iter().collect();
    assert_eq!(samples, [sampled, looked_up]);
}
