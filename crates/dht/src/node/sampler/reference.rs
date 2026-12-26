//! The sampler as it was before its tables were packed: standard maps for
//! the records and counts, ordered sets for the ends. The property tests
//! hold the packed one to it, operation by operation.

use std::collections::{BTreeSet, HashMap as Map, HashSet as Set, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use tokio::time::Instant;

use super::super::CoolingReason;
use super::super::limits::{Network, allocation, network};
use super::{
    FIRST_FAILURE_BACKOFF, MAX_FRONTIER, MAX_INTERVAL, MAX_KNOWN, MAX_PER_IP, MAX_PER_V4_NETWORK,
    MAX_PER_V6_ALLOCATION, MAX_PER_V6_NETWORK, MAX_SCALE, MIN_INTERVAL, PROOF_TOKEN,
    RECLAIM_PER_TICK, RESTORED, SPILL_TRIES, StreakEvent, UNSUPPORTED_BACKOFF, forget_of, spill,
};
use crate::compact::NodeInfo;

#[derive(Debug, Clone, Copy)]
enum State {
    /// `streak`: the node's last sample failed and escalation is on, so a
    /// failure of this one cools for the full backoff; it holds the
    /// streak's `forget`, which an abort restores.
    InFlight { token: u64, streak: Option<Instant> },
    /// `struck`: a first failure's short cooldown (escalation on); when it
    /// ends the record becomes [`State::Struck`] instead of leaving. It's in
    /// `short` and `struck`, not `expiry`.
    Cooling {
        until: Instant,
        token: u64,
        struck: bool,
        /// Why it cools (`dht_sample_cooling_reason`).
        reason: CoolingReason,
    },
    /// A first failure's short cooldown ended: the node may be sampled, and
    /// the streak is remembered until `forget`, the failure plus the full
    /// backoff, when the switch-off cooldown would have ended (escalation
    /// on only). Not a restriction, so the snapshot doesn't list it; it
    /// holds its table place and shares until `forget`, as that cooldown
    /// would have, and a full split table moves it to the spill filter as a
    /// cooldown to `forget`.
    Struck { forget: Instant, token: u64 },
}

#[derive(Debug)]
pub(crate) struct Sampler {
    states: Map<SocketAddr, State>,
    expiry: BTreeSet<(Instant, u64, SocketAddr)>,
    frontier: VecDeque<NodeInfo>,
    /// Candidates that hold a table record, escalation on only
    /// (X-escalate-full-table): a streak whose short cooldown ended, or a
    /// cooldown not yet pruned. Each one's sample replaces its own record,
    /// so it needs no free place: [`Sampler::next`] hands these out first,
    /// a full table included. At most [`MAX_FRONTIER`], apart from the
    /// frontier's own bound. Always empty with the switch off.
    held: VecDeque<NodeInfo>,
    /// Every queued address, in `frontier` or `held`.
    queued: Set<SocketAddr>,
    /// How many addresses each IP and each block holds, queued or in
    /// `states` (an address in both counts once).
    per_ip: Map<IpAddr, u32>,
    per_network: Map<Network, u32>,
    /// IPv6 /48s ([`allocation`]).
    per_allocation: Map<Network, u32>,
    capacity: usize,
    next_proof: u64,
    /// Restored records still cooling, and the running totals of
    /// candidates they turned away and of those that expired unsampled.
    restored_live: usize,
    restored_refused: u64,
    restored_honoured: u64,
    /// `dht.sampler_cooldown_split`.
    split: bool,
    /// `dht.sample_backoff_escalate`.
    escalate: bool,
    /// Streaks (escalation on only): `short` holds each first failure's
    /// short cooldown by its end; `struck` holds every streak, cooling or
    /// [`State::Struck`], by its `forget`. A plain cooldown is in `expiry`
    /// alone.
    short: BTreeSet<(Instant, u64, SocketAddr)>,
    struck: BTreeSet<(Instant, u64, SocketAddr)>,
    /// Cooldowns moved out of a full table: made at the first move, so
    /// `None` until then and always with the switch off.
    spill: Option<spill::Spill>,
    /// Time the sampler couldn't admit while sampling was allowed, and
    /// when that was last checked ([`Sampler::full_time`]).
    full: Duration,
    full_checked: Option<Instant>,
    /// Cooling records by [`CoolingReason`], kept by [`Sampler::put`] and
    /// [`Sampler::take`], the only ways `states` changes.
    cooling_by: [usize; CoolingReason::ALL.len()],
    /// Streak events since start, by [`StreakEvent`] (monitoring only).
    streak_events: [u64; StreakEvent::ALL.len()],
}

impl Default for Sampler {
    fn default() -> Self {
        Self::new(false)
    }
}

impl Sampler {
    /// `split` is `dht.sampler_cooldown_split`; off is today's sampler.
    pub fn new(split: bool) -> Self {
        Self {
            states: Map::default(),
            expiry: BTreeSet::new(),
            frontier: VecDeque::new(),
            held: VecDeque::new(),
            queued: Set::default(),
            per_ip: Map::default(),
            per_network: Map::default(),
            per_allocation: Map::default(),
            capacity: MAX_KNOWN,
            next_proof: 0,
            restored_live: 0,
            restored_refused: 0,
            restored_honoured: 0,
            split,
            escalate: false,
            short: BTreeSet::new(),
            struck: BTreeSet::new(),
            spill: None,
            full: Duration::ZERO,
            full_checked: None,
            cooling_by: [0; CoolingReason::ALL.len()],
            streak_events: [0; StreakEvent::ALL.len()],
        }
    }

    /// `escalate` is `dht.sample_backoff_escalate`; off is today's
    /// sampler, which never makes a [`State::Struck`] record.
    pub fn with_escalation(self, escalate: bool) -> Self {
        Self { escalate, ..self }
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity,
            ..Self::default()
        }
    }

    /// The split sampler with a small table, for tests.
    pub fn split_with_capacity(capacity: usize) -> Self {
        Self {
            capacity,
            ..Self::new(true)
        }
    }

    /// The sampler with its spill filter made now, under `keys`, so a test
    /// can pin where each address lands in it (the filter otherwise draws
    /// random keys at its first move).
    pub fn with_spill_keys(self, keys: [u64; 2], base: Instant) -> Self {
        Self {
            spill: Some(spill::Spill::with_keys(base, keys)),
            ..self
        }
    }

    /// Whether the table lets `addr` be sampled now.
    fn table_eligible(&self, addr: &SocketAddr, now: Instant) -> bool {
        match self.states.get(addr) {
            None => true,
            Some(State::Cooling { until, .. }) => *until <= now,
            Some(State::Struck { .. }) => true,
            Some(State::InFlight { .. }) => false,
        }
    }

    /// Whether the spill filter may hold a live cooldown for `addr`.
    fn spilled(&self, addr: &SocketAddr, now: Instant) -> bool {
        self.spill.as_ref().is_some_and(|s| s.contains(addr, now))
    }

    fn eligible(&self, addr: &SocketAddr, now: Instant) -> bool {
        self.table_eligible(addr, now) && !self.spilled(addr, now)
    }

    /// Frees table places until one is free, by moving the cooldowns that
    /// end soonest into the spill filter (switch on only). False when the
    /// table is still full: the switch is off, nothing is cooling, or the
    /// filter is at its bound. A moved cooldown is never shortened: the
    /// filter keeps it to the end of its minute. With escalation on, a
    /// streak moves as the cooldown it stands in for: to its `forget`, the
    /// end its switch-off cooldown would have had, in that order among the
    /// others. That lengthens a short first cooldown back to the switch-off
    /// one (never shorter), and the streak itself is forgotten.
    fn make_room(&mut self, now: Instant) -> bool {
        while self.states.len() >= self.capacity {
            if !self.split {
                return false;
            }
            // The soonest of each index, merged by the end each would be
            // moved with.
            let mut tries: Vec<(Instant, u64, SocketAddr)> = self
                .expiry
                .iter()
                .take(SPILL_TRIES)
                .chain(self.struck.iter().take(SPILL_TRIES))
                .copied()
                .collect();
            tries.sort_unstable();
            // The filter's clock starts at its first move.
            let spill = self.spill.get_or_insert_with(|| spill::Spill::new(now));
            // The fallback's line is hard (X-split-spill-horizon): at
            // [`spill::FALLBACK`] live cooldowns nothing more moves out, so
            // one tick's budget can't carry the filter past it. The
            // cooldown stays in the table, never shortened.
            if !spill.has_room() {
                return false;
            }
            // The soonest that fits: a refusal (both its groups full) is
            // rare, so a few tries find room if there is any.
            let Some(&(end, token, addr)) = tries
                .iter()
                .take(SPILL_TRIES)
                .find(|(end, _, addr)| spill.insert(addr, *end, now))
            else {
                return false;
            };
            if self.struck.remove(&(end, token, addr)) {
                if let Some(State::Cooling { until, .. }) = self.states.get(&addr) {
                    self.short.remove(&(*until, token, addr));
                }
                self.take(&addr);
                self.recount(&addr, true);
                self.count_streak(StreakEvent::Spilled);
                continue;
            }
            self.expiry.remove(&(end, token, addr));
            if matches!(self.states.get(&addr), Some(State::Cooling { token: t, .. }) if *t == token)
            {
                self.take(&addr);
                self.recount(&addr, true);
                // A restored record that moves is honoured: the filter
                // keeps it to its end at least (monitoring, P5).
                self.retire(token);
            }
        }
        true
    }

    /// Removes a record's index entries (not the record): `expiry` for a
    /// plain cooldown, `short` and `struck` for a streak. Returns whether
    /// it was a streak.
    fn unindex(&mut self, addr: SocketAddr, state: State) -> bool {
        match state {
            State::Cooling {
                until,
                token,
                struck: true,
                ..
            } => {
                self.short.remove(&(until, token, addr));
                self.struck.remove(&(forget_of(until), token, addr));
                true
            }
            State::Cooling { until, token, .. } => {
                self.expiry.remove(&(until, token, addr));
                false
            }
            State::Struck { forget, token } => {
                self.struck.remove(&(forget, token, addr));
                true
            }
            State::InFlight { streak, .. } => streak.is_some(),
        }
    }

    /// A record's streak end (`forget`), if it has one.
    fn streak_of(state: State) -> Option<Instant> {
        match state {
            State::Cooling {
                until,
                struck: true,
                ..
            } => Some(forget_of(until)),
            State::Struck { forget, .. } => Some(forget),
            State::InFlight { streak, .. } => streak,
            State::Cooling { .. } => None,
        }
    }

    fn tracked(&self, addr: &SocketAddr) -> bool {
        self.queued.contains(addr) || self.states.contains_key(addr)
    }

    /// Whether a new address fits its IP's and its block's shares.
    /// Loopback is never a remote node (the public policy refuses it), so
    /// it has no share: a local test network runs many nodes on it.
    fn has_room(&self, addr: &SocketAddr, now: Instant) -> bool {
        let ip = addr.ip().to_canonical();
        if ip.is_loopback() {
            return true;
        }
        let net_cap = if ip.is_ipv4() {
            MAX_PER_V4_NETWORK
        } else {
            MAX_PER_V6_NETWORK
        };
        // With the split on, moved cooldowns still hold their shares.
        let (si, sn, sa) = self
            .spill
            .as_ref()
            .map_or((0, 0, 0), |s| s.shares(addr, now));
        count(&self.per_ip, ip) + si < MAX_PER_IP
            && count(&self.per_network, network(ip)) + sn < net_cap
            && allocation(ip)
                .is_none_or(|a| count(&self.per_allocation, a) + sa < MAX_PER_V6_ALLOCATION)
    }

    /// The counts per IP, per block and per IPv6 /48, as the packed tables
    /// key them.
    pub(super) fn shares(&self) -> super::compare_tests::Shares {
        use super::table::{block_key, ip_key};
        let blocks = |m: &Map<Network, u32>| m.iter().map(|(&k, &n)| (block_key(k), n)).collect();
        (
            self.per_ip.iter().map(|(&k, &n)| (ip_key(k), n)).collect(),
            blocks(&self.per_network),
            blocks(&self.per_allocation),
        )
    }

    /// Updates the shares after `addr` was (`was`) or wasn't tracked
    /// before a change.
    fn recount(&mut self, addr: &SocketAddr, was: bool) {
        let now = self.tracked(addr);
        if was == now {
            return;
        }
        let ip = addr.ip().to_canonical();
        let net = network(ip);
        let alloc = allocation(ip);
        if now {
            *self.per_ip.entry(ip).or_default() += 1;
            *self.per_network.entry(net).or_default() += 1;
            if let Some(a) = alloc {
                *self.per_allocation.entry(a).or_default() += 1;
            }
        } else {
            decrement(&mut self.per_ip, ip);
            decrement(&mut self.per_network, net);
            if let Some(a) = alloc {
                decrement(&mut self.per_allocation, a);
            }
        }
    }

    /// Queues `node` on the frontier if it's eligible, not already queued,
    /// and a new address fits its IP's and block's shares. With escalation
    /// on, a node that holds a table record goes to the held queue instead,
    /// under that queue's own bound (when it's full, the node is refused
    /// even if the frontier has room). True when it was queued (CR-1b counts
    /// these as new).
    pub fn offer(&mut self, mut node: NodeInfo, now: Instant) -> bool {
        node.addr = lodestar_network_policy::normalize(node.addr);
        if matches!(self.states.get(&node.addr), Some(State::Cooling { until, token, .. })
            if *until > now && token & (PROOF_TOKEN | RESTORED) == PROOF_TOKEN | RESTORED)
        {
            self.restored_refused += 1;
        }
        let was = self.tracked(&node.addr);
        // X-escalate-full-table: with escalation on, a node that holds a
        // record waits apart, so neither a full frontier nor a full table
        // holds it up. It's already tracked, so its shares don't change.
        if self.escalate && self.states.contains_key(&node.addr) {
            if self.held.len() < MAX_FRONTIER
                && !self.queued.contains(&node.addr)
                && self.table_eligible(&node.addr, now)
                && !self.spilled(&node.addr, now)
            {
                self.queued.insert(node.addr);
                self.held.push_back(node);
                return true;
            }
            return false;
        }
        if self.frontier.len() < MAX_FRONTIER
            && !self.queued.contains(&node.addr)
            && self.table_eligible(&node.addr, now)
            && (was || self.has_room(&node.addr, now))
            && !self.spilled(&node.addr, now)
        {
            self.queued.insert(node.addr);
            self.frontier.push_back(node);
            self.recount(&node.addr, was);
            return true;
        }
        false
    }

    pub fn next(&mut self, now: Instant) -> Option<NodeInfo> {
        // A node that holds a record goes first, full table or not: its
        // sample replaces that record (`reserve`), so it needs no place.
        if let Some(n) = self.next_held(now) {
            return Some(n);
        }
        // Saturation leaves candidates queued. A later maintenance tick
        // reclaims capacity; callers never spin looking for a free slot.
        // With the split on, a full table first moves cooldowns out.
        if self.states.len() >= self.capacity && (self.frontier.is_empty() || !self.make_room(now))
        {
            return None;
        }
        while let Some(n) = self.frontier.pop_front() {
            self.queued.remove(&n.addr);
            self.recount(&n.addr, true);
            if self.eligible(&n.addr, now) {
                return Some(n);
            }
        }
        None
    }

    /// The first held candidate that still holds a record and may be
    /// sampled (X-escalate-full-table). One whose record left while it
    /// waited (its streak ended, or it moved to the spill filter) is a
    /// newcomer again: it's offered as one, to the frontier. One that may
    /// not be sampled is dropped, as the frontier drops one.
    fn next_held(&mut self, now: Instant) -> Option<NodeInfo> {
        while let Some(n) = self.held.pop_front() {
            self.queued.remove(&n.addr);
            if self.states.contains_key(&n.addr) {
                // Still tracked by its record: its shares don't change.
                if self.eligible(&n.addr, now) {
                    return Some(n);
                }
                continue;
            }
            self.recount(&n.addr, true);
            self.offer(n, now);
        }
        None
    }

    pub fn reserve(&mut self, addr: SocketAddr, token: u64, now: Instant) -> bool {
        if !self.eligible(&addr, now) {
            return false;
        }
        let was = self.tracked(&addr);
        // The streak carries into the sample, so its failure escalates.
        let streak = match self.take(&addr) {
            Some(state @ State::Cooling { token, .. }) => {
                self.unindex(addr, state);
                self.retire(token);
                Self::streak_of(state)
            }
            Some(state) => {
                self.unindex(addr, state);
                Self::streak_of(state)
            }
            None => None,
        }
        // A streak that has ended but wasn't pruned yet (an abort can bring
        // one back after its `forget`) is no streak.
        .filter(|forget| {
            let live = *forget > now;
            if !live {
                self.count_streak(StreakEvent::Expired);
            }
            live
        });
        if self.states.len() >= self.capacity {
            self.make_room(now);
        }
        if self.states.len() >= self.capacity || !(was || self.has_room(&addr, now)) {
            if streak.is_some() {
                self.count_streak(StreakEvent::Dropped);
            }
            self.recount(&addr, was);
            return false;
        }
        self.put(addr, State::InFlight { token, streak });
        self.recount(&addr, was);
        true
    }

    /// A reserved sample wasn't sent: the record goes, as with the switch
    /// off, except that a streak it carried stays (it's no restriction),
    /// so a failed send can't reset one.
    pub fn abort(&mut self, addr: SocketAddr, token: u64) -> bool {
        let Some(State::InFlight { token: t, streak }) = self.states.get(&addr).copied() else {
            return false;
        };
        if t != token {
            return false;
        }
        if let Some(forget) = streak {
            self.put(addr, State::Struck { forget, token });
            self.struck.insert((forget, token, addr));
        } else {
            self.take(&addr);
            self.recount(&addr, true);
        }
        true
    }

    /// [`complete_scaled`](Self::complete_scaled) at scale 1. The actor
    /// always names the scale; tests use this.
    pub fn complete(&mut self, addr: SocketAddr, token: u64, wait: Duration, now: Instant) -> bool {
        self.complete_scaled(addr, token, wait, 1, now)
    }

    /// The node answered that it doesn't do BEP 51 (a reply without its
    /// fields, or a KRPC 204): [`UNSUPPORTED_BACKOFF`], as
    /// [`complete`](Self::complete) would give it, counted as
    /// [`CoolingReason::Unsupported`].
    pub fn complete_unsupported(&mut self, addr: SocketAddr, token: u64, now: Instant) -> bool {
        self.complete_as(
            addr,
            token,
            UNSUPPORTED_BACKOFF,
            1,
            CoolingReason::Unsupported,
            now,
        )
    }

    /// [`complete`](Self::complete), cooling `scale` times as long (WK-10e,
    /// plan Q9): the node's own interval is bounded first, then multiplied,
    /// so N same-IP members together sample it no faster than one install.
    /// `scale` is taken as `1..=MAX_SCALE`; the multiply saturates.
    pub fn complete_scaled(
        &mut self,
        addr: SocketAddr,
        token: u64,
        wait: Duration,
        scale: u8,
        now: Instant,
    ) -> bool {
        self.complete_as(addr, token, wait, scale, CoolingReason::Interval, now)
    }

    fn complete_as(
        &mut self,
        addr: SocketAddr,
        token: u64,
        wait: Duration,
        scale: u8,
        reason: CoolingReason,
        now: Instant,
    ) -> bool {
        // A sample's token is a wire transaction id, always below the
        // proof's bit (the actor never hands out one at or past it), which
        // is how a snapshot tells a sample's cooldown from a seal.
        debug_assert!(token & PROOF_TOKEN == 0, "a wire token below PROOF_TOKEN");
        let Some(State::InFlight { token: t, streak }) = self.states.get(&addr).copied() else {
            return false;
        };
        if t != token {
            return false;
        }
        if streak.is_some() {
            self.count_streak(StreakEvent::Answered);
        }
        let scale = scale.clamp(1, MAX_SCALE);
        let until = now
            + wait
                .clamp(MIN_INTERVAL, MAX_INTERVAL)
                .saturating_mul(u32::from(scale));
        // Any completion ends a streak: an answer resets it, and a full
        // backoff needs no memory after it.
        self.cool(addr, token, until, false, reason);
        true
    }

    /// A sample failed: it timed out, or the reply was an error. With
    /// escalation off it cools for `backoff`, as
    /// [`complete`](Self::complete) does. With escalation on, a node's
    /// first failure in a row cools for [`FIRST_FAILURE_BACKOFF`] (when
    /// `backoff` is longer) and starts a streak that lasts until the
    /// failure plus `backoff`, the end of the cooldown it replaces; a
    /// failure within the streak cools for `backoff` and ends it, as an
    /// answer does.
    ///
    /// This is a timeout ([`CoolingReason::Timeout`]);
    /// [`fail_reply`](Self::fail_reply) is the same for a reply.
    pub fn fail(&mut self, addr: SocketAddr, token: u64, backoff: Duration, now: Instant) -> bool {
        self.fail_as(addr, token, backoff, CoolingReason::Timeout, now)
    }

    /// [`fail`](Self::fail) for an error reply other than a 204
    /// ([`CoolingReason::Error`]).
    pub fn fail_reply(
        &mut self,
        addr: SocketAddr,
        token: u64,
        backoff: Duration,
        now: Instant,
    ) -> bool {
        self.fail_as(addr, token, backoff, CoolingReason::Error, now)
    }

    fn fail_as(
        &mut self,
        addr: SocketAddr,
        token: u64,
        backoff: Duration,
        cause: CoolingReason,
        now: Instant,
    ) -> bool {
        debug_assert!(token & PROOF_TOKEN == 0, "a wire token below PROOF_TOKEN");
        let Some(State::InFlight { token: t, streak }) = self.states.get(&addr).copied() else {
            return false;
        };
        if t != token {
            return false;
        }
        let struck = streak.is_some();
        let backoff = backoff.clamp(MIN_INTERVAL, MAX_INTERVAL);
        // A streak's end is derived from its short cooldown's, so only the
        // full backoff starts one (every caller passes it).
        if self.escalate && !struck && backoff == MAX_INTERVAL {
            self.count_streak(StreakEvent::Started);
            self.cool(
                addr,
                token,
                now + FIRST_FAILURE_BACKOFF,
                true,
                CoolingReason::FirstFailure,
            );
        } else {
            if struck {
                self.count_streak(StreakEvent::Escalated);
            }
            self.cool(addr, token, now + backoff, false, cause);
        }
        true
    }

    fn count_streak(&mut self, event: StreakEvent) {
        self.streak_events[event as usize] += 1;
    }

    fn cool(
        &mut self,
        addr: SocketAddr,
        token: u64,
        until: Instant,
        struck: bool,
        reason: CoolingReason,
    ) {
        self.put(
            addr,
            State::Cooling {
                until,
                token,
                struck,
                reason,
            },
        );
        if struck {
            self.short.insert((until, token, addr));
            self.struck.insert((forget_of(until), token, addr));
        } else {
            self.expiry.insert((until, token, addr));
        }
    }

    /// Sets `addr`'s record, keeping [`Sampler::cooling_by`] exact.
    fn put(&mut self, addr: SocketAddr, state: State) -> Option<State> {
        if let State::Cooling { reason, .. } = state {
            self.cooling_by[reason as usize] += 1;
        }
        let old = self.states.insert(addr, state);
        if let Some(old) = old {
            self.uncount(old);
        }
        old
    }

    /// Removes `addr`'s record, keeping [`Sampler::cooling_by`] exact.
    fn take(&mut self, addr: &SocketAddr) -> Option<State> {
        let old = self.states.remove(addr);
        if let Some(old) = old {
            self.uncount(old);
        }
        old
    }

    fn uncount(&mut self, old: State) {
        if let State::Cooling { reason, .. } = old {
            let n = &mut self.cooling_by[reason as usize];
            // Only `put` adds Cooling records, so this never runs dry.
            debug_assert!(*n > 0, "{reason:?} released more than counted");
            *n = n.saturating_sub(1);
        }
    }

    pub fn prune(&mut self, now: Instant) {
        if let Some(spill) = &mut self.spill {
            spill.sweep(now);
            // With the switch off, only restored cooldowns were ever in it
            // (X-split-resume-gate); once they've ended it's freed.
            if !self.split && spill.used() == 0 {
                self.spill = None;
            }
        }
        for _ in 0..RECLAIM_PER_TICK {
            let Some(&(until, token, addr)) = self.expiry.first() else {
                break;
            };
            if until > now {
                break;
            }
            self.expiry.pop_first();
            if matches!(self.states.get(&addr), Some(State::Cooling { token: t, .. }) if *t == token)
            {
                self.take(&addr);
                self.recount(&addr, true);
                self.retire(token);
            }
        }
        // A first failure's short cooldown ended: the node may be sampled,
        // and the streak stays until its `forget`.
        for _ in 0..RECLAIM_PER_TICK {
            let Some(&(until, token, addr)) = self.short.first() else {
                break;
            };
            if until > now {
                break;
            }
            self.short.pop_first();
            if matches!(self.states.get(&addr), Some(State::Cooling { token: t, struck: true, .. }) if *t == token)
            {
                let forget = forget_of(until);
                self.put(addr, State::Struck { forget, token });
            }
        }
        for _ in 0..RECLAIM_PER_TICK {
            let Some(&(forget, token, addr)) = self.struck.first() else {
                break;
            };
            if forget > now {
                break;
            }
            self.struck.pop_first();
            match self.states.get(&addr).copied() {
                Some(State::Struck { token: t, .. }) if t == token => {}
                // Its short cooldown ends before its `forget`, so this
                // needs `short` to lag by nearly the full backoff; if it
                // ever did, the record still leaves with both entries.
                Some(State::Cooling {
                    until,
                    token: t,
                    struck: true,
                    ..
                }) if t == token => {
                    self.short.remove(&(until, token, addr));
                }
                _ => continue,
            }
            self.take(&addr);
            self.recount(&addr, true);
            self.count_streak(StreakEvent::Expired);
        }
    }

    fn proof_token(&mut self, restored: bool) -> u64 {
        self.next_proof += 1;
        PROOF_TOKEN | if restored { RESTORED } else { 0 } | self.next_proof
    }

    /// An expired record left the table: count a restored one as honoured.
    fn retire(&mut self, token: u64) {
        if token & (PROOF_TOKEN | RESTORED) == PROOF_TOKEN | RESTORED {
            self.restored_live -= 1;
            self.restored_honoured += 1;
        }
    }

    /// Seeds a restriction restored by the restart proof (S2). It is never
    /// refused for capacity: dropping one would shorten it, and a snapshot
    /// holds at most the table's bound. An existing later record wins.
    /// Sampling is gated until seeding is done, so nothing is in flight.
    pub fn restore(&mut self, addr: SocketAddr, until: Instant) {
        let addr = lodestar_network_policy::normalize(addr);
        match self.states.get(&addr).copied() {
            // Can't happen (sampling waits for seeding), but if it did, the
            // restored restriction wins: the in-flight sample's completion
            // then fails its token check and can't shorten it.
            Some(State::InFlight { streak, .. }) => {
                debug_assert!(false, "a sample was in flight before seeding");
                if streak.is_some() {
                    self.count_streak(StreakEvent::Dropped);
                }
            }
            // Can't happen either (nothing was sampled yet); the
            // restriction replaces the streak.
            Some(state @ State::Struck { .. }) => {
                self.unindex(addr, state);
                self.count_streak(StreakEvent::Dropped);
            }
            Some(State::Cooling { until: u, .. }) if u >= until => return,
            Some(state @ State::Cooling { token, .. }) => {
                if self.unindex(addr, state) {
                    self.count_streak(StreakEvent::Dropped);
                }
                if token & (PROOF_TOKEN | RESTORED) == PROOF_TOKEN | RESTORED {
                    self.restored_live -= 1;
                }
            }
            None => {}
        }
        let was = self.tracked(&addr);
        let token = self.proof_token(true);
        self.cool(addr, token, until, false, CoolingReason::Restored);
        self.restored_live += 1;
        // Never refused for its shares, as for capacity; it still counts.
        self.recount(&addr, was);
    }

    /// S8: every sample still in flight becomes a cooldown ending at
    /// `until` under a fresh token, so a late reply or timeout for the old
    /// transaction fails `complete` and can't shorten it (P6).
    pub fn seal_in_flight(&mut self, until: Instant) {
        let flying: Vec<(SocketAddr, bool)> = self
            .states
            .iter()
            .filter_map(|(a, s)| match s {
                State::InFlight { streak, .. } => Some((*a, streak.is_some())),
                _ => None,
            })
            .collect();
        for (addr, streak) in flying {
            if streak {
                self.count_streak(StreakEvent::Sealed);
            }
            let token = self.proof_token(false);
            self.cool(addr, token, until, false, CoolingReason::Sealed);
        }
    }

    /// Every live cooldown, for the snapshot (S10). Call after
    /// [`Sampler::seal_in_flight`]: in-flight records aren't listed.
    ///
    /// A cooldown from a sample's answer (a wire token, below
    /// `PROOF_TOKEN`) is listed as at most `MAX_INTERVAL` from `now`,
    /// within the restart proof's horizon (WK-10e). Unscaled, it ends by
    /// then anyway; scaled (up to 48 h), only this member's extra share is
    /// cut, since the node's own interval (≤ `MAX_INTERVAL`) ran from a
    /// sample before `now`. The live cooldown keeps its full length, and a
    /// sealed or restored record (a proof token) keeps its own end.
    pub fn restrictions(&self, now: Instant) -> impl Iterator<Item = (SocketAddr, Instant)> + '_ {
        let bound = now + MAX_INTERVAL;
        self.states.iter().filter_map(move |(addr, s)| match s {
            State::Cooling { until, token, .. } if *until > now => {
                let until = if token & PROOF_TOKEN == 0 {
                    (*until).min(bound)
                } else {
                    *until
                };
                Some((*addr, until))
            }
            _ => None,
        })
    }

    /// Restored records still cooling, candidates they turned away, and
    /// those that expired unsampled. Monitoring only (P5).
    pub fn restored_counts(&self) -> (usize, u64, u64) {
        (
            self.restored_live,
            self.restored_refused,
            self.restored_honoured,
        )
    }

    /// Queued candidates: the frontier and the held ones.
    pub fn frontier_len(&self) -> usize {
        self.frontier.len() + self.held.len()
    }
    pub fn known(&self) -> usize {
        self.states.len()
    }
    pub fn cooling(&self) -> usize {
        self.expiry.len() + self.short.len()
    }
    pub fn inflight(&self) -> usize {
        self.known() - self.cooling() - self.struck()
    }
    /// Cooling records by [`CoolingReason`], in [`CoolingReason::ALL`]'s
    /// order: they sum to [`cooling`](Self::cooling). Spilled cooldowns and
    /// [`struck`](Self::struck) records aren't cooling records.
    pub fn cooling_by_reason(&self) -> [usize; CoolingReason::ALL.len()] {
        debug_assert_eq!(self.cooling_by.iter().sum::<usize>(), self.cooling());
        self.cooling_by
    }
    /// The cooling records by reason, counted from scratch, for the tests
    /// that check [`cooling_by_reason`](Self::cooling_by_reason).
    pub fn recount_cooling(&self) -> [usize; CoolingReason::ALL.len()] {
        let mut by = [0; CoolingReason::ALL.len()];
        for s in self.states.values() {
            if let State::Cooling { reason, .. } = s {
                by[*reason as usize] += 1;
            }
        }
        by
    }
    /// Streak events since start, in [`StreakEvent::ALL`]'s order
    /// (X-sampler-streak-metrics). Monitoring only.
    pub fn streak_events(&self) -> [u64; StreakEvent::ALL.len()] {
        self.streak_events
    }
    /// Records that hold a streak, counted from scratch: a first failure's
    /// short cooldown, a [`State::Struck`] record, or a sample in flight
    /// that carries one. For the tests that balance
    /// [`streak_events`](Self::streak_events).
    pub fn live_streaks(&self) -> usize {
        self.states
            .values()
            .filter(|s| Self::streak_of(**s).is_some())
            .count()
    }
    /// Remembered streaks whose short cooldown ended (escalation on only).
    pub fn struck(&self) -> usize {
        // Every short cooldown is also a streak (`cool`, `prune`).
        debug_assert!(self.short.len() <= self.struck.len());
        self.struck.len().saturating_sub(self.short.len())
    }
    /// Whether the sampler can't admit anyone: the table is full and,
    /// with the split on, no cooldown can move to the filter. With the
    /// split on, "likely room" is judged by the filter's live cooldowns
    /// (X-split-spill-horizon): past [`spill::FALLBACK`] it's full, and
    /// the actor sends no sample until a table place frees or enough
    /// spilled cooldowns end. Ended ones never count, swept or not. If all
    /// [`SPILL_TRIES`] inserts are refused below that line (very rare),
    /// `next` admits no one that tick without this saying so. A held
    /// candidate (escalation on) needs no free place, so while any waits
    /// the sampler isn't saturated. If every held one lost its record
    /// meanwhile, `next` offers them again as newcomers, and on a full
    /// table admits no one that call.
    pub fn saturated(&self) -> bool {
        self.held.is_empty()
            && self.known() >= self.capacity
            && !(self.split
                && !(self.expiry.is_empty() && self.struck.is_empty())
                && self.spill.as_ref().is_none_or(spill::Spill::has_room))
    }

    /// The running total of time spent [`saturated`](Self::saturated)
    /// while `sampling` (the actor would send samples). Each call adds the
    /// time since the last one if the sampler is saturated now.
    pub fn full_time(&mut self, now: Instant, sampling: bool) -> Duration {
        if let Some(last) = self.full_checked
            && sampling
            && self.saturated()
        {
            self.full += now.saturating_duration_since(last);
        }
        self.full_checked = Some(now);
        self.full
    }

    /// Live cooldowns in the spill filter as of the last [`prune`]
    /// (X-split-spill-horizon), for the gauge: ended ones don't count, swept
    /// or not, so the gauge reads what the fallback judges. 0 with no
    /// filter.
    ///
    /// [`prune`]: Self::prune
    pub fn spill_used(&self) -> usize {
        self.spill.as_ref().map_or(0, spill::Spill::live_count)
    }

    /// Spill slots in use and the filter's heap bytes (0, 0 with the
    /// switch off).
    pub fn spill_counts(&self) -> (usize, usize) {
        self.spill.as_ref().map_or((0, 0), spill::Spill::counts)
    }
}

/// A share's count; zero when the key holds nothing.
fn count<K: Ord + std::hash::Hash>(map: &Map<K, u32>, key: K) -> u32 {
    map.get(&key).copied().unwrap_or(0)
}

/// Lowers a share's count, dropping the key at zero so the maps hold only
/// live IPs and blocks.
fn decrement<K: Ord + std::hash::Hash>(map: &mut Map<K, u32>, key: K) {
    let Some(n) = map.get_mut(&key) else {
        debug_assert!(false, "a share released that was never counted");
        return;
    };
    *n -= 1;
    if *n == 0 {
        map.remove(&key);
    }
}
