//! Iterative Kademlia lookups: ask the closest known nodes for even closer
//! ones, at most [`ALPHA`] queries in flight, until the [`K`] closest
//! nodes that are still answering have all answered.

use std::net::SocketAddr;

use tokio::time::Instant;

use super::limits::{Network, source};

use lodestar_metainfo::InfoHash;

use crate::bep33::Bloom;
use crate::compact::{NodeId, NodeInfo};
use crate::routing::{K, prefix_key};
use crate::secure_id;

mod values;
pub(crate) use values::{MAX_VALUES, SentBy, Values};

pub(crate) const ALPHA: usize = 3;
/// Candidates kept per lookup; the far tail is never queried anyway.
const CAP: usize = 64;

#[cfg(feature = "testing")]
thread_local! {
    static LIMITS_LIFTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The simulator's seam (feature `testing`, never in a production build):
/// lookups made on this thread while the guard lives take every node a
/// reply lists, with no per-source share ([`Lookup::absorb`]). The
/// simulator runs the node on its own current-thread runtime, on the
/// test's thread.
#[cfg(feature = "testing")]
#[derive(Debug)]
#[must_use = "the limits stay lifted only while the guard lives"]
pub struct LiftLookupLimits(bool);

#[cfg(feature = "testing")]
impl LiftLookupLimits {
    pub fn set() -> LiftLookupLimits {
        LiftLookupLimits(LIMITS_LIFTED.with(|c| c.replace(true)))
    }
}

#[cfg(feature = "testing")]
impl Drop for LiftLookupLimits {
    fn drop(&mut self) {
        LIMITS_LIFTED.with(|c| c.set(self.0));
    }
}

/// Whether [`LiftLookupLimits`] holds on this thread; never in production.
fn limits_lifted() -> bool {
    #[cfg(feature = "testing")]
    {
        LIMITS_LIFTED.with(std::cell::Cell::get)
    }
    #[cfg(not(feature = "testing"))]
    {
        false
    }
}
/// The most queries one lookup sends, to candidates and outside the list
/// together. A lookup in crawler-sim sends at most 35 (2026-12-04), so
/// an ordinary lookup rarely reaches it.
pub(crate) const MAX_LOOKUP_QUERIES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Fresh,
    InFlight,
    /// CR-SOFT-TIMEOUT: asked, unanswered past the soft timeout. Its query
    /// is still out and still holds its [`ALPHA`] lane (a late answer
    /// settles it), but it gives its place among the [`K`] closest up: the
    /// next candidate is asked once a lane frees, and the leg can end once
    /// [`K`] others have answered.
    Slow,
    Responded,
    Failed,
}

#[derive(Debug)]
struct Candidate {
    info: NodeInfo,
    distance: [u8; 20],
    state: State,
    /// BEP 33 `(BFsd, BFpe)` from a scrape answer.
    blooms: Option<Box<(Bloom, Bloom)>>,
    /// The [`source`] of the reply that listed it; `None` for one from a
    /// routing table, or listed by an exempt address.
    via: Option<Network>,
}

impl Candidate {
    /// A valid BEP 42 id for its address (or an exempt address).
    fn preferred(&self) -> bool {
        secure_id::prefers(&self.info.id, &self.info.addr.ip())
    }
}

#[derive(Debug)]
pub(crate) struct Lookup {
    pub target: NodeId,
    pub owner: Option<u32>,
    /// Index of the address family (socket) this lookup runs on.
    pub family: usize,
    candidates: Vec<Candidate>,
    /// Queries out to candidates: [`State::InFlight`] and [`State::Slow`].
    in_flight: usize,
    /// CR-SOFT-TIMEOUT: of those, the [`State::Slow`] ones.
    slow: usize,
    /// The leg's values, shared out by source ([`Values`]).
    pub peers: Values,
    /// Queries sent outside the candidate list (e.g. to bootstrap
    /// routers, whose ids we don't know yet).
    pub extra_in_flight: usize,
    /// `Some` for a get_peers lookup, `None` for find_node.
    pub info_hash: Option<InfoHash>,
    /// A BEP 33 scrape: get_peers with `scrape=1`, answered with counts.
    pub scrape: bool,
    /// CR-1b: the sampler's exploration `find_node`, whose new contacts
    /// count as `dht_target_novel_nodes_total{kind="explore"}`.
    pub explore: bool,
    /// CR-1b: an exploration lookup whose prefix target hasn't been sent
    /// yet; its first send moves the explore cursor.
    pub prefix_pending: bool,
    /// The self-lookup of a bootstrap round ([`super::actor`]'s
    /// `start_bootstrap`): its end lets parked requests start and plans
    /// the join refresh. Marked explicitly, since BEP 42 can change our
    /// id, and so the target, while it runs.
    pub bootstrap: bool,
    /// Queries sent for this lookup, to candidates and outside the list.
    pub sent: usize,
    pub started: Instant,
    /// The most nodes taken from one reply, and the most live candidates
    /// one source keeps: [`K`] ([`Lookup::absorb`]).
    per_source: usize,
    /// Candidates each source has listed over the lookup's life, failed
    /// ones included: at most twice [`Lookup::per_source`].
    listed: Vec<(Network, usize)>,
}

impl Lookup {
    pub fn new(target: NodeId, family: usize) -> Lookup {
        Lookup {
            target,
            owner: None,
            family,
            candidates: Vec::new(),
            in_flight: 0,
            slow: 0,
            peers: Values::default(),
            extra_in_flight: 0,
            info_hash: None,
            scrape: false,
            explore: false,
            prefix_pending: false,
            bootstrap: false,
            sent: 0,
            started: Instant::now(),
            per_source: if limits_lifted() { usize::MAX } else { K },
            listed: Vec::new(),
        }
    }

    /// Adds a candidate (from a routing table or a response's `nodes`).
    /// One live candidate per network prefix ([`prefix_key`]: an IPv4
    /// address, an IPv6 /64), the first one heard of; a failed candidate
    /// gives its prefix up. Exempt addresses are unlimited.
    pub fn add(&mut self, info: NodeInfo) {
        self.add_via(info, None);
    }

    /// [`Lookup::add`] for a node a reply from source `via` listed. One
    /// source keeps at most [`K`] live candidates in the lookup, and lists
    /// at most 2[`K`] over the lookup's life.
    fn add_via(&mut self, info: NodeInfo, via: Option<Network>) {
        let key = prefix_key(info.addr.ip());
        if self.candidates.iter().any(|c| {
            c.info.id == info.id
                || (key.is_some()
                    && c.state != State::Failed
                    && prefix_key(c.info.addr.ip()) == key)
        }) {
            return;
        }
        if via.is_some()
            && self
                .candidates
                .iter()
                .filter(|c| c.via == via && c.state != State::Failed)
                .count()
                >= self.per_source
        {
            return;
        }
        let listed = via.and_then(|v| self.listed.iter().position(|(n, _)| *n == v));
        if listed.is_some_and(|i| self.listed[i].1 >= self.per_source.saturating_mul(2)) {
            return;
        }
        let distance = info.id.distance(&self.target);
        let pos = self.candidates.partition_point(|c| c.distance < distance);
        if pos >= CAP {
            return;
        }
        match (listed, via) {
            (Some(i), _) => self.listed[i].1 += 1,
            (None, Some(v)) => self.listed.push((v, 1)),
            (None, None) => {}
        }
        self.candidates.insert(
            pos,
            Candidate {
                info,
                distance,
                state: State::Fresh,
                blooms: None,
                via,
            },
        );
        // Drop the farthest candidates whose queries aren't out, so a
        // late answer still finds its candidate: invalid BEP 42 ids first.
        while self.candidates.len() > CAP {
            let idle = |c: &Candidate| !matches!(c.state, State::InFlight | State::Slow);
            let drop = self
                .candidates
                .iter()
                .rposition(|c| idle(c) && !c.preferred())
                .or_else(|| self.candidates.iter().rposition(idle));
            match drop {
                Some(i) => {
                    self.candidates.remove(i);
                }
                None => break,
            }
        }
    }

    /// Whether a candidate takes one of the K slots. In a scrape, the
    /// first K responders that sent no filters (they don't store the hash,
    /// or don't speak BEP 33) give their slot up, so the lookup reaches the
    /// nodes that do; that bounds a scrape at 2K answers. A slow candidate
    /// (CR-SOFT-TIMEOUT) gives its slot up, as a failed one does: when
    /// choosing whom to ask, so the next candidate is asked once a lane
    /// frees, and in the end tests.
    fn slot_filter(scrape: bool) -> impl FnMut(&Candidate) -> bool {
        let mut skipped = 0;
        move |c: &Candidate| {
            if matches!(c.state, State::Failed | State::Slow) {
                return false;
            }
            if scrape && c.state == State::Responded && c.blooms.is_none() && skipped < K {
                skipped += 1;
                return false;
            }
            true
        }
    }

    /// Candidates to query now, marked in flight.
    #[cfg(test)]
    pub fn next(&mut self) -> Vec<NodeInfo> {
        self.next_limit(ALPHA)
    }

    /// Up to `limit` fresh candidates among the [`K`] closest live ones,
    /// marked in flight, within [`ALPHA`] queries out. Valid BEP 42 ids
    /// are asked first, closest first within each kind.
    pub fn next_limit(&mut self, limit: usize) -> Vec<NodeInfo> {
        let mut counts = Lookup::slot_filter(self.scrape);
        let window: Vec<usize> = (0..self.candidates.len())
            .filter(|&i| counts(&self.candidates[i]))
            .take(K)
            .filter(|&i| self.candidates[i].state == State::Fresh)
            .collect();
        let (valid, invalid): (Vec<usize>, Vec<usize>) = window
            .into_iter()
            .partition(|&i| self.candidates[i].preferred());
        let mut out = Vec::new();
        for i in valid.into_iter().chain(invalid) {
            if self.in_flight >= ALPHA || out.len() >= limit {
                break;
            }
            let c = &mut self.candidates[i];
            c.state = State::InFlight;
            self.in_flight += 1;
            out.push(c.info);
        }
        out
    }

    /// Settles the query out to `id`, once: in flight, or (CR-SOFT-TIMEOUT)
    /// slow. Either way its lane frees now.
    fn settle(&mut self, id: &NodeId, state: State) -> bool {
        match self
            .candidates
            .iter_mut()
            .find(|c| c.info.id == *id && matches!(c.state, State::InFlight | State::Slow))
        {
            Some(c) => {
                if c.state == State::Slow {
                    self.slow -= 1;
                }
                self.in_flight -= 1;
                c.state = state;
                true
            }
            None => false,
        }
    }

    /// CR-SOFT-TIMEOUT: the query out to `id` has gone unanswered past the
    /// soft timeout. It keeps its [`ALPHA`] lane, so a leg never has more
    /// than [`ALPHA`] queries out, but it gives its place among the [`K`]
    /// closest up: the next candidate is asked once a lane frees, and the
    /// leg can end once [`K`] others have answered. Its answer, if one comes
    /// before the query timeout, still settles it. False when `id` has no
    /// query in flight.
    pub fn soft_expire(&mut self, id: &NodeId) -> bool {
        match self
            .candidates
            .iter_mut()
            .find(|c| c.info.id == *id && c.state == State::InFlight)
        {
            Some(c) => {
                c.state = State::Slow;
                self.slow += 1;
                true
            }
            None => false,
        }
    }

    /// CR-SOFT-TIMEOUT: queries out past the soft timeout, still awaiting
    /// an answer.
    #[cfg(test)]
    pub fn slow(&self) -> usize {
        self.slow
    }

    /// Answers among the K closest live candidates.
    #[cfg(test)]
    pub fn answered_live(&self) -> usize {
        let mut counts = Lookup::slot_filter(self.scrape);
        self.candidates
            .iter()
            .filter(|c| counts(c))
            .take(K)
            .filter(|c| c.state == State::Responded)
            .count()
    }

    /// A queried node answered from `from`. Returns whether it was one
    /// of ours.
    pub fn on_response(
        &mut self,
        id: &NodeId,
        from: SocketAddr,
        nodes: impl Iterator<Item = NodeInfo>,
        peers: &[SocketAddr],
    ) -> bool {
        let ours = self.settle(id, State::Responded);
        self.absorb(from, nodes, peers);
        ours
    }

    /// Takes a reply's nodes (by their own XOR distance) and peers without
    /// settling any candidate: for a query outside the candidate list. At
    /// most [`K`] nodes are taken from one reply, and `from`'s [`source`]
    /// keeps at most [`K`] live candidates ([`Lookup::add_via`]); an exempt
    /// address's source isn't limited, as in [`Lookup::add`]. The peers are
    /// filed under `from`'s source, which gets its share of the leg's
    /// [`MAX_VALUES`] ([`Values`]).
    pub fn absorb(
        &mut self,
        from: SocketAddr,
        nodes: impl Iterator<Item = NodeInfo>,
        peers: &[SocketAddr],
    ) {
        let net = source(from.ip());
        let via = prefix_key(from.ip()).map(|_| net);
        for n in nodes.take(self.per_source) {
            self.add_via(n, via);
        }
        for peer in peers {
            self.peers.insert(net, *peer);
        }
    }

    /// Queries the lookup may still send ([`MAX_LOOKUP_QUERIES`]).
    pub fn queries_left(&self) -> usize {
        MAX_LOOKUP_QUERIES.saturating_sub(self.sent)
    }

    /// No query of the lookup's is out, to a candidate or outside the list.
    pub fn idle(&self) -> bool {
        self.in_flight == 0 && self.extra_in_flight == 0
    }

    pub fn on_failure(&mut self, id: &NodeId) {
        self.settle(id, State::Failed);
    }

    /// A query to `id` couldn't be sent for lack of budget: it goes back
    /// to fresh, to be asked on a later drive, rather than counting as a
    /// node that failed to answer.
    pub fn retry_later(&mut self, id: &NodeId) {
        // Only a query just handed out, never a slow one still out.
        if let Some(c) = self
            .candidates
            .iter_mut()
            .find(|c| c.info.id == *id && c.state == State::InFlight)
        {
            c.state = State::Fresh;
            self.in_flight -= 1;
        }
    }

    /// Keeps the BEP 33 filters an in-flight node answered with. Call
    /// before [`Lookup::on_response`] settles it.
    pub fn record_blooms(
        &mut self,
        id: &NodeId,
        seeds: Option<&[u8; 256]>,
        peers: Option<&[u8; 256]>,
    ) {
        if seeds.is_none() && peers.is_none() {
            return;
        }
        if let Some(c) = self
            .candidates
            .iter_mut()
            .find(|c| c.info.id == *id && c.state == State::InFlight)
        {
            let copy = |b: Option<&[u8; 256]>| b.map_or_else(Bloom::default, |b| Bloom(*b));
            c.blooms = Some(Box::new((copy(seeds), copy(peers))));
        }
    }

    /// The union of the filters from the [`K`] closest responders that
    /// sent any, and how many that was. Nodes that don't store the hash
    /// (or don't speak BEP 33) send none and so don't take a slot.
    pub fn scrape_blooms(&self) -> (Bloom, Bloom, u8) {
        let (mut seeds, mut peers, mut n) = (Bloom::default(), Bloom::default(), 0u8);
        for (sd, pe) in self
            .candidates
            .iter()
            .filter(|c| c.state == State::Responded)
            .filter_map(|c| c.blooms.as_deref())
            .take(K)
        {
            seeds.union(sd);
            peers.union(pe);
            n += 1;
        }
        (seeds, peers, n)
    }

    /// Done when nothing is in flight and the K closest live candidates
    /// have all answered. CR-SOFT-TIMEOUT: slow queries out don't hold it
    /// once the K closest candidates that are neither failed nor slow have
    /// all answered. With fewer than K such answers, the leg waits for the
    /// slow ones to settle (answer or reach the query timeout), as with the
    /// switch off.
    pub fn is_done(&self) -> bool {
        if self.in_flight > self.slow || self.extra_in_flight > 0 {
            return false;
        }
        let mut counts = Lookup::slot_filter(self.scrape);
        let mut answered = 0;
        for c in self.candidates.iter().filter(|c| counts(c)).take(K) {
            if c.state == State::Fresh {
                return false;
            }
            answered += 1;
        }
        self.slow == 0 || answered >= K
    }

    /// CR-LOOKUP-END's convergence test: the [`K`] closest candidates that
    /// haven't failed have all answered, so no closer node is left to ask
    /// (candidates are kept in distance order), and they answered from at
    /// least `networks` distinct sources (an IPv4 /24 or an IPv6 /48, one
    /// operator's usual allocation). Unlike
    /// [`Lookup::is_done`], it doesn't wait for queries still out to
    /// candidates outside that set. It does wait for a query outside the
    /// candidate list (a hint, a router): that's at most one per leg, and
    /// often the leg's best source of values. The network rule keeps one
    /// operator from ending a leg early by answering, at once, for made-up
    /// ids it lists just next to the target. Whatever it says,
    /// [`Lookup::is_done`] still ends the leg as before.
    pub fn closest_answered(&self, networks: usize) -> bool {
        if self.is_done() {
            return true;
        }
        if self.extra_in_flight > 0 {
            return false;
        }
        let mut seen: Vec<Network> = Vec::with_capacity(networks);
        let mut answered = 0;
        for c in self
            .candidates
            .iter()
            .filter(|c| !matches!(c.state, State::Failed | State::Slow))
            .take(K)
        {
            if c.state != State::Responded {
                return false;
            }
            let net = source(c.info.addr.ip());
            if seen.len() < networks && !seen.contains(&net) {
                seen.push(net);
            }
            answered += 1;
        }
        // CR-SOFT-TIMEOUT: with slow queries out, only K answers are a
        // closest set (as in [`Lookup::is_done`]).
        seen.len() >= networks && (self.slow == 0 || answered >= K)
    }

    /// Candidates held, in any state.
    #[cfg(test)]
    pub fn candidate_count(&self) -> usize {
        self.candidates.len()
    }

    /// The closest nodes that answered.
    #[cfg(test)]
    pub fn closest(&self) -> impl Iterator<Item = NodeInfo> + '_ {
        self.candidates
            .iter()
            .filter(|c| c.state == State::Responded)
            .map(|c| c.info)
            .take(K)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where a test reply comes from, when that doesn't matter.
    const FROM: SocketAddr = SocketAddr::new(
        std::net::IpAddr::V4(std::net::Ipv4Addr::new(10, 7, 0, 1)),
        1,
    );

    fn n(b: u8) -> NodeInfo {
        NodeInfo {
            id: NodeId([b; 20]),
            addr: SocketAddr::from(([10, 0, 0, b], 1)),
        }
    }

    /// A node in its own /24 (`10.0.<b>.1`), so every one is a network.
    fn spread(b: u8) -> NodeInfo {
        NodeInfo {
            id: NodeId([b; 20]),
            addr: SocketAddr::from(([10, 0, b, 1], 1)),
        }
    }

    /// CR-LOOKUP-END: converged once the K closest that haven't failed
    /// have answered from enough networks, whatever is still out to
    /// candidates beyond them; never while a query outside the list is out.
    #[test]
    fn closest_answered_ignores_queries_beyond_the_closest_set() {
        let mut l = Lookup::new(NodeId([0; 20]), 0);
        // Three far nodes go out.
        for b in [0xF1, 0xF2, 0xF3] {
            l.add(spread(b));
        }
        assert_eq!(l.next().len(), 3);
        assert!(!l.closest_answered(2), "nobody has answered");
        // One answers with K closer nodes; they're asked one at a time.
        l.on_response(&NodeId([0xF1; 20]), FROM, (1..=K as u8).map(spread), &[]);
        while let Some(c) = l.next_limit(1).pop() {
            assert!(!l.closest_answered(2));
            l.on_response(&c.id, FROM, std::iter::empty(), &[]);
        }
        assert!(l.closest_answered(2));
        assert!(!l.is_done(), "two far queries are still out");
        // A failed node in the set gives its place to the next one.
        let mut l = Lookup::new(NodeId([0; 20]), 0);
        l.add(spread(1));
        l.add(spread(2));
        let sent = l.next();
        l.on_failure(&sent[0].id);
        assert!(!l.closest_answered(2));
        l.on_response(&sent[1].id, FROM, std::iter::empty(), &[]);
        assert!(l.closest_answered(2) && l.is_done());
    }

    /// An IPv6 node in `2001:db8:<site>:<subnet>::1`.
    fn site(b: u8, site: u16, subnet: u16) -> NodeInfo {
        NodeInfo {
            id: NodeId([b; 20]),
            addr: SocketAddr::from((
                std::net::Ipv6Addr::new(0x2001, 0xdb8, site, subnet, 0, 0, 0, 1),
                1,
            )),
        }
    }

    /// On IPv6 a source is a /48: a site's many /64s count once, so they
    /// can't converge a leg early between them; a second site can.
    #[test]
    fn one_ipv6_site_is_one_source() {
        let early = |second_site: u16| {
            let mut l = Lookup::new(NodeId([0; 20]), 0);
            // Three far nodes go out.
            for (i, b) in [0xF1u8, 0xF2, 0xF3].into_iter().enumerate() {
                l.add(site(b, 9, i as u16));
            }
            assert_eq!(l.next().len(), 3);
            // One lists K closer nodes, each its own /64; all in one /48,
            // or the last in a second.
            let close = (1..=K as u8).map(|b| {
                let s = if b == K as u8 { second_site } else { 1 };
                site(b, s, u16::from(b))
            });
            l.on_response(&NodeId([0xF1; 20]), FROM, close, &[]);
            while let Some(c) = l.next_limit(1).pop() {
                l.on_response(&c.id, FROM, std::iter::empty(), &[]);
            }
            assert!(!l.is_done(), "two far queries are still out");
            l.closest_answered(2)
        };
        assert!(!early(1), "8 /64s in one /48");
        assert!(early(2), "a second /48");
    }

    /// A hint (or router) query out holds the leg, even with fewer than K
    /// candidates all answered.
    #[test]
    fn closest_answered_waits_for_a_query_outside_the_list() {
        let mut l = Lookup::new(NodeId([0; 20]), 0);
        l.extra_in_flight = 1;
        assert!(!l.closest_answered(1));
        for b in 1..=3 {
            l.add(spread(b));
        }
        for c in l.next() {
            l.on_response(&c.id, FROM, std::iter::empty(), &[]);
        }
        assert!(!l.closest_answered(1), "the hint is still out");
        l.extra_in_flight = 0;
        assert!(l.closest_answered(1));
    }

    /// One network answering at once for made-up ids next to the target
    /// can't converge a leg early; the queries out to others still count.
    #[test]
    fn one_network_cannot_converge_a_leg_early() {
        let mut l = Lookup::new(NodeId([0; 20]), 0);
        for b in [0xF1, 0xF2, 0xF3] {
            l.add(spread(b));
        }
        l.next();
        // The hostile far node lists K ids at its own /24 on many ports.
        let fake = (1..=K as u8).map(|b| NodeInfo {
            id: NodeId([b; 20]),
            addr: SocketAddr::from(([10, 0, 0xF1, 1], u16::from(b))),
        });
        l.on_response(&NodeId([0xF1; 20]), FROM, fake, &[]);
        while let Some(c) = l.next_limit(1).pop() {
            l.on_response(&c.id, FROM, std::iter::empty(), &[]);
        }
        assert!(!l.closest_answered(2), "one network");
        assert!(!l.is_done(), "the honest queries are still out");
    }

    fn values(net: u8, n: u8) -> Vec<SocketAddr> {
        (0..n)
            .map(|i| SocketAddr::from(([10, 9, net, i], 6881)))
            .collect()
    }

    /// A leg's values are shared between sources, within its cap.
    #[test]
    fn leg_values_are_shared_across_sources() {
        let mut l = Lookup::new(NodeId([0; 20]), 0);
        let first = SocketAddr::from(([10, 1, 0, 1], 1));
        let second = SocketAddr::from(([10, 2, 0, 1], 1));
        // Another address in the first's /24 is the same source.
        let first_again = SocketAddr::from(([10, 1, 0, 2], 1));
        l.absorb(first, std::iter::empty(), &values(1, 64));
        assert_eq!(l.peers.len(), MAX_VALUES);
        l.absorb(first_again, std::iter::empty(), &values(3, 64));
        assert!(values(3, 64).iter().all(|v| !l.peers.contains(v)));
        l.absorb(second, std::iter::empty(), &values(2, 5));
        assert_eq!(l.peers.len(), MAX_VALUES);
        assert!(values(2, 5).iter().all(|v| l.peers.contains(v)));
    }

    /// A responder answering alone still fills the whole leg.
    #[test]
    fn one_source_alone_fills_the_leg() {
        let mut l = Lookup::new(NodeId([0; 20]), 0);
        l.add(n(1));
        l.next();
        l.on_response(&NodeId([1; 20]), FROM, std::iter::empty(), &values(1, 100));
        assert_eq!(l.peers.len(), MAX_VALUES);
    }

    /// CR-SOFT-TIMEOUT: a soft-expired query keeps its lane (nothing more
    /// is asked); its late answer settles it once, freeing the lane, and a
    /// repeat or a failure after that does nothing.
    #[test]
    fn a_slow_candidate_keeps_its_lane_and_settles_once() {
        let mut l = Lookup::new(NodeId([0; 20]), 0);
        for b in 1..=6 {
            l.add(spread(b));
        }
        let first = l.next();
        assert_eq!(first.len(), 3);
        assert!(l.soft_expire(&first[0].id));
        assert!(!l.soft_expire(&first[0].id), "already slow");
        assert!(l.soft_expire(&first[1].id) && l.soft_expire(&first[2].id));
        assert_eq!(l.slow(), 3);
        assert!(l.next().is_empty(), "slow queries keep their lanes");
        // The late answer settles once and frees its lane; a repeat and a
        // failure don't.
        assert!(l.on_response(&first[0].id, FROM, std::iter::empty(), &[]));
        assert_eq!(l.slow(), 2);
        assert_eq!(l.next().len(), 1, "its lane, freed by the answer");
        assert!(!l.on_response(&first[0].id, FROM, std::iter::empty(), &[]));
        l.on_failure(&first[0].id);
        assert_eq!(l.slow(), 2);
        // A slow one that times out fails once.
        l.on_failure(&first[1].id);
        assert_eq!(l.slow(), 1);
        l.on_failure(&first[1].id);
        assert_eq!(l.slow(), 1);
    }

    /// CR-SOFT-TIMEOUT: a slow candidate doesn't hold a closest set of K
    /// others that have answered (farther ones asked earlier in the walk),
    /// in either end test; with fewer than K answers the leg waits for it.
    /// Answering late, it counts again.
    #[test]
    fn a_slow_candidate_holds_only_a_short_closest_set() {
        // Three candidates: the slow one holds the end.
        let mut l = Lookup::new(NodeId([0; 20]), 0);
        for b in 1..=3 {
            l.add(spread(b));
        }
        let q = l.next();
        l.on_response(&q[1].id, FROM, std::iter::empty(), &[]);
        l.on_response(&q[2].id, FROM, std::iter::empty(), &[]);
        assert!(l.soft_expire(&q[0].id));
        assert!(!l.is_done() && !l.closest_answered(2), "only 2 answers");
        l.on_response(&q[0].id, FROM, std::iter::empty(), &[]);
        assert!(l.is_done());
        let closest: Vec<u8> = l.closest().map(|i| i.id.0[0]).collect();
        assert_eq!(closest, [1, 2, 3], "counts again once answered");
        // Three far nodes answer first, listing 8 closer ones; the closest
        // of those goes slow and the other 7 answer. With the far ones,
        // that's K answers without it.
        let mut l = Lookup::new(NodeId([0; 20]), 0);
        for b in [0xF1, 0xF2, 0xF3] {
            l.add(spread(b));
        }
        for c in l.next() {
            let close = if c.id.0[0] == 0xF1 {
                (1..=8).map(spread).collect()
            } else {
                vec![]
            };
            l.on_response(&c.id, FROM, close.into_iter(), &[]);
        }
        let first = l.next();
        assert_eq!(first[0].id.0[0], 1);
        assert!(l.soft_expire(&first[0].id));
        for c in &first[1..] {
            l.on_response(&c.id, FROM, std::iter::empty(), &[]);
        }
        while let Some(c) = l.next_limit(1).pop() {
            assert!(!l.is_done());
            l.on_response(&c.id, FROM, std::iter::empty(), &[]);
        }
        assert_eq!(l.answered_live(), K);
        assert!(l.is_done() && l.closest_answered(2));
        // A late answer then still settles it.
        assert!(l.on_response(&first[0].id, FROM, std::iter::empty(), &[]));
        assert_eq!(l.slow(), 0);
    }

    /// CR-SOFT-TIMEOUT: crowding by closer candidates never drops a slow
    /// one, so its late answer still finds it.
    #[test]
    fn crowding_keeps_slow_candidates() {
        let mut l = Lookup::new(NodeId([0; 20]), 0);
        let far = NodeInfo {
            id: NodeId([0xff; 20]),
            addr: SocketAddr::from(([10, 3, 0, 1], 1)),
        };
        l.add(far);
        let q = l.next();
        assert!(l.soft_expire(&q[0].id));
        for b in 0..=255u8 {
            let mut id = [b; 20];
            id[0] = 0;
            l.add(NodeInfo {
                id: NodeId(id),
                addr: SocketAddr::from(([10, 4, 0, b], 1)),
            });
        }
        assert!(l.candidates.len() <= CAP + 1);
        assert!(l.on_response(&far.id, FROM, std::iter::empty(), &[]));
        assert_eq!(l.slow(), 0);
    }

    #[derive(Debug, Clone)]
    enum Op {
        Add(u8),
        Next(usize),
        Soft(usize),
        Answer(usize, Vec<u8>),
        Fail(usize),
        Retry(usize),
    }

    fn op() -> impl proptest::strategy::Strategy<Value = Op> {
        use proptest::prelude::*;
        prop_oneof![
            any::<u8>().prop_map(Op::Add),
            (0usize..4).prop_map(Op::Next),
            any::<usize>().prop_map(Op::Soft),
            (any::<usize>(), prop::collection::vec(any::<u8>(), 0..8))
                .prop_map(|(i, n)| Op::Answer(i, n)),
            any::<usize>().prop_map(Op::Fail),
            any::<usize>().prop_map(Op::Retry),
        ]
    }

    proptest::proptest! {
        /// CR-SOFT-TIMEOUT: under any sequence of adds, sends, soft
        /// expiries, answers (repeated ones included), failures and
        /// retries, the counters match the states, at most ALPHA queries
        /// are out (slow ones included: they keep their lanes), the list
        /// stays bounded, and every id settles at most once per send.
        #[test]
        fn counters_match_states_under_any_sequence(ops in proptest::collection::vec(op(), 1..200)) {
            let mut l = Lookup::new(NodeId([0; 20]), 0);
            let mut sent: Vec<NodeId> = Vec::new();
            for op in ops {
                match op {
                    Op::Add(b) => l.add(spread(b)),
                    Op::Next(n) => sent.extend(l.next_limit(n).iter().map(|i| i.id)),
                    Op::Soft(i) if !sent.is_empty() => {
                        l.soft_expire(&sent[i % sent.len()]);
                    }
                    Op::Answer(i, nodes) if !sent.is_empty() => {
                        let id = sent[i % sent.len()];
                        let was_out = l.candidates.iter().any(|c| {
                            c.info.id == id && matches!(c.state, State::InFlight | State::Slow)
                        });
                        let ours = l.on_response(&id, FROM, nodes.into_iter().map(spread), &[]);
                        proptest::prop_assert_eq!(ours, was_out);
                    }
                    Op::Fail(i) if !sent.is_empty() => l.on_failure(&sent[i % sent.len()]),
                    Op::Retry(i) if !sent.is_empty() => l.retry_later(&sent[i % sent.len()]),
                    _ => {}
                }
                let count = |s: State| l.candidates.iter().filter(|c| c.state == s).count();
                proptest::prop_assert_eq!(l.in_flight, count(State::InFlight) + count(State::Slow));
                proptest::prop_assert_eq!(l.slow, count(State::Slow));
                proptest::prop_assert!(l.in_flight <= ALPHA);
                proptest::prop_assert!(l.candidates.len() <= CAP + ALPHA);
            }
        }
    }

    /// A node from small pools, so prefixes collide often: a few public
    /// IPv4 addresses, a few IPv6 /64s, v4-mapped forms of the same IPv4
    /// addresses, and private (exempt) ones; many ports on each. Its id
    /// is valid BEP 42 for its address when `valid`.
    fn pooled(kind: u8, host: u8, port: u16, valid: bool, salt: u8) -> NodeInfo {
        use rand::SeedableRng;
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
        let v4 = Ipv4Addr::new(9, 9, 0, host % 4);
        let ip: IpAddr = match kind % 4 {
            0 => v4.into(),
            1 => v4.to_ipv6_mapped().into(),
            2 => Ipv6Addr::new(0x2001, 0xdb8, 0, u16::from(host % 3), 0, 0, 0, port).into(),
            _ => Ipv4Addr::new(10, 0, 0, host % 4).into(),
        };
        let mut rng = rand::rngs::StdRng::seed_from_u64(u64::from(port) << 8 | u64::from(salt));
        let mut id = secure_id::generate(&ip.to_canonical(), salt, &mut rng);
        if !valid {
            id.0[1] ^= 0x01;
        }
        NodeInfo {
            id,
            addr: SocketAddr::new(ip, port),
        }
    }

    proptest::proptest! {
        /// Whatever is added and whichever fail, no two live candidates
        /// share a network prefix (an IPv4 address, an IPv6 /64, a
        /// v4-mapped address counted as its IPv4 one), exempt addresses
        /// are unlimited, and a failed candidate's prefix can be taken
        /// again.
        #[test]
        fn one_live_candidate_per_network_prefix(
            adds in proptest::collection::vec(
                (proptest::prelude::any::<u8>(), proptest::prelude::any::<u8>(), 1u16..40, proptest::prelude::any::<bool>(), proptest::prelude::any::<u8>(), proptest::prelude::any::<bool>()), 1..150),
        ) {
            use proptest::prop_assert;
            let mut l = Lookup::new(NodeId([0x42; 20]), 0);
            for (kind, host, port, valid, salt, fail) in adds {
                let node = pooled(kind, host, port, valid, salt);
                let open = prefix_key(node.addr.ip()).is_none_or(|k| {
                    !l.candidates.iter().any(|c| {
                        c.state != State::Failed && prefix_key(c.info.addr.ip()) == Some(k)
                    })
                });
                let known = l.candidates.iter().any(|c| c.info.id == node.id);
                let room = l.candidates.len() < CAP;
                l.add(node);
                if open && !known && room {
                    prop_assert!(
                        l.candidates.iter().any(|c| c.info.id == node.id),
                        "a free prefix takes the node"
                    );
                }
                if fail {
                    for n in l.next_limit(ALPHA) {
                        l.on_failure(&n.id);
                    }
                }
                let mut keys = std::collections::HashSet::new();
                for c in l.candidates.iter().filter(|c| c.state != State::Failed) {
                    if let Some(k) = prefix_key(c.info.addr.ip()) {
                        prop_assert!(keys.insert(k), "two live candidates share {k}");
                    }
                }
            }
        }

        /// Among the K closest live candidates, a fresh valid BEP 42 id is
        /// always asked before a fresh invalid one, and nothing outside
        /// that window is asked.
        #[test]
        fn valid_ids_are_asked_first_within_the_closest(
            adds in proptest::collection::vec(
                (proptest::prelude::any::<u8>(), proptest::prelude::any::<u8>(), 1u16..400, proptest::prelude::any::<bool>(), proptest::prelude::any::<u8>()), 1..80),
            rounds in proptest::collection::vec((0usize..4, proptest::prelude::any::<bool>()), 1..20),
        ) {
            use proptest::prop_assert;
            let mut l = Lookup::new(NodeId([0x42; 20]), 0);
            for (kind, host, port, valid, salt) in adds {
                l.add(pooled(kind, host, port, valid, salt));
            }
            for (limit, answer) in rounds {
                let mut counts = Lookup::slot_filter(l.scrape);
                let window: Vec<(NodeId, bool)> = l
                    .candidates
                    .iter()
                    .filter(|c| counts(c))
                    .take(K)
                    .filter(|c| c.state == State::Fresh)
                    .map(|c| (c.info.id, c.preferred()))
                    .collect();
                let asked = l.next_limit(limit);
                for n in &asked {
                    prop_assert!(window.iter().any(|(id, _)| *id == n.id), "asked outside the window");
                }
                if asked.iter().any(|n| !secure_id::prefers(&n.id, &n.addr.ip())) {
                    for (id, valid) in &window {
                        if *valid {
                            prop_assert!(asked.iter().any(|n| n.id == *id), "an invalid id went first");
                        }
                    }
                }
                for n in asked {
                    if answer {
                        l.on_response(&n.id, FROM, std::iter::empty(), &[]);
                    } else {
                        l.on_failure(&n.id);
                    }
                }
            }
        }
    }

    #[test]
    fn queries_closest_first_with_bounded_parallelism() {
        let mut l = Lookup::new(NodeId([0; 20]), 0);
        for b in [9, 3, 7, 1, 5] {
            l.add(n(b));
        }
        let first: Vec<u8> = l.next().iter().map(|i| i.id.0[0]).collect();
        assert_eq!(first, [1, 3, 5]);
        assert!(l.next().is_empty(), "alpha in flight");
        l.on_response(&NodeId([1; 20]), FROM, [n(2)].into_iter(), &[]);
        let second: Vec<u8> = l.next().iter().map(|i| i.id.0[0]).collect();
        assert_eq!(second, [2], "newly learned closer node goes first");
    }

    #[test]
    fn finishes_when_k_closest_answered_and_skips_failures() {
        let mut l = Lookup::new(NodeId([0; 20]), 0);
        for b in 1..=12 {
            l.add(n(b));
        }
        while !l.is_done() {
            let batch = l.next();
            assert!(!batch.is_empty(), "stuck lookup");
            for q in batch {
                if q.id.0[0] == 2 {
                    l.on_failure(&q.id);
                } else {
                    l.on_response(&q.id, FROM, std::iter::empty(), &[]);
                }
            }
        }
        let closest: Vec<u8> = l.closest().map(|i| i.id.0[0]).collect();
        assert_eq!(closest, [1, 3, 4, 5, 6, 7, 8, 9]);
    }

    #[test]
    fn duplicates_and_cap() {
        let mut l = Lookup::new(NodeId([0; 20]), 0);
        for _ in 0..3 {
            l.add(n(4));
        }
        assert_eq!(l.candidates.len(), 1);
        for b in 0..=255u8 {
            let mut id = [b; 20];
            id[19] = 0xee;
            l.add(NodeInfo {
                id: NodeId(id),
                addr: SocketAddr::from(([10, 1, 0, b], 1)),
            });
        }
        assert_eq!(l.candidates.len(), CAP);
        assert!(
            l.candidates
                .windows(2)
                .all(|w| w[0].distance <= w[1].distance)
        );
    }

    #[test]
    fn collects_peers() {
        let mut l = Lookup::new(NodeId([0; 20]), 0);
        l.add(n(1));
        l.next();
        let peer = SocketAddr::from(([1, 2, 3, 4], 5));
        l.on_response(&NodeId([1; 20]), FROM, std::iter::empty(), &[peer, peer]);
        assert_eq!(l.peers.len(), 1);
        assert!(l.is_done());
    }

    /// One filter per IP in `ips`, as a node storing those peers sends.
    fn bloom(ips: &[u8]) -> [u8; 256] {
        let mut b = Bloom::default();
        for i in ips {
            b.insert(std::net::IpAddr::from([10, 9, 0, *i]));
        }
        b.0
    }

    #[test]
    fn merges_filters_of_the_k_closest_responders_that_sent_one() {
        let mut l = Lookup::new(NodeId([0; 20]), 0);
        l.scrape = true;
        for b in 1..=12 {
            l.add(n(b));
        }
        while !l.is_done() {
            for q in l.next() {
                let b = q.id.0[0];
                match b {
                    // No BEP 33 support: doesn't take one of the K slots.
                    1 | 2 => {}
                    // Nodes 3..=10 are the K closest with filters; each
                    // knows seed `b` and the shared leecher 200.
                    3..=10 => l.record_blooms(&q.id, Some(&bloom(&[b])), Some(&bloom(&[200]))),
                    // Farther than the K: its peers must not count.
                    _ => l.record_blooms(&q.id, Some(&bloom(&[100, 101])), None),
                }
                l.on_response(&q.id, FROM, std::iter::empty(), &[]);
            }
        }
        let (seeds, peers, n) = l.scrape_blooms();
        assert_eq!(n, K as u8);
        assert_eq!(seeds.count(), 8);
        assert_eq!(peers.count(), 1, "the same leecher counts once");
    }

    #[test]
    fn throttled_candidates_wait_instead_of_failing() {
        let mut l = Lookup::new(NodeId([0; 20]), 0);
        l.add(n(1));
        let q = l.next();
        l.retry_later(&q[0].id);
        assert!(!l.is_done(), "still has a fresh close node");
        assert_eq!(l.next(), q, "asked again on the next drive");
        l.on_response(&q[0].id, FROM, std::iter::empty(), &[]);
        assert!(l.is_done());
    }

    /// A public node in its own /24 (`203.0.<b>.1`).
    fn public(b: u8) -> NodeInfo {
        NodeInfo {
            id: NodeId([b; 20]),
            addr: SocketAddr::from(([203, 0, b, 1], 1)),
        }
    }

    /// A public responder at `198.51.100.<host>`: one source for any host.
    fn responder(host: u8) -> SocketAddr {
        SocketAddr::from(([198, 51, 100, host], 1))
    }

    #[test]
    fn a_reply_adds_at_most_k_nodes() {
        let mut l = Lookup::new(NodeId([0; 20]), 0);
        let listed = (1..=3 * K as u8).map(public);
        l.on_response(&NodeId([0xF0; 20]), responder(1), listed, &[]);
        assert_eq!(l.candidates.len(), K);
    }

    #[test]
    fn one_source_holds_a_bounded_share_of_candidates() {
        let mut l = Lookup::new(NodeId([0; 20]), 0);
        let honest = NodeInfo {
            id: NodeId([0x80; 20]),
            addr: SocketAddr::from(([192, 0, 2, 7], 1)),
        };
        l.add(honest);
        // Two hosts of one source list K nodes each.
        l.absorb(responder(1), (1..=K as u8).map(public), &[]);
        l.absorb(responder(2), (K as u8 + 1..=2 * K as u8).map(public), &[]);
        let listed_by = |c: &&Candidate| c.info.addr.ip().to_string().starts_with("203.0.");
        let from_source = l.candidates.iter().filter(listed_by).count();
        assert_eq!(from_source, K, "one source's share of the candidates");
        // A node another source lists still joins.
        let other = SocketAddr::from(([192, 0, 2, 1], 1));
        let listed = NodeInfo {
            id: NodeId([0x40; 20]),
            addr: SocketAddr::from(([192, 0, 2, 40], 1)),
        };
        l.absorb(other, std::iter::once(listed), &[]);
        assert!(l.candidates.iter().any(|c| c.info.id == NodeId([0x40; 20])));
        // The lookup ends with the closest answering candidates.
        while !l.is_done() {
            let next = l.next();
            assert!(!next.is_empty(), "no candidate to ask before the end");
            for c in next {
                if c.addr.ip().to_string().starts_with("203.0.") {
                    l.on_failure(&c.id);
                } else {
                    l.on_response(&c.id, other, std::iter::empty(), &[]);
                }
            }
        }
        let closest: Vec<_> = l.closest().map(|n| n.id).collect();
        assert!(closest.contains(&honest.id), "{closest:?}");
        assert!(closest.contains(&NodeId([0x40; 20])), "{closest:?}");
        // A failed candidate gives its source's place up.
        l.absorb(responder(3), std::iter::once(public(0xF0)), &[]);
        assert!(l.candidates.iter().any(|c| c.info.id == NodeId([0xF0; 20])));
    }

    #[test]
    fn one_source_lists_a_bounded_number_of_candidates_over_a_lookup() {
        let mut l = Lookup::new(NodeId([0; 20]), 0);
        let mut queried = 0;
        // Hosts of one source answer round after round; what they list
        // doesn't answer.
        for round in 0..6u8 {
            let listed = (1..=K as u8).map(|b| public(round * K as u8 + b));
            l.absorb(responder(round + 1), listed, &[]);
            loop {
                let next = l.next();
                if next.is_empty() {
                    break;
                }
                for c in next {
                    queried += 1;
                    l.on_failure(&c.id);
                }
            }
        }
        assert!(queried <= 2 * K, "{queried} from one source");
    }

    #[test]
    fn an_exempt_senders_reply_adds_at_most_k_nodes() {
        let mut l = Lookup::new(NodeId([0; 20]), 0);
        l.absorb(FROM, (1..=3 * K as u8).map(spread), &[]);
        assert_eq!(l.candidates.len(), K);
    }

    #[test]
    fn exempt_sources_are_not_capped() {
        let mut l = Lookup::new(NodeId([0; 20]), 0);
        l.absorb(FROM, (1..=K as u8).map(spread), &[]);
        l.absorb(FROM, (K as u8 + 1..=2 * K as u8).map(spread), &[]);
        assert_eq!(l.candidates.len(), 2 * K);
    }
}
