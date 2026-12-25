//! X-sampler-streak-metrics at the actor: a real node samples a peer that
//! answers everything but `sample_infohashes`, so each sample times out.
//! With `dht.sample_backoff_escalate` on, the first failure starts a streak
//! and the maintenance tick exports it with the sampler's record count;
//! with it off, the same failure starts none.

use std::net::SocketAddr;
use std::time::Duration;

use lodestar_dht::NodeId;
use lodestar_dht::krpc::{self, Body, Message, Method, Response};
use lodestar_dht::node::{Config, Intensity, Node, StatsSnapshot, StreakEvent};
use tokio::net::UdpSocket;
use tokio::task::JoinHandle;

mod wait;
use wait::wait_for;

fn config(bootstrap: Vec<String>, escalate: bool) -> Config {
    Config {
        bind: vec![SocketAddr::from(([127, 0, 0, 1], 0))],
        virtual_ids: 1,
        intensity: Intensity::Aggressive,
        bootstrap,
        state_path: None,
        sample_start_delay: Some(Duration::ZERO),
        allow_private: true,
        query_timeout: Duration::from_secs(1),
        tick: Duration::from_millis(50),
        save_every: Duration::from_secs(3600),
        read_only: false,
        harvest: Default::default(),
        deny: None,
        held: None,
        paused: false,
        restart: None,
        responder_hints: false,
        hint_first: false,
        lookup_end: false,
        soft_timeout: false,
        soft_timeout_after: lodestar_dht::node::SOFT_TIMEOUT,
        preset_slots: false,
        target_prefixes: false,
        utp: None,
        shard: None,
        sample_interval_scale: 1,
        may_start: None,
        sampler_cooldown_split: false,
        sample_backoff_escalate: escalate,
        guard: None,
    }
}

/// A peer that answers every query with a bare response (so the node
/// routes it and offers it to the sampler) except `sample_infohashes`,
/// which it ignores, so every sample of it times out.
async fn mute_sampler() -> (SocketAddr, JoinHandle<()>) {
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = socket.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let mut buf = vec![0u8; 2048];
        loop {
            let Ok((n, from)) = socket.recv_from(&mut buf).await else {
                return;
            };
            let Ok(m) = krpc::parse(&buf[..n]) else {
                continue;
            };
            let Body::Query(q) = m.body else {
                continue;
            };
            if matches!(q.method, Method::SampleInfohashes { .. }) {
                continue;
            }
            let reply = Message {
                transaction_id: m.transaction_id,
                version: None,
                ip: None,
                read_only: false,
                body: Body::Response(Response {
                    id: NodeId([0x5a; 20]),
                    ..Default::default()
                }),
            };
            let _ = socket.send_to(&reply.encode(), from).await;
        }
    });
    (addr, task)
}

fn event(s: &StatsSnapshot, e: StreakEvent) -> u64 {
    s.sample_streak_events[e as usize]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_first_failure_starts_a_streak_and_counts_a_record() {
    let (peer, task) = mute_sampler().await;
    let node = Node::start(config(vec![peer.to_string()], true), None)
        .await
        .unwrap();
    // The sample times out after the 1 s query timeout; give the slowest
    // runner the whole deadline beyond it.
    let started = wait_for(
        async || event(&node.stats(), StreakEvent::Started) >= 1,
        wait::DEADLINE + Duration::from_secs(5),
    )
    .await;
    let s = node.stats();
    assert!(started, "no streak started: {s:?}");
    assert!(s.sample_failures >= 1, "{s:?}");
    // The streak's record is still in the table (its 300 s cooldown runs),
    // and the gauges were stored on the same tick as the event's count.
    assert!(s.sample_known >= 1, "{s:?}");
    assert!(
        s.sample_known >= s.sample_cooling + s.sample_struck,
        "known holds the cooldowns and the streaks: {s:?}"
    );
    // Nothing ended it yet, and the peer was sampled once, so no other
    // event moved.
    for e in StreakEvent::ALL {
        if e != StreakEvent::Started {
            assert_eq!(event(&s, e), 0, "{}: {s:?}", e.as_str());
        }
    }
    node.shutdown().await.unwrap();
    task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_escalation_off_a_failure_starts_no_streak() {
    let (peer, task) = mute_sampler().await;
    let node = Node::start(config(vec![peer.to_string()], false), None)
        .await
        .unwrap();
    // Wait for a failure and a tick that stored the record after it.
    let failed = wait_for(
        async || {
            let s = node.stats();
            s.sample_failures >= 1 && s.sample_known >= 1 && s.sample_cooling >= 1
        },
        wait::DEADLINE + Duration::from_secs(5),
    )
    .await;
    let s = node.stats();
    assert!(failed, "no failed sample: {s:?}");
    assert_eq!(s.sample_streak_events, [0; StreakEvent::ALL.len()], "{s:?}");
    assert_eq!(s.sample_struck, 0, "{s:?}");
    node.shutdown().await.unwrap();
    task.abort();
}
