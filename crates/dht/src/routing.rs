//! Kademlia routing table (BEP 5) for one node id and one address family.
//!
//! Buckets hold up to [`K`] nodes. Only the bucket covering our own id
//! splits, so the table is detailed near us and coarse far away. Node
//! health, after BEP 5:
//!
//! * **good**: answered one of our queries in the last 15 minutes;
//! * **questionable**: otherwise;
//! * **bad**: failed to answer [`MAX_FAILURES`] queries in a row.
//!
//! Sybil and hijack resistance: only nodes that have answered us enter the
//! main buckets (nodes that merely queried us wait in a replacement
//! cache); each public network prefix ([`prefix_key`]: an IPv4 address,
//! an IPv6 /64) holds at most one entry; and an existing id can't be
//! moved to a new address, because that's exactly what a spoofed packet
//! would try. BEP 42-valid ids are preferred ([`secure_id::prefers`]): a
//! full bucket asks to ping its invalid-id entries first, the replacement
//! cache evicts invalid ids first, and a bad entry's slot goes to the
//! newest verified valid replacement first.
//!
//! Time is passed in as monotonic seconds so the logic is deterministic
//! and testable.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};

use crate::compact::{NodeId, NodeInfo};
use crate::secure_id;

pub const K: usize = 8;
/// How long a response keeps a node good.
pub const GOOD_FOR_SECS: u64 = 15 * 60;
pub const MAX_FAILURES: u8 = 2;
/// Buckets untouched for this long should be refreshed with a lookup.
pub const REFRESH_AFTER_SECS: u64 = 15 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Good,
    Questionable,
    Bad,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub info: NodeInfo,
    pub last_response: Option<u64>,
    /// When it last queried us. Kept for diagnostics; health doesn't use it.
    pub last_query: Option<u64>,
    pub failures: u8,
}

impl Entry {
    fn new(info: NodeInfo) -> Entry {
        Entry {
            info,
            last_response: None,
            last_query: None,
            failures: 0,
        }
    }

    pub fn status(&self, now: u64) -> Status {
        let recent = |t: Option<u64>| t.is_some_and(|t| now.saturating_sub(t) < GOOD_FOR_SECS);
        if self.failures >= MAX_FAILURES {
            Status::Bad
        } else if recent(self.last_response) {
            Status::Good
        } else {
            Status::Questionable
        }
    }

    fn touch(&mut self, contact: Contact, now: u64) {
        match contact {
            Contact::Response => {
                self.last_response = Some(now);
                self.failures = 0;
            }
            Contact::Query => self.last_query = Some(now),
        }
    }
}

/// How we heard from a node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Contact {
    /// It answered one of our queries: its address is verified.
    Response,
    /// It sent us a query: its address may be spoofed.
    Query,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inserted {
    Added,
    Updated,
    /// Took the slot of a bad node, which was dropped.
    Replaced(NodeInfo),
    /// The bucket is full but holds questionable nodes: ping these. The new
    /// node waits in the replacement cache and takes over if one fails.
    Pending(Vec<NodeInfo>),
    /// Kept in the replacement cache only.
    Cached,
    Rejected(Reject),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reject {
    OwnId,
    PortZero,
    /// Another id already lives at this IP.
    IpTaken,
    /// The replacement cache is full of entries this one doesn't outrank.
    CacheFull,
    /// This id is known at a different address.
    AddressMismatch,
    WrongFamily,
}

#[derive(Debug, Default)]
struct Bucket {
    entries: Vec<Entry>,
    replacements: VecDeque<Entry>,
    last_changed: u64,
    /// When a refresh lookup for this bucket last started (DHT-08): a
    /// bucket in a region with no live node never changes, so without
    /// this it would be stale, and refreshed, on every tick.
    last_refreshed: u64,
}

impl Bucket {
    /// Untouched, by a change or a refresh, for [`REFRESH_AFTER_SECS`].
    fn stale(&self, now: u64) -> bool {
        now.saturating_sub(self.last_changed.max(self.last_refreshed)) >= REFRESH_AFTER_SECS
    }
}

#[derive(Debug)]
pub struct RoutingTable {
    own: NodeId,
    ipv6: bool,
    buckets: Vec<Bucket>,
    /// Which id occupies each network prefix ([`prefix_key`]), across
    /// entries and replacements.
    ips: HashMap<IpAddr, NodeId>,
}

impl RoutingTable {
    pub fn new(own: NodeId, ipv6: bool) -> RoutingTable {
        RoutingTable {
            own,
            ipv6,
            buckets: vec![Bucket::default()],
            ips: HashMap::new(),
        }
    }

    pub fn own_id(&self) -> NodeId {
        self.own
    }

    /// Number of nodes in the main buckets.
    pub fn len(&self) -> usize {
        self.buckets.iter().map(|b| b.entries.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of nodes in the main buckets that are good at `now`: they
    /// answered us within [`GOOD_FOR_SECS`]. A node that stops answering
    /// keeps its slot, as bad, until a verified replacement takes it, so
    /// [`len`](Self::len) alone can't show a table whose network has
    /// gone; this count falls to 0 within [`GOOD_FOR_SECS`] of the node
    /// last hearing from its peers.
    pub fn good(&self, now: u64) -> usize {
        self.entries()
            .filter(|e| e.status(now) == Status::Good)
            .count()
    }

    pub fn bucket_count(&self) -> usize {
        self.buckets.len()
    }

    pub fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.buckets.iter().flat_map(|b| b.entries.iter())
    }

    pub fn get(&self, id: &NodeId) -> Option<&Entry> {
        let b = &self.buckets[self.bucket_index(id)];
        b.entries.iter().find(|e| e.info.id == *id)
    }

    /// `id`'s entry in the replacement cache, if it waits there.
    fn cached(&self, id: &NodeId) -> Option<&Entry> {
        let b = &self.buckets[self.bucket_index(id)];
        b.replacements.iter().find(|e| e.info.id == *id)
    }

    /// Which id holds this IP's network prefix. Private, loopback and
    /// link-local addresses (BEP 42's exempt set) are never limited: Sybil
    /// resistance means nothing on a LAN, and test networks run many nodes
    /// on one address.
    fn holder(&self, ip: IpAddr) -> Option<NodeId> {
        prefix_key(ip).and_then(|k| self.ips.get(&k).copied())
    }

    fn index(&mut self, ip: IpAddr, id: NodeId) {
        if let Some(k) = prefix_key(ip) {
            self.ips.insert(k, id);
        }
    }

    /// Frees `ip`'s prefix if `id` is the one holding it.
    fn unindex(&mut self, ip: IpAddr, id: NodeId) {
        if let Some(k) = prefix_key(ip)
            && self.ips.get(&k) == Some(&id)
        {
            self.ips.remove(&k);
        }
    }

    /// Shared prefix length with our id, capped to the last bucket.
    fn bucket_index(&self, id: &NodeId) -> usize {
        prefix_len(&self.own, id).min(self.buckets.len() - 1)
    }

    /// Whether a verified node with this id would get a slot now: its
    /// bucket has room, can split, or holds a node that isn't good. Used to
    /// decide whether a node that queried us is worth pinging to verify.
    pub fn would_accept(&self, id: &NodeId, now: u64) -> bool {
        if *id == self.own || self.get(id).is_some() {
            return false;
        }
        let idx = self.bucket_index(id);
        let bucket = &self.buckets[idx];
        bucket.entries.len() < K
            || (idx == self.buckets.len() - 1 && self.buckets.len() < 160)
            || bucket.entries.iter().any(|e| e.status(now) != Status::Good)
    }

    /// Records contact with a node and decides whether it enters the table.
    pub fn insert(&mut self, info: NodeInfo, contact: Contact, now: u64) -> Inserted {
        if info.id == self.own {
            return Inserted::Rejected(Reject::OwnId);
        }
        if info.addr.port() == 0 {
            return Inserted::Rejected(Reject::PortZero);
        }
        if info.addr.is_ipv6() != self.ipv6 {
            return Inserted::Rejected(Reject::WrongFamily);
        }
        let idx = self.bucket_index(&info.id);
        let bucket = &mut self.buckets[idx];
        // Known id: refresh it, but never move it to a new address.
        if let Some(e) = bucket.entries.iter_mut().find(|e| e.info.id == info.id) {
            if e.info.addr != info.addr {
                return Inserted::Rejected(Reject::AddressMismatch);
            }
            e.touch(contact, now);
            if contact == Contact::Response {
                bucket.last_changed = now;
            }
            return Inserted::Updated;
        }
        // Known only from the replacement cache.
        let cached = bucket
            .replacements
            .iter()
            .position(|r| r.info.id == info.id);
        let mut promoted = None;
        if let Some(pos) = cached {
            let r = &mut bucket.replacements[pos];
            if r.info.addr == info.addr {
                r.touch(contact, now);
                if contact == Contact::Query {
                    return Inserted::Cached;
                }
                // Now verified: move it out of the cache, keeping its history.
                promoted = self.remove(&info.id);
            } else if contact == Contact::Response && r.last_response.is_none() {
                // An unverified (possibly spoofed) address loses to a
                // verified one.
                self.remove(&info.id);
            } else {
                return Inserted::Rejected(Reject::AddressMismatch);
            }
        }
        // One entry per network prefix. Only a verified node takes it over,
        // and only from a holder that has gone bad or was never verified.
        if let Some(holder) = self.holder(info.addr.ip()) {
            let yields = contact == Contact::Response
                && match self.get(&holder) {
                    Some(e) => e.status(now) == Status::Bad,
                    None => self
                        .cached(&holder)
                        .is_some_and(|r| r.last_response.is_none()),
                };
            if !yields {
                return Inserted::Rejected(Reject::IpTaken);
            }
            self.remove(&holder);
        }

        let mut entry = promoted.unwrap_or_else(|| Entry::new(info));
        entry.touch(contact, now);
        if contact == Contact::Query {
            return if self.cache(entry) {
                Inserted::Cached
            } else {
                Inserted::Rejected(Reject::CacheFull)
            };
        }
        loop {
            let idx = self.bucket_index(&info.id);
            let count = self.buckets.len();
            let bucket = &mut self.buckets[idx];
            if bucket.entries.len() < K {
                bucket.entries.push(entry);
                bucket.last_changed = now;
                self.index(info.addr.ip(), info.id);
                return Inserted::Added;
            }
            // A bad entry's slot first, even in the last bucket (DHT-08):
            // splitting instead would keep the dead entry and deepen the
            // table into prefixes too long to hold live nodes.
            if let Some(pos) = bucket
                .entries
                .iter()
                .position(|e| e.status(now) == Status::Bad)
            {
                let old = std::mem::replace(&mut bucket.entries[pos], entry);
                bucket.last_changed = now;
                self.unindex(old.info.addr.ip(), old.info.id);
                self.index(info.addr.ip(), info.id);
                return Inserted::Replaced(old.info);
            }
            if idx == count - 1 && count < 160 {
                self.split();
                continue;
            }
            // Invalid BEP 42 ids first, so they're the ones pinged.
            let mut questionable: Vec<NodeInfo> = bucket
                .entries
                .iter()
                .filter(|e| e.status(now) == Status::Questionable)
                .map(|e| e.info)
                .collect();
            questionable.sort_by_key(|n| secure_id::prefers(&n.id, &n.addr.ip()));
            let kept = self.cache(entry);
            debug_assert!(kept, "a verified entry always has room");
            return if questionable.is_empty() {
                Inserted::Cached
            } else {
                Inserted::Pending(questionable)
            };
        }
    }

    /// Adds to the bucket's replacement cache (at most K), and returns
    /// whether it was kept. A full cache evicts, oldest first within each
    /// group: an unverified invalid BEP 42 id, then any unverified entry,
    /// then a verified invalid id, then the oldest entry. An unverified
    /// entry never evicts a verified one; it isn't kept instead. Caching
    /// doesn't count as a bucket change for refresh purposes.
    fn cache(&mut self, entry: Entry) -> bool {
        let idx = self.bucket_index(&entry.info.id);
        let bucket = &mut self.buckets[idx];
        let mut freed = Vec::new();
        if let Some(pos) = bucket
            .replacements
            .iter()
            .position(|r| r.info.id == entry.info.id)
        {
            freed.extend(bucket.replacements.remove(pos));
        }
        if bucket.replacements.len() == K {
            let unverified = |r: &Entry| r.last_response.is_none();
            let invalid = |r: &Entry| !secure_id::prefers(&r.info.id, &r.info.addr.ip());
            let find = |f: &dyn Fn(&Entry) -> bool| bucket.replacements.iter().position(f);
            let evict = find(&|r| unverified(r) && invalid(r))
                .or_else(|| find(&unverified))
                .or_else(|| (!unverified(&entry)).then(|| find(&invalid).unwrap_or(0)));
            let Some(evict) = evict else {
                // Everything cached is verified and this isn't. What the
                // same id left behind above is freed all the same.
                for old in freed {
                    self.unindex(old.info.addr.ip(), old.info.id);
                }
                return false;
            };
            freed.extend(bucket.replacements.remove(evict));
        }
        bucket.replacements.push_back(entry.clone());
        for old in freed {
            self.unindex(old.info.addr.ip(), old.info.id);
        }
        self.index(entry.info.addr.ip(), entry.info.id);
        true
    }

    /// Records a query to `addr` that wasn't answered. It counts only
    /// against `id`'s entry at that address. Once the entry turns bad, the
    /// freshest verified replacement takes its slot.
    pub fn failed(&mut self, id: &NodeId, addr: SocketAddr, now: u64) {
        let idx = self.bucket_index(id);
        let bucket = &mut self.buckets[idx];
        let at = |e: &Entry| e.info.id == *id && same_addr(e.info.addr, addr);
        let Some(pos) = bucket.entries.iter().position(at) else {
            if let Some(r) = bucket.replacements.iter().position(at) {
                let gone = bucket.replacements.remove(r).expect("position is valid");
                self.unindex(gone.info.addr.ip(), gone.info.id);
            }
            return;
        };
        bucket.entries[pos].failures = bucket.entries[pos].failures.saturating_add(1);
        if bucket.entries[pos].status(now) != Status::Bad {
            return;
        }
        // The newest verified replacement, a valid BEP 42 id first.
        let verified = |r: &Entry| r.last_response.is_some();
        let pick = bucket
            .replacements
            .iter()
            .rposition(|r| verified(r) && secure_id::prefers(&r.info.id, &r.info.addr.ip()))
            .or_else(|| bucket.replacements.iter().rposition(verified));
        if let Some(r) = pick {
            let replacement = bucket.replacements.remove(r).expect("position is valid");
            let old = std::mem::replace(&mut bucket.entries[pos], replacement);
            bucket.last_changed = now;
            self.unindex(old.info.addr.ip(), old.info.id);
        }
    }

    /// Records an answer that carried no id (a KRPC error) from `addr` to a
    /// query for `id`: it refreshes `id`'s main entry if it lives at that
    /// address, and records nothing otherwise.
    pub fn confirm(&mut self, id: &NodeId, addr: SocketAddr, now: u64) {
        let idx = self.bucket_index(id);
        let bucket = &mut self.buckets[idx];
        if let Some(e) = bucket
            .entries
            .iter_mut()
            .find(|e| e.info.id == *id && same_addr(e.info.addr, addr))
        {
            e.touch(Contact::Response, now);
            bucket.last_changed = now;
        }
    }

    /// Adds a node from another table (the same node under a new own id),
    /// keeping its history: it's as good, questionable or failing as it
    /// was. The node must have answered us.
    pub fn reinsert(&mut self, e: &Entry, now: u64) -> Inserted {
        debug_assert!(e.last_response.is_some(), "only verified nodes move");
        let inserted = self.insert(e.info, Contact::Response, now);
        let idx = self.bucket_index(&e.info.id);
        let bucket = &mut self.buckets[idx];
        if let Some(moved) = bucket
            .entries
            .iter_mut()
            .chain(bucket.replacements.iter_mut())
            .find(|x| x.info == e.info)
        {
            moved.last_response = e.last_response;
            moved.last_query = e.last_query;
            moved.failures = e.failures;
        }
        inserted
    }

    pub fn remove(&mut self, id: &NodeId) -> Option<Entry> {
        let idx = self.bucket_index(id);
        let bucket = &mut self.buckets[idx];
        let removed = if let Some(pos) = bucket.entries.iter().position(|e| e.info.id == *id) {
            Some(bucket.entries.remove(pos))
        } else if let Some(pos) = bucket.replacements.iter().position(|e| e.info.id == *id) {
            bucket.replacements.remove(pos)
        } else {
            None
        };
        if let Some(e) = &removed {
            self.unindex(e.info.addr.ip(), e.info.id);
        }
        removed
    }

    /// The `n` closest non-bad nodes to `target`, closest first.
    pub fn closest(&self, target: &NodeId, n: usize, now: u64) -> Vec<NodeInfo> {
        let mut nodes: Vec<&Entry> = self
            .entries()
            .filter(|e| e.status(now) != Status::Bad)
            .collect();
        nodes.sort_unstable_by_key(|e| e.info.id.distance(target));
        nodes.into_iter().take(n).map(|e| e.info).collect()
    }

    /// Questionable nodes that should be pinged to learn whether they're alive.
    pub fn questionable(&self, now: u64) -> Vec<NodeInfo> {
        self.entries()
            .filter(|e| e.status(now) == Status::Questionable)
            .map(|e| e.info)
            .collect()
    }

    /// One random-looking target per stale bucket, to be looked up so the
    /// bucket refills (BEP 5 refresh). `fill` supplies the random bits.
    pub fn refresh_targets(&self, now: u64, mut fill: impl FnMut() -> [u8; 20]) -> Vec<NodeId> {
        self.buckets
            .iter()
            .enumerate()
            .filter(|(_, b)| b.stale(now))
            .map(|(i, _)| id_in_bucket(&self.own, i, fill()))
            .collect()
    }

    /// Records that a refresh lookup for `target`'s bucket started at
    /// `now`, so [`refresh_targets`](Self::refresh_targets) skips the
    /// bucket for [`REFRESH_AFTER_SECS`] whatever the lookup finds.
    pub fn refreshed(&mut self, target: &NodeId, now: u64) {
        let idx = self.bucket_index(target);
        self.buckets[idx].last_refreshed = now;
    }

    /// The refresh a node runs once it has joined (Kademlia: "refresh all
    /// buckets farther than the closest neighbour"): one random-looking
    /// target at every prefix length shorter than the closest node we
    /// know shares with us, whether or not the table has split that far.
    /// So the far keyspace is known from the start, not first at the
    /// stale-bucket refresh. At most `max` levels, from the farthest: a
    /// neighbour sharing a long prefix by chance (or by design) can't
    /// make the join cost more. `fill` supplies the random bits.
    pub fn join_targets(&self, max: usize, mut fill: impl FnMut() -> [u8; 20]) -> Vec<NodeId> {
        let closest = self
            .entries()
            .map(|e| prefix_len(&self.own, &e.info.id))
            .max()
            .unwrap_or(0);
        (0..closest.min(max).min(159))
            .map(|i| id_in_bucket(&self.own, i, fill()))
            .collect()
    }

    fn split(&mut self) {
        let last = self.buckets.len() - 1;
        let old = std::mem::take(&mut self.buckets[last]);
        let mut near = Bucket {
            last_changed: old.last_changed,
            last_refreshed: old.last_refreshed,
            ..Bucket::default()
        };
        let mut far = Bucket {
            last_changed: old.last_changed,
            last_refreshed: old.last_refreshed,
            ..Bucket::default()
        };
        for e in old.entries {
            if prefix_len(&self.own, &e.info.id) > last {
                near.entries.push(e);
            } else {
                far.entries.push(e);
            }
        }
        for r in old.replacements {
            if prefix_len(&self.own, &r.info.id) > last {
                near.replacements.push_back(r);
            } else {
                far.replacements.push_back(r);
            }
        }
        self.buckets[last] = far;
        self.buckets.push(near);
    }
}

/// Whether two addresses are the same endpoint, a v4-mapped IPv6 address
/// being its IPv4 one.
fn same_addr(a: SocketAddr, b: SocketAddr) -> bool {
    let canon = |x: SocketAddr| SocketAddr::new(x.ip().to_canonical(), x.port());
    canon(a) == canon(b)
}

/// The network prefix one routing entry, or one lookup candidate, stands
/// for: an IPv4 address (a v4-mapped IPv6 address is its IPv4 address) or
/// an IPv6 /64, one subscriber's usual allocation. `None` for BEP 42's
/// exempt addresses, which are never limited.
pub fn prefix_key(ip: IpAddr) -> Option<IpAddr> {
    let ip = ip.to_canonical();
    if secure_id::is_exempt(&ip) {
        return None;
    }
    Some(match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => {
            let bits = u128::from(v6) & !((1u128 << 64) - 1);
            IpAddr::V6(Ipv6Addr::from(bits))
        }
    })
}

/// Number of leading bits `a` and `b` share (160 when equal).
pub fn prefix_len(a: &NodeId, b: &NodeId) -> usize {
    let d = a.distance(b);
    for (i, byte) in d.iter().enumerate() {
        if *byte != 0 {
            return i * 8 + byte.leading_zeros() as usize;
        }
    }
    160
}

/// An id sharing exactly `bucket` leading bits with `own` (random below).
fn id_in_bucket(own: &NodeId, bucket: usize, random: [u8; 20]) -> NodeId {
    let mut id = random;
    let bucket = bucket.min(159);
    for bit in 0..=bucket {
        let byte = bit / 8;
        let mask = 0x80u8 >> (bit % 8);
        let own_bit = own.0[byte] & mask;
        // Copy our bits for the shared prefix, then flip the next one.
        let want = if bit < bucket {
            own_bit
        } else {
            own_bit ^ mask
        };
        id[byte] = (id[byte] & !mask) | want;
    }
    NodeId(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: [u8; 20], ip: &str) -> NodeInfo {
        NodeInfo {
            id: NodeId(id),
            addr: SocketAddr::new(ip.parse().unwrap(), 6881),
        }
    }

    /// An id whose first byte is `b` and the rest `rest`.
    fn id(b: u8, rest: u8) -> [u8; 20] {
        let mut x = [rest; 20];
        x[0] = b;
        x
    }

    /// `n` far-bucket nodes (top bit set, own id 0) on distinct public
    /// IPv4 addresses: valid BEP 42 ids when `valid`, else ids BEP 42
    /// rejects. `base` keeps different calls' addresses apart.
    fn far_nodes(n: usize, valid: bool, base: u8) -> Vec<NodeInfo> {
        use rand::SeedableRng;
        let mut rng = rand::rngs::StdRng::seed_from_u64(u64::from(base));
        let mut out = Vec::new();
        for i in 0..=255u8 {
            if out.len() == n {
                break;
            }
            let ip = IpAddr::from([9, base, i, 1]);
            let mut nid = secure_id::generate(&ip, i, &mut rng);
            if !valid {
                nid.0[0] ^= 0x01;
            }
            if nid.0[0] & 0x80 != 0 {
                assert_eq!(secure_id::prefers(&nid, &ip), valid);
                out.push(NodeInfo {
                    id: nid,
                    addr: SocketAddr::new(ip, 6881),
                });
            }
        }
        assert_eq!(out.len(), n);
        out
    }

    #[test]
    fn v4_mapped_is_ipv4_and_exempt_addresses_are_unlimited() {
        let mut t = RoutingTable::new(NodeId([0; 20]), true);
        // A v4-mapped address is its IPv4 address: one prefix.
        let mapped = node(id(0x83, 1), "::ffff:7.1.2.3");
        let mapped_again = node(id(0x84, 1), "::ffff:7.1.2.3");
        assert_eq!(t.insert(mapped, Contact::Response, 0), Inserted::Added);
        assert_eq!(
            t.insert(mapped_again, Contact::Response, 0),
            Inserted::Rejected(Reject::IpTaken)
        );
        // Mapped addresses of different IPv4 addresses are different
        // prefixes, though they share their top 64 bits.
        let other = node(id(0x85, 1), "::ffff:7.1.2.4");
        assert_eq!(t.insert(other, Contact::Response, 0), Inserted::Added);
        // A mapped private address is exempt, as the IPv4 one is.
        for i in 0..3u8 {
            let private = node(id(0xa0 + i, 1), "::ffff:10.0.0.1");
            assert_eq!(t.insert(private, Contact::Response, 0), Inserted::Added);
        }
        // Exempt (link-local) addresses are never limited.
        for i in 0..3u8 {
            let ll = node(id(0x90 + i, 1), &format!("fe80::{i}"));
            assert_eq!(t.insert(ll, Contact::Response, 0), Inserted::Added);
        }
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert_eq!(prefix_key(ip("::ffff:7.1.2.3")), Some(ip("7.1.2.3")));
        assert_eq!(prefix_key(ip("7.1.2.3")), Some(ip("7.1.2.3")));
        assert_eq!(prefix_key(ip("2001:db8::ffff:2")), Some(ip("2001:db8::")));
        assert_eq!(prefix_key(ip("10.0.0.1")), None);
        assert_eq!(prefix_key(ip("::ffff:10.0.0.1")), None);
    }

    #[test]
    fn a_full_bucket_pings_invalid_bep42_ids_first() {
        let mut t = RoutingTable::new(NodeId([0; 20]), false);
        let valid = far_nodes(5, true, 1);
        let invalid = far_nodes(4, false, 2);
        // Alternate, so insertion order can't explain the result.
        for (v, i) in valid.iter().zip(&invalid) {
            t.insert(*v, Contact::Response, 0);
            t.insert(*i, Contact::Response, 0);
        }
        let now = GOOD_FOR_SECS + 1;
        let Inserted::Pending(to_ping) = t.insert(valid[4], Contact::Response, now) else {
            panic!("a full bucket of questionable nodes asks for pings");
        };
        assert_eq!(to_ping.len(), K);
        let first: Vec<bool> = to_ping
            .iter()
            .map(|n| secure_id::prefers(&n.id, &n.addr.ip()))
            .collect();
        assert_eq!(first, [false, false, false, false, true, true, true, true]);
    }

    #[test]
    fn the_replacement_cache_keeps_valid_bep42_ids() {
        let mut t = RoutingTable::new(NodeId([0; 20]), false);
        for n in far_nodes(K, true, 3) {
            t.insert(n, Contact::Response, 0);
        }
        // A full cache: the invalid id is neither oldest nor newest.
        let mut cached = far_nodes(K - 1, true, 4);
        let bad = far_nodes(1, false, 5)[0];
        cached.insert(2, bad);
        for n in &cached {
            assert_eq!(t.insert(*n, Contact::Response, 1), Inserted::Cached);
        }
        let newer = far_nodes(1, true, 6)[0];
        assert_eq!(t.insert(newer, Contact::Response, 1), Inserted::Cached);
        let held: Vec<NodeId> = t.buckets[0]
            .replacements
            .iter()
            .map(|r| r.info.id)
            .collect();
        assert!(!held.contains(&bad.id), "the invalid id went first");
        assert!(held.contains(&cached[0].id), "the oldest valid one stayed");
        // Its prefix is free again.
        assert_eq!(t.holder(bad.addr.ip()), None);
    }

    #[test]
    fn a_bad_entry_goes_to_a_valid_replacement_first() {
        let mut t = RoutingTable::new(NodeId([0; 20]), false);
        let main = far_nodes(K, true, 7);
        for n in &main {
            t.insert(*n, Contact::Response, 0);
        }
        let valid = far_nodes(1, true, 8)[0];
        let invalid = far_nodes(1, false, 9)[0];
        // Both verified; the invalid one is newer.
        t.insert(valid, Contact::Response, 1);
        t.insert(invalid, Contact::Response, 1);
        t.failed(&main[0].id, main[0].addr, 2);
        t.failed(&main[0].id, main[0].addr, 3);
        assert!(
            t.get(&valid.id).is_some(),
            "the valid replacement took the slot"
        );
        assert!(t.get(&invalid.id).is_none());
        // With only invalid ones left, the slot still fills.
        t.failed(&main[1].id, main[1].addr, 4);
        t.failed(&main[1].id, main[1].addr, 5);
        assert!(t.get(&invalid.id).is_some());
    }

    #[test]
    fn prefix_lengths() {
        let a = NodeId([0; 20]);
        assert_eq!(prefix_len(&a, &a), 160);
        assert_eq!(prefix_len(&a, &NodeId(id(0x80, 0))), 0);
        assert_eq!(prefix_len(&a, &NodeId(id(0x01, 0))), 7);
        let mut last = [0u8; 20];
        last[19] = 1;
        assert_eq!(prefix_len(&a, &NodeId(last)), 159);
    }

    #[test]
    fn good_counts_only_nodes_that_answered_recently() {
        let mut t = RoutingTable::new(NodeId([0; 20]), false);
        let (a, b, c) = (id(0x80, 1), id(0x40, 1), id(0x20, 1));
        assert_eq!(t.good(0), 0, "an empty table has none");
        assert_eq!(
            t.insert(node(a, "1.1.1.1"), Contact::Response, 0),
            Inserted::Added
        );
        assert_eq!(
            t.insert(node(b, "2.2.2.2"), Contact::Response, 0),
            Inserted::Added
        );
        assert_eq!(
            t.insert(node(c, "3.3.3.3"), Contact::Response, 0),
            Inserted::Added
        );
        // A node that only queried us waits in the replacement cache: in
        // neither count.
        let d = id(0x10, 1);
        assert_eq!(
            t.insert(node(d, "4.4.4.4"), Contact::Query, 0),
            Inserted::Cached
        );
        assert_eq!((t.len(), t.good(0)), (3, 3));

        // Bad keeps its slot (no replacement waits) but isn't good.
        for _ in 0..MAX_FAILURES {
            t.failed(&NodeId(b), "2.2.2.2:6881".parse().unwrap(), 1);
        }
        assert_eq!((t.len(), t.good(1)), (3, 2));

        // Silence for the good window: still in the table, none good.
        assert_eq!((t.len(), t.good(GOOD_FOR_SECS)), (3, 0));
        // A reply brings it back.
        assert_eq!(
            t.insert(node(a, "1.1.1.1"), Contact::Response, GOOD_FOR_SECS),
            Inserted::Updated
        );
        assert_eq!(t.good(GOOD_FOR_SECS), 1);
    }

    #[test]
    fn rejects_bad_inputs() {
        let mut t = RoutingTable::new(NodeId([0; 20]), false);
        assert_eq!(
            t.insert(node([0; 20], "1.1.1.1"), Contact::Response, 0),
            Inserted::Rejected(Reject::OwnId)
        );
        let zero = NodeInfo {
            id: NodeId([1; 20]),
            addr: "1.1.1.1:0".parse().unwrap(),
        };
        assert_eq!(
            t.insert(zero, Contact::Response, 0),
            Inserted::Rejected(Reject::PortZero)
        );
        let v6 = NodeInfo {
            id: NodeId([1; 20]),
            addr: "[::2]:1".parse().unwrap(),
        };
        assert_eq!(
            t.insert(v6, Contact::Response, 0),
            Inserted::Rejected(Reject::WrongFamily)
        );
    }

    #[test]
    fn queries_alone_never_enter_main_buckets() {
        let mut t = RoutingTable::new(NodeId([0; 20]), false);
        let n = node(id(0x80, 1), "1.1.1.1");
        assert_eq!(t.insert(n, Contact::Query, 0), Inserted::Cached);
        assert_eq!(t.len(), 0);
        // A response verifies it.
        assert_eq!(t.insert(n, Contact::Response, 1), Inserted::Added);
        assert_eq!(t.len(), 1);
        assert_eq!(t.insert(n, Contact::Query, 2), Inserted::Updated);
    }

    #[test]
    fn a_verified_response_is_never_kept_out_by_an_unverified_entry() {
        let mut t = RoutingTable::new(NodeId([0; 20]), false);
        let unverified = node(id(0x80, 1), "1.1.1.1");
        let verified = node(id(0x80, 2), "1.1.1.1");
        assert_eq!(t.insert(unverified, Contact::Query, 0), Inserted::Cached);
        assert_eq!(t.insert(verified, Contact::Response, 1), Inserted::Added);
        assert!(t.get(&verified.id).is_some());
        assert!(t.cached(&unverified.id).is_none());
        // A verified cached entry still holds its prefix: a full bucket of
        // good nodes leaves a responder waiting in the cache.
        let mut t = RoutingTable::new(NodeId([0; 20]), false);
        for n in far_nodes(K, true, 40) {
            assert_eq!(t.insert(n, Contact::Response, 0), Inserted::Added);
        }
        let held = node(id(0x80, 1), "1.1.1.1");
        assert_eq!(t.insert(held, Contact::Response, 0), Inserted::Cached);
        assert_eq!(
            t.insert(verified, Contact::Response, 1),
            Inserted::Rejected(Reject::IpTaken)
        );
    }

    #[test]
    fn a_query_never_displaces_an_entry() {
        let mut t = RoutingTable::new(NodeId([0; 20]), false);
        let held = node(id(0x80, 1), "1.1.1.1");
        let other = node(id(0x80, 2), "1.1.1.1");
        assert_eq!(t.insert(held, Contact::Response, 0), Inserted::Added);
        for i in 0..MAX_FAILURES {
            t.failed(&held.id, held.addr, u64::from(i));
        }
        assert_eq!(t.get(&held.id).unwrap().status(2), Status::Bad);
        assert_eq!(
            t.insert(other, Contact::Query, 3),
            Inserted::Rejected(Reject::IpTaken)
        );
        assert!(t.get(&held.id).is_some());
        assert!(t.cached(&other.id).is_none());
        // A verified node does take the bad holder's place.
        assert_eq!(t.insert(other, Contact::Response, 4), Inserted::Added);
        assert!(t.get(&held.id).is_none());
        // And an unverified cached holder isn't displaced by a query.
        let mut t = RoutingTable::new(NodeId([0; 20]), false);
        assert_eq!(t.insert(held, Contact::Query, 0), Inserted::Cached);
        assert_eq!(
            t.insert(other, Contact::Query, 1),
            Inserted::Rejected(Reject::IpTaken)
        );
        assert!(t.cached(&held.id).is_some());
    }

    #[test]
    fn verified_replacements_outlast_unverified_ones() {
        let own = NodeId([0; 20]);
        let mut t = RoutingTable::new(own, false);
        // A full far bucket of good nodes, then K verified replacements.
        let main: Vec<NodeInfo> = (0..K as u8)
            .map(|i| node(id(0x80 | i, i), &format!("1.0.0.{}", i + 1)))
            .collect();
        for n in &main {
            t.insert(*n, Contact::Response, 0);
        }
        let waiting: Vec<NodeInfo> = (0..K as u8)
            .map(|i| node(id(0xc0 | i, i), &format!("2.0.0.{}", i + 1)))
            .collect();
        for n in &waiting {
            t.insert(*n, Contact::Response, 0);
        }
        let far = t.bucket_index(&main[0].id);
        assert_eq!(t.buckets[far].replacements.len(), K);
        // Any number of queries, BEP 42-valid ids and invalid ones.
        let queries = far_nodes(20, true, 30)
            .into_iter()
            .chain(far_nodes(20, false, 31));
        for n in queries {
            assert_eq!(
                t.insert(n, Contact::Query, 1),
                Inserted::Rejected(Reject::CacheFull)
            );
        }
        let kept: Vec<NodeId> = t.buckets[far]
            .replacements
            .iter()
            .map(|r| r.info.id)
            .collect();
        assert_eq!(kept, waiting.iter().map(|n| n.id).collect::<Vec<_>>());
        // A failing entry is replaced by one of them.
        for i in 0..MAX_FAILURES {
            t.failed(&main[0].id, main[0].addr, 2 + u64::from(i));
        }
        assert!(t.get(&main[0].id).is_none());
        assert_eq!(t.len(), K);
        assert!(t.entries().all(|e| e.last_response.is_some()));
    }

    #[test]
    fn a_query_alone_never_makes_an_entry_good() {
        let mut t = RoutingTable::new(NodeId([0; 20]), false);
        let n = node(id(0x80, 1), "1.1.1.1");
        assert_eq!(t.insert(n, Contact::Response, 0), Inserted::Added);
        for at in (60..=2 * GOOD_FOR_SECS).step_by(60) {
            t.insert(n, Contact::Query, at);
        }
        let later = 2 * GOOD_FOR_SECS;
        assert_eq!(t.get(&n.id).unwrap().status(later), Status::Questionable);
        assert_eq!(t.questionable(later), [n]);
        assert_eq!(t.good(later), 0);
    }

    #[test]
    fn a_query_alone_never_postpones_a_refresh() {
        let mut t = RoutingTable::new(NodeId([0; 20]), false);
        let n = node(id(0x80, 1), "1.1.1.1");
        assert_eq!(t.insert(n, Contact::Response, 0), Inserted::Added);
        t.insert(n, Contact::Query, REFRESH_AFTER_SECS - 1);
        assert_eq!(
            t.refresh_targets(REFRESH_AFTER_SECS, || [0x55; 20]).len(),
            1
        );
        // A response does.
        t.insert(n, Contact::Response, REFRESH_AFTER_SECS - 1);
        assert!(
            t.refresh_targets(REFRESH_AFTER_SECS, || [0x55; 20])
                .is_empty()
        );
    }

    #[test]
    fn a_moved_node_keeps_its_health() {
        let mut old = RoutingTable::new(NodeId([0; 20]), false);
        let n = node(id(0x80, 1), "1.1.1.1");
        old.insert(n, Contact::Response, 0);
        old.failed(&n.id, n.addr, 1);
        let later = GOOD_FOR_SECS + 1;
        let mut new = RoutingTable::new(NodeId([0xff; 20]), false);
        for e in old.entries() {
            assert_eq!(new.reinsert(e, later), Inserted::Added);
        }
        let moved = new.get(&n.id).unwrap();
        assert_eq!(moved.status(later), Status::Questionable);
        assert_eq!(moved.failures, 1);
        assert_eq!(new.good(later), 0);
    }

    #[test]
    fn an_answer_without_an_id_refreshes_only_its_own_entry() {
        let mut t = RoutingTable::new(NodeId([0; 20]), false);
        let n = node(id(0x80, 1), "1.1.1.1");
        let cached = node(id(0x40, 1), "2.2.2.2");
        assert_eq!(t.insert(n, Contact::Response, 0), Inserted::Added);
        assert_eq!(t.insert(cached, Contact::Query, 0), Inserted::Cached);
        t.failed(&n.id, n.addr, 1);
        let entry = |t: &RoutingTable| {
            let e = t.get(&n.id).unwrap();
            (e.failures, e.last_response)
        };
        // Another address, or an id that only waits in the cache: nothing.
        t.confirm(&n.id, "9.9.9.9:6881".parse().unwrap(), 100);
        t.confirm(&n.id, SocketAddr::new(n.addr.ip(), 6882), 100);
        t.confirm(&cached.id, cached.addr, 100);
        assert_eq!(entry(&t), (1, Some(0)));
        assert_eq!(t.cached(&cached.id).unwrap().last_response, None);
        let far = t.bucket_index(&n.id);
        assert_eq!(t.buckets[far].last_changed, 0);
        // Its own address, later: refreshed.
        t.confirm(&n.id, n.addr, 200);
        assert_eq!(entry(&t), (0, Some(200)));
        assert_eq!(t.buckets[far].last_changed, 200);
    }

    #[test]
    fn a_failure_counts_only_against_the_address_it_was_sent_to() {
        let mut t = RoutingTable::new(NodeId([0; 20]), false);
        let n = node(id(0x80, 1), "1.1.1.1");
        let cached = node(id(0x40, 1), "2.2.2.2");
        assert_eq!(t.insert(n, Contact::Response, 0), Inserted::Added);
        assert_eq!(t.insert(cached, Contact::Query, 0), Inserted::Cached);
        let elsewhere: SocketAddr = "9.9.9.9:6881".parse().unwrap();
        for at in 1..10 {
            t.failed(&n.id, elsewhere, at);
            t.failed(&cached.id, elsewhere, at);
            t.failed(&n.id, SocketAddr::new(n.addr.ip(), 6882), at);
        }
        assert_eq!(t.get(&n.id).unwrap().failures, 0);
        assert!(t.cached(&cached.id).is_some());
        // Its own address, as a v4-mapped one too.
        t.failed(&n.id, "[::ffff:1.1.1.1]:6881".parse().unwrap(), 10);
        t.failed(&n.id, n.addr, 11);
        assert_eq!(t.get(&n.id).unwrap().status(11), Status::Bad);
        t.failed(&cached.id, cached.addr, 12);
        assert!(t.cached(&cached.id).is_none());
    }

    #[test]
    fn ids_cannot_be_hijacked_and_ips_hold_one_id() {
        let mut t = RoutingTable::new(NodeId([0; 20]), false);
        let n = node(id(0x80, 1), "1.1.1.1");
        t.insert(n, Contact::Response, 0);
        let moved = node(id(0x80, 1), "2.2.2.2");
        assert_eq!(
            t.insert(moved, Contact::Response, 1),
            Inserted::Rejected(Reject::AddressMismatch)
        );
        let squatter = node(id(0x80, 2), "1.1.1.1");
        assert_eq!(
            t.insert(squatter, Contact::Response, 1),
            Inserted::Rejected(Reject::IpTaken)
        );
        // Once the holder is bad, the IP frees up.
        t.failed(&n.id, n.addr, 2);
        t.failed(&n.id, n.addr, 3);
        assert_eq!(t.get(&n.id).unwrap().status(3), Status::Bad);
        assert_eq!(t.insert(squatter, Contact::Response, 4), Inserted::Added);
        assert!(t.get(&n.id).is_none());
    }

    #[test]
    fn verified_response_replaces_unverified_cached_address() {
        // Found by the invariant property test: the cached copy used to
        // linger, leaving the id in the table twice.
        let mut t = RoutingTable::new(NodeId([0; 20]), false);
        let spoofed = node(id(0x80, 1), "1.1.1.1");
        let real = node(id(0x80, 1), "2.2.2.2");
        assert_eq!(t.insert(spoofed, Contact::Query, 0), Inserted::Cached);
        assert_eq!(t.insert(real, Contact::Response, 1), Inserted::Added);
        assert_eq!(t.get(&real.id).unwrap().info.addr, real.addr);
        // The spoofed IP is free again.
        assert_eq!(
            t.insert(node(id(0x80, 9), "1.1.1.1"), Contact::Response, 2),
            Inserted::Added
        );
        // A verified address is never displaced by a different one.
        let other = node(id(0x80, 1), "3.3.3.3");
        assert_eq!(
            t.insert(other, Contact::Response, 3),
            Inserted::Rejected(Reject::AddressMismatch)
        );
    }

    #[test]
    fn health_follows_responses() {
        let mut e = Entry::new(node([1; 20], "1.1.1.1"));
        assert_eq!(e.status(0), Status::Questionable);
        e.touch(Contact::Response, 100);
        assert_eq!(e.status(100 + GOOD_FOR_SECS - 1), Status::Good);
        assert_eq!(e.status(100 + GOOD_FOR_SECS), Status::Questionable);
        e.touch(Contact::Query, 2000);
        assert_eq!(e.status(2000), Status::Questionable);
        e.failures = MAX_FAILURES;
        assert_eq!(e.status(2000), Status::Bad);
    }

    #[test]
    fn splits_near_own_id_and_stays_bounded_far_away() {
        let own = NodeId([0; 20]);
        let mut t = RoutingTable::new(own, false);
        // 20 far nodes (first bit set) share bucket 0 after splits: only K fit.
        for i in 0..20u8 {
            t.insert(
                node(id(0x80 | i, i), &format!("1.0.0.{i}")),
                Contact::Response,
                0,
            );
        }
        assert_eq!(
            t.entries()
                .filter(|e| prefix_len(&own, &e.info.id) == 0)
                .count(),
            K
        );
        // Nodes ever closer to us keep splitting the last bucket.
        for bits in 1..40u8 {
            let mut x = [0u8; 20];
            let bit = bits as usize;
            x[bit / 8] = 0x80 >> (bit % 8);
            t.insert(node(x, &format!("2.0.0.{bits}")), Contact::Response, 0);
        }
        assert!(t.bucket_count() > 30);
        for (i, b) in t.buckets.iter().enumerate() {
            assert!(b.entries.len() <= K);
            for e in &b.entries {
                let p = prefix_len(&own, &e.info.id);
                if i + 1 < t.bucket_count() {
                    assert_eq!(p, i, "entry in the wrong bucket");
                } else {
                    assert!(p >= i);
                }
            }
        }
    }

    #[test]
    fn full_bucket_asks_for_pings_then_promotes_replacement() {
        let own = NodeId([0; 20]);
        let mut t = RoutingTable::new(own, false);
        // Fill the far bucket (and force splits past it with one near node).
        t.insert(node(id(0x00, 1), "9.9.9.9"), Contact::Response, 0);
        let far: Vec<NodeInfo> = (0..K as u8)
            .map(|i| node(id(0x80 | i, 7), &format!("1.0.0.{i}")))
            .collect();
        for n in &far {
            t.insert(*n, Contact::Response, 0);
        }
        let newcomer = node(id(0xf0, 7), "3.3.3.3");
        // While everyone is good, the newcomer is only cached.
        assert_eq!(t.insert(newcomer, Contact::Response, 10), Inserted::Cached);
        // Later, the old nodes are questionable: ping them.
        let later = 10 + GOOD_FOR_SECS;
        let Inserted::Pending(ping) = t.insert(newcomer, Contact::Response, later) else {
            panic!("expected pings");
        };
        assert_eq!(ping.len(), K);
        // One fails twice: the newcomer takes its slot.
        t.failed(&far[0].id, far[0].addr, later + 1);
        t.failed(&far[0].id, far[0].addr, later + 2);
        assert!(t.get(&far[0].id).is_none());
        assert!(t.get(&newcomer.id).is_some());
    }

    #[test]
    fn closest_orders_by_xor_distance_and_skips_bad() {
        let own = NodeId([0; 20]);
        let mut t = RoutingTable::new(own, false);
        let nodes: Vec<NodeInfo> = [0x10u8, 0x20, 0x30, 0x40]
            .iter()
            .enumerate()
            .map(|(i, b)| node(id(*b, 0), &format!("5.0.0.{i}")))
            .collect();
        for n in &nodes {
            t.insert(*n, Contact::Response, 0);
        }
        let target = NodeId(id(0x31, 0));
        let got: Vec<u8> = t.closest(&target, 3, 0).iter().map(|n| n.id.0[0]).collect();
        assert_eq!(got, [0x30, 0x20, 0x10]);
        t.failed(&nodes[2].id, nodes[2].addr, 1);
        t.failed(&nodes[2].id, nodes[2].addr, 2);
        let got: Vec<u8> = t.closest(&target, 3, 2).iter().map(|n| n.id.0[0]).collect();
        assert_eq!(got, [0x20, 0x10, 0x40]);
    }

    #[test]
    fn join_targets_cover_every_level_above_the_closest_neighbour() {
        let own = NodeId([0; 20]);
        let mut t = RoutingTable::new(own, false);
        assert!(
            t.join_targets(32, || [0xff; 20]).is_empty(),
            "no neighbour, no levels"
        );
        // The closest neighbour shares 13 bits: levels 0..13, each target
        // in its level, whatever the table has split into.
        let mut id = [0; 20];
        id[1] = 0x04;
        t.insert(
            NodeInfo {
                id: NodeId(id),
                addr: "10.0.0.1:1".parse().unwrap(),
            },
            Contact::Response,
            0,
        );
        let targets = t.join_targets(32, || [0x5a; 20]);
        let levels: Vec<usize> = targets.iter().map(|x| prefix_len(&own, x)).collect();
        assert_eq!(levels, (0..13).collect::<Vec<_>>());
        // Capped from the farthest level.
        let capped = t.join_targets(5, || [0x5a; 20]);
        let levels: Vec<usize> = capped.iter().map(|x| prefix_len(&own, x)).collect();
        assert_eq!(levels, (0..5).collect::<Vec<_>>());
    }

    #[test]
    fn refresh_targets_land_in_their_buckets() {
        let own = NodeId([0x5a; 20]);
        let mut t = RoutingTable::new(own, false);
        for i in 0..40u8 {
            let mut x = own.0;
            x[(i / 8) as usize] ^= 0x80 >> (i % 8);
            t.insert(node(x, &format!("6.0.0.{i}")), Contact::Response, 0);
        }
        let targets = t.refresh_targets(REFRESH_AFTER_SECS, || [0xff; 20]);
        assert_eq!(targets.len(), t.bucket_count());
        for (i, target) in targets.iter().enumerate() {
            if i + 1 < t.bucket_count() {
                assert_eq!(prefix_len(&own, target), i);
            }
        }
        assert!(
            t.refresh_targets(REFRESH_AFTER_SECS - 1, || [0; 20])
                .is_empty()
        );
    }

    /// DHT-08: a bucket whose refresh lookup started isn't stale again
    /// until [`REFRESH_AFTER_SECS`] later, even if the lookup changed
    /// nothing (a region with no live node); the others stay stale. The
    /// stamp survives a split, in both halves.
    #[test]
    fn a_refreshed_bucket_waits_its_interval_whatever_the_lookup_found() {
        let own = NodeId([0; 20]);
        let mut t = RoutingTable::new(own, false);
        // One near node and K far ones: two buckets after one split.
        t.insert(node(id(0x01, 1), "9.9.9.9"), Contact::Response, 0);
        for i in 0..K as u8 {
            t.insert(
                node(id(0x80 | i, 7), &format!("1.0.0.{i}")),
                Contact::Response,
                0,
            );
        }
        t.insert(node(id(0x02, 1), "9.9.9.8"), Contact::Response, 0);
        let count = t.bucket_count();
        assert!(count >= 2);
        let stale = REFRESH_AFTER_SECS;
        let targets = t.refresh_targets(stale, || [0x33; 20]);
        assert_eq!(targets.len(), count, "every bucket is stale");
        // The far bucket's refresh starts; nothing answers.
        t.refreshed(&targets[0], stale);
        let next = t.refresh_targets(stale + 1, || [0x33; 20]);
        assert_eq!(next.len(), count - 1, "the refreshed bucket waits");
        assert!(next.iter().all(|x| prefix_len(&own, x) != 0));
        assert_eq!(
            t.refresh_targets(2 * stale - 1, || [0x33; 20]).len(),
            count - 1
        );
        assert_eq!(t.refresh_targets(2 * stale, || [0x33; 20]).len(), count);

        // A refreshed last bucket that splits passes its stamp on.
        let mut t = RoutingTable::new(own, false);
        for i in 0..K as u8 {
            t.insert(
                node(id(0x80 | i, 7), &format!("1.0.0.{i}")),
                Contact::Response,
                0,
            );
        }
        assert_eq!(t.bucket_count(), 1);
        t.refreshed(&NodeId(id(0x01, 0)), stale);
        t.insert(node(id(0x01, 1), "9.9.9.9"), Contact::Response, 0);
        assert!(t.bucket_count() > 1);
        assert!(t.refresh_targets(stale + 1, || [0x33; 20]).is_empty());
    }

    /// DHT-08: a full last bucket with a bad entry gives the newcomer
    /// that slot instead of splitting, so dead entries can't deepen the
    /// table.
    #[test]
    fn a_full_last_bucket_replaces_a_bad_entry_before_splitting() {
        let own = NodeId([0; 20]);
        let mut t = RoutingTable::new(own, false);
        let far: Vec<NodeInfo> = (0..K as u8)
            .map(|i| node(id(0x80 | i, 7), &format!("1.0.0.{i}")))
            .collect();
        for n in &far {
            t.insert(*n, Contact::Response, 0);
        }
        assert_eq!(t.bucket_count(), 1);
        t.failed(&far[3].id, far[3].addr, 1);
        t.failed(&far[3].id, far[3].addr, 2);
        assert_eq!(t.get(&far[3].id).map(|e| e.status(2)), Some(Status::Bad));
        let near = node(id(0x01, 1), "9.9.9.9");
        assert_eq!(
            t.insert(near, Contact::Response, 3),
            Inserted::Replaced(far[3])
        );
        assert_eq!(t.bucket_count(), 1, "no split while a bad slot is free");
        assert!(t.get(&far[3].id).is_none());
        // With no bad entry left, the next newcomer splits as before.
        t.insert(node(id(0x02, 1), "9.9.9.8"), Contact::Response, 4);
        assert!(t.bucket_count() > 1);
        assert_invariants(&t);
    }

    /// Checks every structural invariant of the table.
    fn assert_invariants(t: &RoutingTable) {
        let mut ids = std::collections::HashSet::new();
        let mut ips = std::collections::HashMap::new();
        for (i, b) in t.buckets.iter().enumerate() {
            assert!(b.entries.len() <= K, "bucket {i} overfull");
            assert!(b.replacements.len() <= K, "replacements {i} overfull");
            for e in b.entries.iter().chain(b.replacements.iter()) {
                let p = prefix_len(&t.own, &e.info.id);
                if i + 1 < t.buckets.len() {
                    assert_eq!(p, i, "entry in the wrong bucket");
                } else {
                    assert!(p >= i, "entry in the wrong bucket");
                }
                assert!(ids.insert(e.info.id), "duplicate id");
                if let Some(k) = prefix_key(e.info.addr.ip()) {
                    assert!(ips.insert(k, e.info.id).is_none(), "duplicate prefix");
                }
                assert_ne!(e.info.id, t.own);
            }
        }
        assert_eq!(ips, t.ips, "ip index out of sync");
        for e in t.entries() {
            assert!(e.last_response.is_some(), "an unverified entry in a bucket");
        }
    }

    /// Fills the far bucket (top bit set, own id 0) and its replacement
    /// cache with verified nodes.
    fn fill_far_bucket(t: &mut RoutingTable, ipv6: bool) {
        for i in 0..(2 * K) as u16 {
            let mut x = [i as u8; 20];
            x[0] = 0x80 | i as u8;
            let ip: IpAddr = if ipv6 {
                IpAddr::V6(Ipv6Addr::new(0x2001, 0x4860, i, 0, 0, 0, 0, 1))
            } else {
                IpAddr::from([9, 9, i as u8, 1])
            };
            t.insert(
                NodeInfo {
                    id: NodeId(x),
                    addr: SocketAddr::new(ip, 6881),
                },
                Contact::Response,
                0,
            );
        }
        let far = t.bucket_index(&NodeId([0x80; 20]));
        assert_eq!(t.buckets[far].replacements.len(), K);
    }

    /// The verified entries, main and cached, with their addresses.
    fn verified(t: &RoutingTable) -> std::collections::HashSet<(NodeId, SocketAddr)> {
        t.buckets
            .iter()
            .flat_map(|b| b.entries.iter().chain(b.replacements.iter()))
            .filter(|e| e.last_response.is_some())
            .map(|e| (e.info.id, e.info.addr))
            .collect()
    }

    /// Every entry's failure count, main and cached.
    fn failures(t: &RoutingTable) -> std::collections::HashMap<NodeInfo, u8> {
        t.buckets
            .iter()
            .flat_map(|b| b.entries.iter().chain(b.replacements.iter()))
            .map(|e| (e.info, e.failures))
            .collect()
    }

    #[derive(Debug, Clone)]
    enum Op {
        Insert {
            id: u8,
            ip: u8,
            port: u16,
            response: bool,
            /// An id in the far bucket, where [`fill`] puts a full cache.
            far: bool,
        },
        Fail {
            /// An existing entry (main or cached) by index, else this id
            /// and address.
            known: Option<u16>,
            id: u8,
            ip: u8,
            port: u16,
        },
        Remove {
            id: u8,
        },
        Tick(u16),
    }

    fn op() -> impl proptest::strategy::Strategy<Value = Op> {
        use proptest::prelude::*;
        prop_oneof![
            6 => (any::<u8>(), 0u8..60, 1u16..4, any::<bool>(), proptest::bool::weighted(0.3))
                .prop_map(|(id, ip, port, response, far)| Op::Insert { id, ip, port, response, far }),
            3 => (proptest::option::weighted(0.8, any::<u16>()), any::<u8>(), 0u8..60, 1u16..4)
                .prop_map(|(known, id, ip, port)| Op::Fail { known, id, ip, port }),
            1 => any::<u8>().prop_map(|id| Op::Remove { id }),
            1 => any::<u16>().prop_map(Op::Tick),
        ]
    }

    /// A test address from a small seed. IPv4: one address per seed.
    /// IPv6: a few hosts in each of a few /64s, a v4-mapped address for
    /// one seed in four, and a link-local (exempt) one for seeds past 50.
    fn addr(ipv6: bool, ip: u8, port: u16) -> SocketAddr {
        if !ipv6 {
            return SocketAddr::from(([7, 0, 0, ip], port));
        }
        let v6 = if ip >= 50 {
            Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, u16::from(ip))
        } else if ip.is_multiple_of(4) {
            std::net::Ipv4Addr::new(7, 0, 0, ip / 8).to_ipv6_mapped()
        } else {
            Ipv6Addr::new(0x2001, 0xdb8, 0, u16::from(ip % 5), 0, 0, 0, u16::from(ip))
        };
        SocketAddr::from((v6, port))
    }

    /// Spreads a small id seed over the keyspace, with some ids close to
    /// our own so buckets split.
    fn spread(seed: u8) -> NodeId {
        let mut x = [seed.wrapping_mul(97); 20];
        x[0] = seed >> (seed % 8);
        NodeId(x)
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(512))]

        /// Also: at most one entry per [`prefix_key`] (IPv4 address, IPv6
        /// /64, a v4-mapped address as its IPv4 one) across entries and
        /// replacements, exempt addresses unlimited.
        #[test]
        fn invariants_hold_under_random_operations(
            ipv6 in proptest::prelude::any::<bool>(),
            fill in proptest::prelude::any::<bool>(),
            ops in proptest::collection::vec(op(), 1..300),
        ) {
            let mut t = RoutingTable::new(NodeId([0; 20]), ipv6);
            let mut now = 0u64;
            if fill {
                fill_far_bucket(&mut t, ipv6);
            }
            for op in ops {
                match op {
                    Op::Insert { id, ip, port, response, far } => {
                        let mut nid = spread(id);
                        if far {
                            nid.0[0] |= 0x80;
                        }
                        let info = NodeInfo { id: nid, addr: addr(ipv6, ip, port) };
                        let contact = if response { Contact::Response } else { Contact::Query };
                        let before = verified(&t);
                        t.insert(info, contact, now);
                        if !response {
                            assert!(
                                before.is_subset(&verified(&t)),
                                "a query removed a verified entry"
                            );
                        }
                    }
                    Op::Fail { known, id, ip, port } => {
                        let before = failures(&t);
                        let mut all: Vec<NodeInfo> = before.keys().copied().collect();
                        all.sort_by_key(|n| n.id);
                        let (fid, to) = match known {
                            Some(k) if !all.is_empty() => {
                                let n = all[usize::from(k) % all.len()];
                                (n.id, n.addr)
                            }
                            _ => (spread(id), addr(ipv6, ip, port)),
                        };
                        t.failed(&fid, to, now);
                        let after = failures(&t);
                        for n in before.keys() {
                            if n.id != fid || !same_addr(n.addr, to) {
                                assert!(after.contains_key(n), "a failure removed another entry");
                            }
                        }
                        for (n, count) in after {
                            if n.id != fid || !same_addr(n.addr, to) {
                                assert_eq!(
                                    before.get(&n).copied().unwrap_or(count),
                                    count,
                                    "a failure counted against another address"
                                );
                            }
                        }
                    }
                    Op::Remove { id } => {
                        t.remove(&spread(id));
                    }
                    Op::Tick(s) => now += u64::from(s),
                }
                assert_invariants(&t);
            }
        }
    }
}
