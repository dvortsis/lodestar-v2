//! The packed sampler against the one it replaced ([`Reference`]): the same
//! operations give the same answers, in the same order, at every step.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV6};

use proptest::prelude::*;

use super::reference::Sampler as Reference;
use super::table::{BlockKey, IpKey};
use super::*;
use crate::compact::NodeId;

/// The counts per IP, per block and per IPv6 /48.
pub(super) type Shares = (
    BTreeMap<IpKey, u32>,
    BTreeMap<BlockKey, u32>,
    BTreeMap<BlockKey, u32>,
);

#[derive(Debug, Clone)]
enum Op {
    Offer(SocketAddr),
    /// Offers many addresses of one place ([`crowd`]) and samples every
    /// other one, so that the shares fill.
    Crowd(u8, u8, u8),
    /// Takes the next candidate and samples it.
    Sample,
    /// Samples an address nobody offered.
    Reserve(SocketAddr),
    Complete(u8, u32, u8),
    Unsupported(u8),
    Fail(u8, bool),
    Abort(u8),
    /// A late answer under another token, which changes nothing.
    Stale(u8),
    Restore(SocketAddr, u32),
    Advance(Duration),
    Seal(u32),
}

/// Few enough addresses that they meet again, of every written form.
fn addr() -> impl Strategy<Value = SocketAddr> {
    let port = 1..4u16;
    prop_oneof![
        6 => (0..3u8, 0..6u8, port.clone())
            .prop_map(|(net, host, port)| ([93, 184, net, host], port).into()),
        4 => (0..2u16, 0..3u16, 0..4u16, port.clone()).prop_map(|(site, net, host, port)| {
            (Ipv6Addr::new(0x2a01, 0, site, net, 0, 0, 0, host), port).into()
        }),
        1 => (0..3u8, port.clone()).prop_map(|(host, port)| {
            (Ipv4Addr::new(93, 184, 0, host).to_ipv6_mapped(), port).into()
        }),
        1 => (1..3u32, port.clone()).prop_map(|(scope, port)| {
            SocketAddrV6::new(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1), port, 0, scope).into()
        }),
        1 => port.prop_map(|port| (Ipv4Addr::LOCALHOST, port).into()),
    ]
}

/// The `i`th address of a crowded place: a /24, one IP of it, an IPv6 /48,
/// or one /64 of it. Each has more addresses than its share.
fn crowd(place: u8, i: u8) -> SocketAddr {
    let v6 = |net: u8, host: u8, port: u16| {
        let ip = Ipv6Addr::new(0x2a01, 0, 7, net.into(), 0, 0, 0, host.into());
        (ip, port).into()
    };
    match place {
        0 => ([93, 184, 7, i % 14], 1 + u16::from(i / 14)).into(),
        1 => ([93, 184, 7, 1], 1 + u16::from(i)).into(),
        2 => v6(i % 7, i / 7 % 5, 1 + u16::from(i / 35)),
        _ => v6(1, i % 5, 1 + u16::from(i / 5)),
    }
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        8 => addr().prop_map(Op::Offer),
        2 => (0..4u8, 0..70u8, 1..80u8).prop_map(|(p, from, n)| Op::Crowd(p, from, n)),
        8 => Just(Op::Sample),
        2 => addr().prop_map(Op::Reserve),
        6 => (any::<u8>(), 0..30_000u32, 0..10u8).prop_map(|(i, s, k)| Op::Complete(i, s, k)),
        1 => any::<u8>().prop_map(Op::Unsupported),
        5 => (any::<u8>(), any::<bool>()).prop_map(|(i, reply)| Op::Fail(i, reply)),
        2 => any::<u8>().prop_map(Op::Abort),
        1 => any::<u8>().prop_map(Op::Stale),
        1 => (addr(), 1..30_000u32).prop_map(|(a, s)| Op::Restore(a, s)),
        // Ends are kept to the nanosecond.
        5 => (prop_oneof![1..5u64, 100..400u64, 5_000..30_000u64], 0..1_000_000_000u32)
            .prop_map(|(s, ns)| Op::Advance(Duration::new(s, ns))),
        1 => (1..30_000u32).prop_map(Op::Seal),
    ]
}

/// Both samplers, given the same calls.
struct Both {
    new: Sampler,
    old: Reference,
}

macro_rules! both {
    ($both:expr, $($call:tt)*) => {{
        let (new, old) = ($both.new.$($call)*, $both.old.$($call)*);
        prop_assert_eq!(&new, &old);
        new
    }};
}

impl Both {
    fn same(&mut self, now: Instant) -> Result<(), TestCaseError> {
        both!(self, known());
        both!(self, cooling());
        both!(self, inflight());
        both!(self, struck());
        both!(self, saturated());
        both!(self, frontier_len());
        both!(self, cooling_by_reason());
        both!(self, recount_cooling());
        both!(self, streak_events());
        both!(self, live_streaks());
        both!(self, restored_counts());
        both!(self, spill_counts());
        both!(self, spill_used());
        both!(self, full_time(now, true));
        let shares: Shares = (
            self.new.per_ip.iter().collect(),
            self.new.per_network.iter().collect(),
            self.new.per_allocation.iter().collect(),
        );
        prop_assert_eq!(shares, self.old.shares());
        let mut new: Vec<_> = self.new.restrictions(now).collect();
        let mut old: Vec<_> = self.old.restrictions(now).collect();
        new.sort_unstable();
        old.sort_unstable();
        prop_assert_eq!(new, old);
        Ok(())
    }

    /// [`Op::Crowd`]. The samples in flight go to `flying`.
    fn crowd(
        &mut self,
        addrs: impl Iterator<Item = SocketAddr>,
        token: &mut u64,
        flying: &mut Vec<(SocketAddr, u64)>,
        now: Instant,
    ) -> Result<(), TestCaseError> {
        for (n, addr) in addrs.enumerate() {
            let id = NodeId([addr.port() as u8; 20]);
            both!(self, offer(NodeInfo { id, addr }, now));
            if n % 2 == 0
                && let Some(n) = both!(self, next(now))
            {
                *token += 1;
                if both!(self, reserve(n.addr, *token, now)) {
                    flying.push((n.addr, *token));
                }
            }
        }
        Ok(())
    }
}

/// The crowded places do fill their shares, so the comparison sees every
/// limit reached.
#[test]
fn a_crowd_fills_every_share() {
    for (place, ip, block, allocation) in [
        (0, 5, MAX_PER_V4_NETWORK, 0),
        (1, MAX_PER_IP, MAX_PER_IP, 0),
        (2, 2, 10, MAX_PER_V6_ALLOCATION),
        (3, 4, MAX_PER_V6_NETWORK, MAX_PER_V6_NETWORK),
    ] {
        let mut b = Both {
            new: Sampler::with_capacity(400),
            old: Reference::with_capacity(400),
        };
        let now = Instant::now();
        let all = (0..150).map(|i| crowd(place, i));
        b.crowd(all, &mut 0, &mut Vec::new(), now).unwrap();
        b.same(now).unwrap();
        let (ips, blocks, allocations) = b.old.shares();
        let most = |m: Vec<u32>| m.into_iter().max().unwrap_or(0);
        assert_eq!(
            (
                most(ips.into_values().collect()),
                most(blocks.into_values().collect()),
                most(allocations.into_values().collect())
            ),
            (ip, block, allocation),
            "place {place}"
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]
    #[test]
    fn packed_and_plain_agree(
        ops in proptest::collection::vec(op(), 1..200),
        capacity in prop_oneof![2 => 1..24usize, 1 => 100..400usize],
        split in any::<bool>(),
        escalate in any::<bool>(),
    ) {
        let start = Instant::now();
        let mut now = start;
        let keys = [7, 11];
        let mut b = if split {
            Both {
                new: Sampler::split_with_capacity(capacity)
                    .with_escalation(escalate)
                    .with_spill_keys(keys, start),
                old: Reference::split_with_capacity(capacity)
                    .with_escalation(escalate)
                    .with_spill_keys(keys, start),
            }
        } else {
            Both {
                new: Sampler::with_capacity(capacity).with_escalation(escalate),
                old: Reference::with_capacity(capacity).with_escalation(escalate),
            }
        };
        let mut token = 0;
        let mut flying: Vec<(SocketAddr, u64)> = Vec::new();
        for op in ops {
            match op {
                Op::Offer(addr) => {
                    let id = NodeId([addr.port() as u8; 20]);
                    both!(b, offer(NodeInfo { id, addr }, now));
                }
                Op::Crowd(place, from, n) => {
                    let addrs = (from..from + n).map(|i| crowd(place, i));
                    b.crowd(addrs, &mut token, &mut flying, now)?;
                }
                Op::Sample => {
                    if let Some(n) = both!(b, next(now)) {
                        token += 1;
                        if both!(b, reserve(n.addr, token, now)) {
                            flying.push((n.addr, token));
                        }
                    }
                }
                Op::Reserve(addr) => {
                    token += 1;
                    if both!(b, reserve(addr, token, now)) {
                        flying.push((addr, token));
                    }
                }
                Op::Complete(i, secs, scale) if !flying.is_empty() => {
                    let (a, t) = flying.remove(usize::from(i) % flying.len());
                    let wait = Duration::from_secs(u64::from(secs));
                    both!(b, complete_scaled(a, t, wait, scale, now));
                }
                Op::Unsupported(i) if !flying.is_empty() => {
                    let (a, t) = flying.remove(usize::from(i) % flying.len());
                    both!(b, complete_unsupported(a, t, now));
                }
                Op::Fail(i, reply) if !flying.is_empty() => {
                    let (a, t) = flying.remove(usize::from(i) % flying.len());
                    if reply {
                        both!(b, fail_reply(a, t, MAX_INTERVAL, now));
                    } else {
                        both!(b, fail(a, t, MAX_INTERVAL, now));
                    }
                }
                Op::Abort(i) if !flying.is_empty() => {
                    let (a, t) = flying.remove(usize::from(i) % flying.len());
                    both!(b, abort(a, t));
                }
                Op::Stale(i) if !flying.is_empty() => {
                    let (a, t) = flying[usize::from(i) % flying.len()];
                    prop_assert!(!both!(b, abort(a, t + 1_000_000)));
                    prop_assert!(!both!(b, complete(a, t + 1_000_000, MIN_INTERVAL, now)));
                }
                Op::Restore(a, secs) if flying.is_empty() => {
                    let until = now + Duration::from_secs(u64::from(secs));
                    both!(b, restore(a, until));
                }
                Op::Advance(by) => {
                    now += by;
                    both!(b, prune(now));
                }
                Op::Seal(secs) => {
                    let until = now + Duration::from_secs(u64::from(secs));
                    both!(b, seal_in_flight(until));
                    // A clean stop: which of the sealed ones comes first
                    // was never defined, and nothing follows it.
                    b.same(now)?;
                    break;
                }
                _ => {}
            }
            b.same(now)?;
        }
    }
}

/// Every table full of addresses that share nothing, so each one counts
/// for itself in every table, and all of them replaced several times over:
/// the heap is the bound to the byte from the first node on, and the
/// longest search stays short.
#[test]
fn a_full_sampler_takes_its_bound_and_no_more() {
    let mut s = Sampler::default();
    assert_eq!(s.heap_bytes(), 0, "nothing before the first node");
    let mut now = Instant::now();
    let node = |i: u32| {
        let (hi, lo) = ((i >> 16) as u16, i as u16);
        NodeInfo {
            id: NodeId([1; 20]),
            addr: (Ipv6Addr::new(0x2a01, hi, lo, 0, 0, 0, 0, 1), 6881).into(),
        }
    };
    let (mut offered, mut token) = (0, 0);
    let mut longest = (0, 0);
    for _ in 0..4 {
        while s.known() < MAX_KNOWN {
            while s.offer(node(offered), now) {
                offered += 1;
            }
            assert_eq!(s.frontier_len(), MAX_FRONTIER);
            while let Some(n) = s.next(now) {
                token += 1;
                assert!(s.reserve(n.addr, token, now));
                assert_eq!(s.heap_bytes(), BYTES);
                if token % 2 == 0 {
                    assert!(s.complete(n.addr, token, MAX_INTERVAL, now));
                } else {
                    assert!(s.fail(n.addr, token, MAX_INTERVAL, now));
                }
            }
        }
        while s.offer(node(offered), now) {
            offered += 1;
        }
        assert_eq!((s.known(), s.frontier_len()), (MAX_KNOWN, MAX_FRONTIER));
        assert_eq!(s.heap_bytes(), BYTES);
        let (record, count) = s.longest_searches();
        longest = (longest.0.max(record), longest.1.max(count));
        now += MAX_INTERVAL;
        while s.cooling() > MAX_KNOWN / 2 {
            s.prune(now);
        }
    }
    println!("{BYTES} bytes; the longest searches: {longest:?} buckets");
    // The keys are random, so the bounds leave room: a longer one has no
    // chance worth naming.
    assert!(longest.0 <= 200 && longest.1 <= 1000, "{longest:?} buckets");
}
