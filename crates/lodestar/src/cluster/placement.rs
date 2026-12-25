//! The coordinator's placement (architecture §19.5; workers plan WK-5,
//! Q9): `lodestar_cluster::placement`'s planner, fed with the fleet the
//! cluster server sees, and its assignments sent to the workers.
//!
//! - **Membership.** A worker is a member while it's connected
//!   ([`Placement::sync`] diffs a `FleetSnapshot` against the planner). A
//!   draining one runs no DHT but keeps its politeness share, since it's
//!   still fetching. Joining, leaving, draining, a new address, a pin or a
//!   setting re-plans with a new revision, numbered from the clock.
//! - **Sending.** Each sync queues the current `Assign` to every member
//!   (56 bytes; a worker applies only a newer revision). That also covers a
//!   worker that reconnected between two syncs and was greeted with the
//!   server's empty `Assign`. A full queue is retried on the next sync.
//! - **Plugins.** [`runs_on_worker`] refuses every source plugin, whatever
//!   its `Distribution` (Q9). Only the built-in DHT, fetch and prepare run
//!   on workers, and an `Assignment` has no field to place anything else.
//! - **Single machine (§19.8).** With no worker joined nothing is planned
//!   or sent, and the coordinator's share is the full keyspace with one
//!   install's limits. Nothing here opens the cluster PKI.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use lodestar_cluster::assign::{Assignment, Intensity, ShardSpec};
use lodestar_cluster::cutoff;
use lodestar_cluster::placement::{DhtPin, Membership, Planner, Replan, Share, WorkerSettings};
use lodestar_cluster::proto::ToWorker;
use lodestar_cluster::{ClusterServer, FleetSnapshot, SendError, WorkerId, WorkerStatus};
use lodestar_dht::node::shard::Shard;
use lodestar_sources::Distribution;

use crate::logging::events;

/// Whether a source plugin may run on a remote worker. Never, in v1 (plan
/// Q9): `ShardedKeyspace` is the DHT's, and the DHT is built in, not a
/// plugin; `sharded(unit)`, singleton and account placement wait for v0.8
/// (build-plan P6). A new variant has to be decided here.
// The sources' placement (PL-3) asks it; its tests do today. WK-10, which
// wires placement into `serve`, removes this `allow`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn runs_on_worker(d: Distribution) -> bool {
    match d {
        Distribution::Everywhere
        | Distribution::ShardedKeyspace
        | Distribution::ShardedUnit
        | Distribution::Singleton
        | Distribution::Coordinator => false,
    }
}

/// The DHT config's shard for an assigned one: `None` for the full
/// keyspace, which the DHT treats as no shard (WK-4).
#[cfg_attr(not(test), allow(dead_code))]
pub fn dht_shard(spec: ShardSpec) -> Option<Shard> {
    if spec.is_full() {
        return None;
    }
    // `ShardSpec` checks what `Shard::new` checks, so this never fails.
    Shard::new(spec.prefixes(), spec.id_slots()).ok()
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn dht_intensity(i: Intensity) -> lodestar_dht::node::Intensity {
    match i {
        Intensity::Low => lodestar_dht::node::Intensity::Low,
        Intensity::Balanced => lodestar_dht::node::Intensity::Balanced,
        Intensity::Aggressive => lodestar_dht::node::Intensity::Aggressive,
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX / 2))
}

#[derive(Debug)]
struct State {
    members: Membership,
    /// Rate limit for `workers.join_refused`.
    warned: Refusals,
}

/// How often one worker's refused join is logged at most.
const REFUSED_EVERY: Duration = Duration::from_secs(600);
/// Refused joins logged across the fleet per minute at most.
const REFUSED_PER_MINUTE: u32 = 10;

/// The rate limit for `workers.join_refused`: each worker at most once
/// per [`REFUSED_EVERY`], and the fleet at most [`REFUSED_PER_MINUTE`]
/// a minute, so a worker that flaps (or thousands refused at once) can't
/// flood the log.
#[derive(Debug, Default)]
struct Refusals {
    last: BTreeMap<WorkerId, Instant>,
    window: Option<(Instant, u32)>,
}

impl Refusals {
    fn allow(&mut self, w: WorkerId, now: Instant) -> bool {
        self.last
            .retain(|_, at| now.saturating_duration_since(*at) < REFUSED_EVERY);
        if self.last.contains_key(&w) {
            return false;
        }
        let (start, n) = self.window.get_or_insert((now, 0));
        if now.saturating_duration_since(*start) >= Duration::from_secs(60) {
            (*start, *n) = (now, 0);
        }
        if *n >= REFUSED_PER_MINUTE {
            return false;
        }
        *n += 1;
        self.last.insert(w, now);
        true
    }
}

/// Settings are kept for at most `MAX_WORKERS` workers; this one has none
/// and there's no room (#560's delta review: refused, not lost).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrefsFull;

/// The coordinator's planner and what it last sent.
#[derive(Debug)]
pub struct Placement(Mutex<State>);

/// What one [`Placement::sync`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Synced {
    /// The new plan, if membership changed.
    pub replan: Option<Replan>,
    /// Members whose queue was full; tried again on the next sync.
    pub full: Vec<WorkerId>,
}

// `serve` wires these in when the worker runtime goes live (WK-10) and
// Settings → Workers sets pins and budgets (WK-14); tests do today.
#[cfg_attr(not(test), allow(dead_code))]
impl Placement {
    /// A coordinator that runs its own DHT when `coordinator_dht` is set.
    pub fn new(coordinator_dht: bool) -> Placement {
        Placement(Mutex::new(State {
            // Plans are numbered from the clock, so after a restart they're
            // still newer than any a worker applied before it.
            members: Membership::new(Planner::starting_at(coordinator_dht, now_ms())),
            warned: Refusals::default(),
        }))
    }

    /// A placement whose planner takes at most `n` members, for tests.
    #[cfg(test)]
    fn with_member_limit(coordinator_dht: bool, n: usize) -> Placement {
        let p = Placement::new(coordinator_dht);
        p.state().members.planner.limit_members(n);
        p
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn revision(&self) -> u64 {
        self.state().members.planner.revision()
    }

    /// The coordinator's own share: the shard its DHT runs and its part of
    /// its IP's per-remote limits.
    pub fn coordinator(&self) -> Share {
        self.state().members.planner.coordinator()
    }

    pub fn assignment(&self, worker: WorkerId) -> Option<Assignment> {
        self.state().members.planner.assignment(worker).copied()
    }

    /// The coordinator's public addresses (its DHT's address vote).
    pub fn set_coordinator_ips(&self, ips: Vec<IpAddr>) -> Option<Replan> {
        self.state().members.planner.set_coordinator_ips(ips)
    }

    /// Whether settings can be kept for `worker` (`Planner::can_store_prefs`).
    pub fn can_store(&self, worker: WorkerId) -> bool {
        self.state().members.planner.can_store_prefs(worker)
    }

    /// Pins a worker's DHT. `Err` when no settings can be kept for it
    /// (`MAX_WORKERS` workers have some), so the admin hears of it.
    pub fn pin(&self, worker: WorkerId, pin: DhtPin) -> Result<Option<Replan>, PrefsFull> {
        let mut st = self.state();
        if !st.members.planner.can_store_prefs(worker) {
            return Err(PrefsFull);
        }
        Ok(st.members.planner.pin(worker, pin))
    }

    /// A worker's budget, intensity and pool cap; `Err` as for
    /// [`pin`](Self::pin).
    pub fn set_settings(
        &self,
        worker: WorkerId,
        s: WorkerSettings,
    ) -> Result<Option<Replan>, PrefsFull> {
        let mut st = self.state();
        if !st.members.planner.can_store_prefs(worker) {
            return Err(PrefsFull);
        }
        Ok(st.members.planner.set_settings(worker, s))
    }

    /// A worker was revoked or removed: its pin and settings go too, and
    /// it's never planned again (WK-14). Call it once the worker is
    /// disconnected (`ClusterServer::revoke_worker` stops the session
    /// first); a snapshot still listing it can't rejoin it. A worker that
    /// only disconnects keeps its pin and settings.
    ///
    /// It may not have heard: a member keeps its share until its last dials
    /// have ended ([`sync`](Self::sync)), then goes with its settings.
    pub fn forget(&self, worker: WorkerId) {
        self.state().members.forget(worker);
    }

    pub fn set_versions(&self, dict: u64, filter: u64) -> Option<Replan> {
        self.state().members.planner.set_versions(dict, filter)
    }

    /// Brings the membership in line with `fleet` (with each worker's
    /// reported public addresses), then queues every member's current
    /// assignment on `server`.
    // The serve tick calls it once the worker runtime goes live (WK-10).
    #[allow(dead_code)]
    pub fn sync(&self, fleet: &FleetSnapshot, server: &ClusterServer) -> Synced {
        let after = cutoff::hand_over(server.heartbeat_interval());
        self.sync_with(&fleet.workers, Instant::now(), after, |w, m| {
            server.send(w, m)
        })
    }

    /// [`Membership::expect`].
    pub fn expect(
        &self,
        workers: impl IntoIterator<Item = WorkerId>,
        now: Instant,
        after: Duration,
    ) {
        self.state().members.expect(workers, now, after);
    }

    /// [`Membership::closed`].
    pub fn closed(&self, now: Instant, after: Duration) {
        self.state().members.closed(now, after);
    }

    /// [`Membership::holding`].
    pub fn holding(&self) -> bool {
        self.state().members.holding()
    }

    /// [`Membership::expire`].
    pub fn expire(&self, now: Instant) {
        self.state().members.expire(now);
    }

    /// [`sync`](Self::sync) with the time, the hold and the send step given.
    fn sync_with(
        &self,
        workers: &[WorkerStatus],
        now: Instant,
        after: Duration,
        mut send: impl FnMut(WorkerId, ToWorker) -> Result<(), SendError>,
    ) -> Synced {
        let replan = self.update_at(workers, now, after);
        let assigned: Vec<(WorkerId, Assignment)> = {
            let st = self.state();
            let planner = &st.members.planner;
            (planner.workers())
                .filter_map(|w| Some((w, *planner.assignment(w)?)))
                .collect()
        };
        let mut full = Vec::new();
        for (w, a) in assigned {
            let Some(msg) = a.to_message() else { continue };
            match send(w, ToWorker::Assign(msg)) {
                Ok(()) | Err(SendError::NotConnected) => {}
                Err(SendError::Full) => full.push(w),
                // An assignment always validates; nothing to retry.
                Err(SendError::Invalid) => debug_assert!(false, "assignment refused"),
            }
        }
        Synced { replan, full }
    }

    /// The membership half of [`sync`](Self::sync) ([`Membership::update`]).
    fn update_at(&self, workers: &[WorkerStatus], at: Instant, after: Duration) -> Option<Replan> {
        let mut st = self.state();
        let (last, refused) = st.members.update(workers, at, after);
        for w in refused {
            // Tried again by the next sync.
            if st.warned.allow(w, Instant::now()) {
                lodestar_log::log_event!(
                    events::WORKERS_JOIN_REFUSED,
                    worker = lodestar_log::Count(u64::from(w.0))
                );
            }
        }
        last
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use lodestar_cluster::assign::{ALL_SLOTS, Politeness};
    use lodestar_cluster::placement::MAX_WORKERS;
    use lodestar_cluster::proto::Stats;

    use super::*;

    impl Placement {
        /// [`update_at`](Self::update_at) now, holding nobody's share.
        fn update(&self, workers: &[WorkerStatus]) -> Option<Replan> {
            self.update_at(workers, Instant::now(), Duration::ZERO)
        }
    }

    fn status(id: u32, connected: bool, draining: bool, ips: Vec<IpAddr>) -> WorkerStatus {
        WorkerStatus {
            worker: WorkerId(id),
            connected,
            session: None,
            draining,
            paused: false,
            stopped: false,
            offset_ms: 0,
            skewed: false,
            leases: 0,
            last_seen_ms: 0,
            connected_since_ms: None,
            version: None,
            vpn_down: false,
            stats: Stats::default(),
            external_ips: ips,
        }
    }

    const HOME: IpAddr = IpAddr::V4(Ipv4Addr::new(81, 2, 69, 1));
    const AWAY: IpAddr = IpAddr::V4(Ipv4Addr::new(81, 2, 69, 2));
    const HOME_V6: IpAddr = IpAddr::V6(Ipv6Addr::new(0x2a00, 0x1450, 0, 0, 0, 0, 0, 1));

    #[test]
    fn no_source_plugin_runs_on_a_worker() {
        // The structural guarantee is that `Assignment` has no field for a
        // plugin, so nothing can place one. This checks the rule PL-3 will
        // ask, and `runs_on_worker`'s exhaustive match makes a new
        // `Distribution` variant a compile error until it's decided.
        for d in [
            Distribution::Everywhere,
            Distribution::ShardedKeyspace,
            Distribution::ShardedUnit,
            Distribution::Singleton,
            Distribution::Coordinator,
        ] {
            assert!(!runs_on_worker(d), "{d:?}");
        }
    }

    #[test]
    fn shards_convert_and_the_full_one_is_no_shard() {
        assert_eq!(dht_shard(ShardSpec::FULL), None);
        let s = ShardSpec::new(0..128, 0x0f).unwrap();
        let d = dht_shard(s).unwrap();
        assert_eq!((d.prefixes(), d.id_slots()), (0..128, 0x0f));
        assert_eq!(
            dht_intensity(Intensity::Aggressive),
            lodestar_dht::node::Intensity::Aggressive
        );
    }

    #[test]
    fn membership_follows_the_fleet() {
        let p = Placement::new(true);
        p.set_coordinator_ips(vec![HOME]);
        // Single machine: nothing planned.
        let base = p.revision();
        assert!(base > 1_000_000_000_000, "seeded from the clock");
        assert_eq!(p.update(&[status(0, true, false, vec![HOME])]), None);
        assert_eq!(p.revision(), base);
        assert_eq!(p.coordinator().dht, Some(ShardSpec::FULL));
        assert_eq!(p.coordinator().politeness, Politeness::ALONE);

        let both = |d1, c2| {
            vec![
                status(1, true, d1, vec![HOME]),
                status(2, c2, false, vec![AWAY]),
            ]
        };
        let r = p.update(&both(false, true)).unwrap();
        assert_eq!(r.revision, base + 2, "two joins, two revisions");
        let c = p.coordinator().dht.unwrap();
        let w1 = p.assignment(WorkerId(1)).unwrap().dht.unwrap();
        assert_eq!(c.id_slots() & w1.id_slots(), 0, "same IP, disjoint slots");
        let w2 = p.assignment(WorkerId(2)).unwrap();
        assert_eq!(w2.dht.unwrap().id_slots(), ALL_SLOTS);
        assert_eq!(w2.politeness, Politeness::ALONE);

        // Nothing changed: no new plan.
        assert_eq!(p.update(&both(false, true)), None);
        // Worker 1 drains, worker 2 disconnects: the coordinator runs the
        // whole DHT again, but worker 1 is still fetching from its IP, so
        // per-peer connections stay divided.
        let r = p.update(&both(true, false)).unwrap();
        assert_eq!(r.workers.len(), 1);
        assert_eq!(r.workers[0].1.dht, None);
        assert_eq!(p.coordinator().dht, Some(ShardSpec::FULL));
        assert_eq!(p.coordinator().politeness.per_peer_ip, 1);
        // It finished and disconnected: the coordinator is alone.
        let r = p.update(&[]).unwrap();
        assert!(r.workers.is_empty());
        assert_eq!(p.coordinator().politeness, Politeness::ALONE);
        assert_eq!(p.assignment(WorkerId(1)), None);
    }

    const AFTER: Duration = Duration::from_secs(19);
    const TICK: Duration = Duration::from_secs(1);

    /// The coordinator and worker 1 at one address, as planned at `start`.
    fn shared_address(start: Instant) -> (Placement, WorkerStatus) {
        let p = Placement::new(true);
        p.set_coordinator_ips(vec![HOME]);
        let w = status(1, true, false, vec![HOME]);
        let there = std::slice::from_ref(&w);
        p.update_at(there, start, AFTER).unwrap();
        assert_eq!(p.coordinator().politeness.per_peer_ip, 1);
        (p, w)
    }

    /// A worker that's gone keeps its share until its last dials must have
    /// ended, counted from when it was last heard from; back before that, it
    /// keeps its place.
    #[test]
    fn a_lost_workers_share_is_kept_for_a_while() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let (p, mut w) = shared_address(start);
        let share = p.assignment(WorkerId(1));
        // Heard from at 5 s, and silent since.
        w.last_seen_ms += 5_000;
        assert_eq!(p.update_at(std::slice::from_ref(&w), at(5), AFTER), None);
        assert_eq!(p.update_at(std::slice::from_ref(&w), at(20), AFTER), None);
        w.connected = false;
        for s in [20, 23] {
            assert_eq!(p.update_at(std::slice::from_ref(&w), at(s), AFTER), None);
            assert_eq!(p.assignment(WorkerId(1)), share, "{s}");
        }
        // Back in time, and gone again without a word.
        w.connected = true;
        w.last_seen_ms += 1;
        assert_eq!(p.update_at(std::slice::from_ref(&w), at(23), AFTER), None);
        w.connected = false;
        assert_eq!(p.update_at(std::slice::from_ref(&w), at(41), AFTER), None);
        let r = p
            .update_at(std::slice::from_ref(&w), at(42), AFTER)
            .unwrap();
        assert_eq!(r.coordinator.politeness, Politeness::ALONE);
        assert_eq!(p.assignment(WorkerId(1)), None);
    }

    /// One that said it had stopped hands its share over at once; a revoked
    /// one, which may not have heard, doesn't, and never comes back.
    #[test]
    fn only_a_worker_that_stopped_hands_over_at_once() {
        let start = Instant::now();
        let (p, mut w) = shared_address(start);
        (w.connected, w.stopped) = (false, true);
        p.update_at(std::slice::from_ref(&w), start, AFTER).unwrap();
        assert_eq!(p.coordinator().politeness, Politeness::ALONE);

        let (p, w) = shared_address(start);
        p.pin(WorkerId(1), DhtPin::Off).unwrap();
        let share = p.assignment(WorkerId(1));
        p.forget(WorkerId(1));
        // The server's list has none of it any more, or an older one does.
        for there in [&[][..], std::slice::from_ref(&w)] {
            assert_eq!(p.update_at(there, start, AFTER), None);
            assert_eq!(p.assignment(WorkerId(1)), share);
        }
        p.update_at(&[], start + AFTER, AFTER).unwrap();
        assert_eq!(p.coordinator().politeness, Politeness::ALONE);
        assert_eq!(p.update_at(&[w], start + AFTER, AFTER), None);
        let planner = &mut p.state().members.planner;
        assert_eq!(planner.workers().count(), 0);
        // Its pin went with it.
        planner.join(WorkerId(1), vec![HOME]).unwrap();
        assert!(planner.assignment(WorkerId(1)).unwrap().dht.is_some());
    }

    /// After a start, enrolled workers count until they report in or the
    /// time is up, one real place at a time.
    #[test]
    fn a_restart_counts_the_workers_that_may_still_dial() {
        let start = Instant::now();
        let p = Placement::new(true);
        p.set_coordinator_ips(vec![HOME]);
        let base = p.revision();
        p.expect([WorkerId(1), WorkerId(2)], start, AFTER);
        assert_eq!(p.revision(), base + 1, "one plan");
        let three = p.coordinator().politeness;
        assert_eq!((three.per_peer_ip, three.peer_ip_groups), (1, 2));
        assert_eq!(three.bep51_interval_scale, 3);
        // Worker 1 reports in from elsewhere: its real place, at once.
        let one = status(1, true, false, vec![AWAY]);
        let there = std::slice::from_ref(&one);
        p.update_at(there, start + Duration::from_secs(2), AFTER)
            .unwrap();
        // Worker 2 never does, and its address is still unknown.
        assert_ne!(p.coordinator().politeness, Politeness::ALONE);
        assert_eq!(p.update_at(there, start + AFTER - TICK, AFTER), None);
        p.update_at(there, start + AFTER, AFTER).unwrap();
        for share in [
            p.coordinator().politeness,
            p.assignment(WorkerId(1)).unwrap().politeness,
        ] {
            assert_eq!(share, Politeness::ALONE);
        }
        assert!(!p.holding());
    }

    /// With the port closed no update comes: the shares of those who were
    /// connected, and of one revoked just before, end in time all the same.
    #[test]
    fn a_closed_server_leaves_no_share_behind() {
        let start = Instant::now();
        let (p, _) = shared_address(start);
        p.update_at(
            &[
                status(1, true, false, vec![HOME]),
                status(2, true, false, vec![HOME]),
            ],
            start,
            AFTER,
        )
        .unwrap();
        p.forget(WorkerId(2));
        assert!(!p.holding());
        p.closed(start + TICK, AFTER);
        assert!(p.holding());
        p.expire(start + AFTER);
        assert!(p.assignment(WorkerId(1)).is_some() && p.assignment(WorkerId(2)).is_some());
        p.expire(start + TICK + AFTER);
        assert!(!p.holding());
        assert_eq!(p.coordinator().politeness, Politeness::ALONE);
        assert_eq!(p.state().members.planner.workers().count(), 0);
    }

    /// One seen again between two looks counts from then.
    #[test]
    fn a_held_worker_heard_from_again_is_held_anew() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let (p, mut w) = shared_address(start);
        w.connected = false;
        assert_eq!(p.update_at(std::slice::from_ref(&w), at(1), AFTER), None);
        w.last_seen_ms += 1;
        for s in [10, 28] {
            assert_eq!(p.update_at(std::slice::from_ref(&w), at(s), AFTER), None);
        }
        assert!(
            p.update_at(std::slice::from_ref(&w), at(29), AFTER)
                .is_some()
        );
    }

    /// The numbers the cutoff is worked out from are the ones in use:
    /// change one alone and this fails.
    #[test]
    fn the_cutoffs_numbers_are_the_ones_in_use() {
        let fetch = lodestar_peer_wire::FetchOptions::default().timeout;
        assert_eq!(fetch, cutoff::LONGEST_DIAL);
        assert_eq!(crate::cluster::serve::TICK, cutoff::TICK);
        let query = lodestar_dht::node::Config::default().query_timeout;
        assert!(query < cutoff::LONGEST_DIAL);
        let server = lodestar_cluster::ServerConfig::default();
        assert_eq!(server.heartbeat_timeout_beats, cutoff::SILENT_BEATS);
        let silent = server.heartbeat * server.heartbeat_timeout_beats;
        assert!(cutoff::hand_over(server.heartbeat) > silent);
        assert_eq!(cutoff::hand_over(server.heartbeat), AFTER);
    }

    #[test]
    fn a_new_address_replans() {
        let p = Placement::new(true);
        p.set_coordinator_ips(vec![HOME]);
        p.update(&[status(3, true, false, vec![])]).unwrap();
        // Unknown address: planned as sharing the coordinator's IP.
        assert_eq!(p.assignment(WorkerId(3)).unwrap().politeness.per_peer_ip, 1);
        let r = p.update(&[status(3, true, false, vec![AWAY])]).unwrap();
        assert_eq!(r.workers[0].1.politeness, Politeness::ALONE);
        // Several addresses: planned with the coordinator again.
        let r = p
            .update(&[status(3, true, false, vec![AWAY, HOME_V6])])
            .unwrap();
        assert_eq!(r.workers[0].1.politeness.bep51_interval_scale, 2);
    }

    #[test]
    fn sync_sends_every_member_its_assignment_and_reports_full_queues() {
        let p = Placement::new(true);
        p.set_coordinator_ips(vec![HOME]);
        let ws = vec![
            status(1, true, false, vec![AWAY]),
            status(2, true, false, vec![AWAY]),
        ];
        let mut sent = Vec::new();
        let s = p.sync_with(&ws, Instant::now(), Duration::ZERO, |w, m| {
            sent.push((w, m));
            if w.0 == 2 {
                Err(SendError::Full)
            } else {
                Ok(())
            }
        });
        let rev = p.revision();
        assert_eq!(s.replan.as_ref().map(|r| r.revision), Some(rev));
        assert_eq!(s.full, vec![WorkerId(2)]);
        for (w, m) in &sent {
            let ToWorker::Assign(m) = m else {
                panic!("{m:?}")
            };
            let a = Assignment::from_message(m).unwrap().unwrap();
            assert_eq!(a.revision, rev);
            assert_eq!(Some(a), p.assignment(*w));
            assert!(a.fetch && a.prepare);
        }
        assert_eq!(sent.len(), 2);
        // Nothing changed: the same revision is sent again (a reconnected
        // worker was greeted with an empty one), with no new plan.
        let mut again = 0;
        let s = p.sync_with(&ws, Instant::now(), Duration::ZERO, |_, _| {
            again += 1;
            Ok(())
        });
        assert_eq!((s.replan, s.full, again), (None, vec![], 2));
    }

    #[test]
    fn a_reconnecting_worker_keeps_its_pin_and_budget() {
        let p = Placement::new(true);
        p.set_coordinator_ips(vec![HOME]);
        p.update(&[status(3, true, false, vec![AWAY])]);
        p.pin(WorkerId(3), DhtPin::Off).unwrap();
        p.set_settings(
            WorkerId(3),
            WorkerSettings {
                pool_cap: 1234,
                ..WorkerSettings::default()
            },
        )
        .unwrap();
        // One heartbeat timeout: disconnected, then back.
        p.update(&[status(3, false, false, vec![AWAY])]).unwrap();
        let mut sent = Vec::new();
        let there = [status(3, true, false, vec![AWAY])];
        p.sync_with(&there, Instant::now(), Duration::ZERO, |w, m| {
            sent.push((w, m));
            Ok(())
        });
        let [(_, ToWorker::Assign(m))] = &sent[..] else {
            panic!("{sent:?}")
        };
        let a = Assignment::from_message(m).unwrap().unwrap();
        assert_eq!((a.dht, a.pool_cap), (None, 1234));
        // Revoked: forgotten, settings and all, and never planned again
        // (a revoked id can't reconnect; WK-14).
        p.forget(WorkerId(3));
        p.update(&[status(3, true, false, vec![AWAY])]).unwrap();
        assert_eq!(p.update(&[status(3, true, false, vec![AWAY])]), None);
        assert_eq!(p.assignment(WorkerId(3)), None);
        assert!(p.can_store(WorkerId(3)));
    }

    #[test]
    fn pins_settings_and_versions_reach_the_assignment() {
        let p = Placement::new(true);
        p.set_coordinator_ips(vec![HOME]);
        p.update(&[status(1, true, false, vec![HOME])]);
        let r = p.pin(WorkerId(1), DhtPin::Off).unwrap().unwrap();
        assert_eq!(r.workers[0].1.dht, None);
        assert_eq!(p.coordinator().dht, Some(ShardSpec::FULL));
        let s = WorkerSettings {
            intensity: Intensity::Low,
            pool_cap: 10_000,
            ..WorkerSettings::default()
        };
        let r = p.set_settings(WorkerId(1), s).unwrap().unwrap();
        let a = r.workers[0].1;
        assert_eq!(
            (a.intensity, a.pool_cap, a.dht),
            (Intensity::Low, 10_000, None)
        );
        let r = p.set_versions(2, 5).unwrap();
        assert_eq!(
            (r.workers[0].1.dict_version, r.workers[0].1.filter_version),
            (2, 5)
        );
        assert!(
            p.pin(WorkerId(9), DhtPin::Off).unwrap().is_none(),
            "not connected: no plan"
        );
    }
    #[test]
    fn a_paused_worker_hands_its_dht_shard_over() {
        let p = Placement::new(true);
        p.set_coordinator_ips(vec![HOME]);
        let mut w = status(4, true, false, vec![AWAY]);
        p.update(std::slice::from_ref(&w)).unwrap();
        assert!(p.assignment(WorkerId(4)).unwrap().dht.is_some());
        w.paused = true;
        p.update(std::slice::from_ref(&w)).unwrap();
        assert_eq!(p.assignment(WorkerId(4)).unwrap().dht, None);
        assert_eq!(p.coordinator().dht, Some(ShardSpec::FULL));
    }

    #[test]
    fn a_forgotten_worker_isnt_rejoined_by_an_older_snapshot() {
        let p = Placement::new(true);
        p.set_coordinator_ips(vec![HOME]);
        let before = [status(3, true, false, vec![AWAY])];
        p.update(&before).unwrap();
        p.pin(WorkerId(3), DhtPin::Off).unwrap();
        p.forget(WorkerId(3));
        p.update(&[]).unwrap();
        // A snapshot taken before the revocation still lists it.
        assert_eq!(p.update(&before), None);
        assert_eq!(
            p.assignment(WorkerId(3)),
            None,
            "not rejoined with defaults"
        );
        assert_eq!(p.coordinator().politeness, Politeness::ALONE);
    }

    #[test]
    fn a_join_past_the_cap_is_retried_once_there_is_room() {
        // `MAX_WORKERS` itself takes thousands of re-plans; the planner's
        // own test covers the real cap. Three members here.
        let p = Placement::with_member_limit(true, 3);
        let extra = WorkerId(4);
        let mut fleet: Vec<WorkerStatus> =
            (1..=4).map(|w| status(w, true, false, vec![])).collect();
        p.update(&fleet);
        assert!(p.assignment(WorkerId(1)).is_some());
        assert_eq!(p.assignment(extra), None, "refused at the cap");
        // Still full: refused again, and warned about once (`warned`).
        p.update(&fleet);
        assert_eq!(p.assignment(extra), None);
        assert!(p.state().warned.last.contains_key(&extra));
        // Worker 1 leaves: the same snapshot of the extra one now joins.
        fleet.remove(0);
        p.update(&fleet);
        assert!(p.assignment(extra).is_some(), "tried again");
    }

    #[test]
    fn refused_joins_are_rate_limited_per_worker_and_fleet_wide() {
        let mut r = Refusals::default();
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        assert!(r.allow(WorkerId(1), at(0)));
        // Flapping: refused again a minute later, not logged again.
        assert!(!r.allow(WorkerId(1), at(60)));
        assert!(!r.allow(WorkerId(1), at(599)));
        assert!(r.allow(WorkerId(1), at(600)), "once per 10 minutes");
        // Many workers at once: at most ten a minute.
        let logged = (100..200)
            .filter(|&w| r.allow(WorkerId(w), at(700)))
            .count();
        assert_eq!(logged, REFUSED_PER_MINUTE as usize);
        assert!(r.allow(WorkerId(300), at(760)), "a new minute");
    }

    #[test]
    fn a_pin_with_no_room_is_refused_out_loud() {
        let p = Placement::new(true);
        for w in 1..=MAX_WORKERS as u32 {
            p.set_settings(WorkerId(w), WorkerSettings::default())
                .unwrap();
        }
        let new = WorkerId(MAX_WORKERS as u32 + 1);
        assert_eq!(p.pin(new, DhtPin::Off), Err(PrefsFull));
        assert_eq!(
            p.set_settings(new, WorkerSettings::default()),
            Err(PrefsFull)
        );
        assert_eq!(p.pin(WorkerId(1), DhtPin::Off), Ok(None), "kept");
        assert_eq!(p.pin(WorkerId::LOCAL, DhtPin::Off), Err(PrefsFull));
    }
}
