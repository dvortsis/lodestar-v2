//! A small store of announced peers (BEP 5), so `get_peers` can be
//! answered with `values`. Bounded in hashes, in peers per hash and in
//! entries per source network; one entry per IP per hash. Entries expire
//! after 30 minutes, as announces are re-sent periodically. The
//! announce's `seed` flag is kept for BEP 33's `noseed`.

use std::collections::BTreeSet;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use tokio::time::Instant;

use super::transport::Map;

use lodestar_metainfo::InfoHash;

/// How long an announcement lives after its most recent refresh. The same
/// value is [`crate::PEER_TTL`], which the legal notice's 30-minute sentence
/// is checked against (LEGAL-3a).
pub(crate) const TTL: Duration = crate::PEER_TTL;
const MAX_HASHES: usize = 10_000;
const MAX_PEERS: usize = 50;
/// Entries one source network (an IPv4 /24 or an IPv6 /48) may hold
/// across the whole store.
const MAX_PER_NETWORK: usize = 256;

#[derive(Debug, Default)]
pub(crate) struct PeerStore {
    limits: Limits,
    map: Map<InfoHash, Vec<Entry>>,
    /// Each stored hash's most recent announce, in both directions.
    latest: Map<InfoHash, Instant>,
    by_latest: BTreeSet<(Instant, InfoHash)>,
    /// Entries held per source network.
    per_network: Map<(u8, u64), usize>,
}

/// The store's bounds: [`MAX_HASHES`], [`MAX_PEERS`] and
/// [`MAX_PER_NETWORK`], or smaller ones a test sets.
#[derive(Debug, Clone, Copy)]
struct Limits {
    hashes: usize,
    peers: usize,
    per_network: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            hashes: MAX_HASHES,
            peers: MAX_PEERS,
            per_network: MAX_PER_NETWORK,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    peer: SocketAddr,
    at: Instant,
    seed: bool,
}

/// `ip`'s source network: an IPv4 /24 or an IPv6 /48. A v4-mapped
/// address is its IPv4 network.
fn source_network(ip: IpAddr) -> (u8, u64) {
    match ip.to_canonical() {
        IpAddr::V4(v4) => (4, u64::from(u32::from(v4) >> 8)),
        IpAddr::V6(v6) => (6, (u128::from(v6) >> 80) as u64),
    }
}

impl PeerStore {
    pub fn announce(&mut self, hash: InfoHash, peer: SocketAddr, seed: bool, now: Instant) {
        let ip = peer.ip().to_canonical();
        let entry = Entry {
            peer,
            at: now,
            seed,
        };
        // The same IP again (any port): its entry is refreshed in place.
        if let Some(e) = self
            .map
            .get_mut(&hash)
            .and_then(|peers| peers.iter_mut().find(|e| e.peer.ip().to_canonical() == ip))
        {
            *e = entry;
            self.touch(hash, now);
            return;
        }
        let net = source_network(ip);
        if self.per_network.get(&net).copied().unwrap_or(0) >= self.limits.per_network {
            return;
        }
        if !self.map.contains_key(&hash) && self.map.len() >= self.limits.hashes {
            self.evict_stalest_hash();
        }
        let peers = self.map.entry(hash).or_default();
        if peers.len() < self.limits.peers {
            peers.push(entry);
        } else if let Some(oldest) = peers.iter_mut().min_by_key(|e| e.at) {
            let gone = source_network(oldest.peer.ip());
            *oldest = entry;
            Self::release(&mut self.per_network, gone);
        }
        *self.per_network.entry(net).or_default() += 1;
        self.touch(hash, now);
    }

    /// Records `now` as `hash`'s most recent announce.
    fn touch(&mut self, hash: InfoHash, now: Instant) {
        if let Some(old) = self.latest.insert(hash, now) {
            self.by_latest.remove(&(old, hash));
        }
        self.by_latest.insert((now, hash));
    }

    /// Drops the hash whose most recent announce is the oldest.
    fn evict_stalest_hash(&mut self) {
        if let Some((_, hash)) = self.by_latest.pop_first() {
            self.latest.remove(&hash);
            for e in self.map.remove(&hash).unwrap_or_default() {
                Self::release(&mut self.per_network, source_network(e.peer.ip()));
            }
        }
    }

    fn release(per_network: &mut Map<(u8, u64), usize>, net: (u8, u64)) {
        if let Some(n) = per_network.get_mut(&net) {
            *n -= 1;
            if *n == 0 {
                per_network.remove(&net);
            }
        }
    }

    /// Live peers of one address family; seeds are left out for `noseed`
    /// (BEP 33).
    pub fn peers(
        &self,
        hash: &InfoHash,
        ipv6: bool,
        noseed: bool,
        now: Instant,
    ) -> Vec<SocketAddr> {
        self.live(hash, now)
            .filter(|e| e.peer.is_ipv6() == ipv6 && !(noseed && e.seed))
            .map(|e| e.peer)
            .collect()
    }

    fn live<'a>(&'a self, hash: &InfoHash, now: Instant) -> impl Iterator<Item = &'a Entry> + 'a {
        self.map
            .get(hash)
            .into_iter()
            .flatten()
            .filter(move |e| now.duration_since(e.at) < TTL)
    }

    pub fn expire(&mut self, now: Instant) {
        let per_network = &mut self.per_network;
        let mut gone = Vec::new();
        self.map.retain(|hash, peers| {
            peers.retain(|e| {
                let live = now.duration_since(e.at) < TTL;
                if !live {
                    Self::release(per_network, source_network(e.peer.ip()));
                }
                live
            });
            if peers.is_empty() {
                gone.push(*hash);
            }
            !peers.is_empty()
        });
        for hash in gone {
            if let Some(at) = self.latest.remove(&hash) {
                self.by_latest.remove(&(at, hash));
            }
        }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    impl PeerStore {
        /// The counts and indexes agree with the entries they describe.
        fn check(&self) {
            let mut counted: Map<(u8, u64), usize> = Map::default();
            for (hash, peers) in &self.map {
                assert!(!peers.is_empty() && peers.len() <= self.limits.peers);
                let newest = peers.iter().map(|e| e.at).max().unwrap();
                assert_eq!(self.latest.get(hash), Some(&newest));
                for e in peers {
                    *counted.entry(source_network(e.peer.ip())).or_default() += 1;
                }
            }
            assert_eq!(counted, self.per_network);
            assert!(counted.values().all(|n| *n <= self.limits.per_network));
            assert_eq!(self.latest.len(), self.map.len());
            assert_eq!(self.by_latest.len(), self.map.len());
            assert!(self.map.len() <= self.limits.hashes);
        }
    }

    proptest! {
        /// Under any sequence of announces, refreshes, expiries and time
        /// steps, every network's count matches its entries, and the store
        /// stays within its bounds. The bounds are small here, so a run
        /// reaches all three: the per-network share, the per-hash cap and
        /// eviction across hashes.
        #[test]
        fn counts_match_entries(
            ops in proptest::collection::vec((0u8..3, 0u8..6, 0u8..6, 0u16..3, any::<bool>(), 0u64..120), 1..400)
        ) {
            let mut s = PeerStore {
                limits: Limits { hashes: 3, peers: 2, per_network: 3 },
                ..PeerStore::default()
            };
            let mut now = Instant::now();
            for (net, host, h, port, v6, step) in ops {
                now += Duration::from_secs(step);
                let peer = if v6 {
                    SocketAddr::new(
                        IpAddr::V6(std::net::Ipv6Addr::new(0x2001, 0xdb8, u16::from(net), 0, 0, 0, 0, u16::from(host))),
                        port + 1,
                    )
                } else {
                    SocketAddr::from(([10, 0, net, host], port + 1))
                };
                s.announce(InfoHash([h; 20]), peer, port == 0, now);
                if step > 100 {
                    s.expire(now);
                }
                s.check();
            }
        }
    }

    #[test]
    fn stores_refreshes_and_expires() {
        let mut s = PeerStore::default();
        let t0 = Instant::now();
        let h = InfoHash([1; 20]);
        let p4: SocketAddr = "1.2.3.4:5".parse().unwrap();
        let p6: SocketAddr = "[::1]:5".parse().unwrap();
        s.announce(h, p4, false, t0);
        s.announce(h, p4, false, t0);
        s.announce(h, p6, false, t0);
        assert_eq!(s.peers(&h, false, false, t0), [p4]);
        assert_eq!(s.peers(&h, true, false, t0), [p6]);
        s.announce(h, p4, false, t0 + TTL / 2);
        s.expire(t0 + TTL);
        assert_eq!(
            s.peers(&h, false, false, t0 + TTL),
            [p4],
            "refreshed entry survives"
        );
        assert!(s.peers(&h, true, false, t0 + TTL).is_empty());
        s.expire(t0 + TTL * 2);
        assert_eq!(s.len(), 0);
    }

    #[test]
    fn bounded_per_hash() {
        let mut s = PeerStore::default();
        let t0 = Instant::now();
        let h = InfoHash([2; 20]);
        for i in 1..=200u8 {
            s.announce(
                h,
                SocketAddr::from(([10, 0, 0, i], 6881)),
                false,
                t0 + Duration::from_secs(u64::from(i)),
            );
        }
        let peers = s.peers(&h, false, false, t0 + Duration::from_secs(200));
        assert_eq!(peers.len(), MAX_PEERS);
        assert!(
            peers.contains(&SocketAddr::from(([10, 0, 0, 200], 6881))),
            "newest kept"
        );
        assert_eq!(s.per_network.values().sum::<usize>(), MAX_PEERS);
    }

    #[test]
    fn one_address_keeps_one_entry_per_hash() {
        let mut s = PeerStore::default();
        let t0 = Instant::now();
        let h = InfoHash([4; 20]);
        for port in 1..=60u16 {
            s.announce(h, SocketAddr::from(([10, 0, 0, 1], port)), false, t0);
        }
        assert_eq!(
            s.peers(&h, false, false, t0),
            [SocketAddr::from(([10, 0, 0, 1], 60))]
        );
        // Its v4-mapped form is the same address.
        let mapped: SocketAddr = "[::ffff:10.0.0.1]:7".parse().unwrap();
        s.announce(h, mapped, false, t0);
        assert!(s.peers(&h, false, false, t0).is_empty());
        assert_eq!(s.peers(&h, true, false, t0), [mapped]);
        let other: SocketAddr = "10.0.0.2:1".parse().unwrap();
        s.announce(h, other, false, t0);
        assert_eq!(s.peers(&h, false, false, t0), [other]);
        assert_eq!(s.per_network.values().sum::<usize>(), 2);
    }

    #[test]
    fn one_network_holds_a_bounded_share() {
        let mut s = PeerStore::default();
        let t0 = Instant::now();
        let hash = |i: u32| {
            let mut h = [0u8; 20];
            h[..4].copy_from_slice(&i.to_be_bytes());
            InfoHash(h)
        };
        for i in 0..300u32 {
            let ip = [10, 0, 0, (i % 250) as u8 + 1];
            s.announce(hash(i), SocketAddr::from((ip, 6881)), false, t0);
        }
        assert_eq!(s.len(), MAX_PER_NETWORK);
        for i in 0..300u32 {
            let v6: SocketAddr = format!("[2001:db8:1:{i:x}::1]:6881").parse().unwrap();
            s.announce(hash(1000 + i), v6, false, t0);
        }
        assert_eq!(s.len(), MAX_PER_NETWORK * 2, "an IPv6 /48 is one network");
        // Another network is unaffected.
        s.announce(hash(5000), "10.0.1.1:6881".parse().unwrap(), false, t0);
        assert_eq!(s.len(), MAX_PER_NETWORK * 2 + 1);
        // Once its entries expire, the network may announce again.
        s.expire(t0 + TTL);
        assert_eq!(s.len(), 0);
        assert!(s.per_network.is_empty());
        s.check();
        s.announce(hash(1), "10.0.0.1:6881".parse().unwrap(), false, t0 + TTL);
        assert_eq!(s.len(), 1);
    }

    #[test]
    fn a_full_store_still_takes_a_new_hash() {
        let mut s = PeerStore::default();
        let t0 = Instant::now();
        let hash = |i: u32| {
            let mut h = [0u8; 20];
            h[..4].copy_from_slice(&i.to_be_bytes());
            InfoHash(h)
        };
        for i in 0..MAX_HASHES as u32 {
            // One network per hash, so no quota applies.
            let ip = std::net::Ipv4Addr::from(0x0b00_0001 + (i << 8));
            let at = t0 + Duration::from_millis(u64::from(i));
            s.announce(hash(i), SocketAddr::from((ip, 6881)), false, at);
        }
        assert_eq!(s.len(), MAX_HASHES);
        let late = t0 + Duration::from_secs(60);
        let fresh = hash(u32::MAX);
        let peer: SocketAddr = "12.0.0.1:6881".parse().unwrap();
        s.announce(fresh, peer, false, late);
        assert_eq!(s.len(), MAX_HASHES);
        assert_eq!(s.peers(&fresh, false, false, late), [peer]);
        assert!(
            s.peers(&hash(0), false, false, late).is_empty(),
            "the hash announced longest ago made room"
        );
        assert_eq!(s.per_network.values().sum::<usize>(), MAX_HASHES);
        s.check();
    }

    #[test]
    fn noseed_hides_seeds() {
        let mut s = PeerStore::default();
        let t0 = Instant::now();
        let h = InfoHash([3; 20]);
        let seed: SocketAddr = "10.0.0.1:1".parse().unwrap();
        let leech: SocketAddr = "10.0.0.2:1".parse().unwrap();
        s.announce(h, seed, true, t0);
        s.announce(h, leech, false, t0);
        assert_eq!(s.peers(&h, false, true, t0), [leech]);
        assert_eq!(s.peers(&h, false, false, t0).len(), 2);
        // A seed that announces again without the flag is a leecher now.
        s.announce(h, seed, false, t0);
        assert_eq!(s.peers(&h, false, true, t0).len(), 2);
    }
}
