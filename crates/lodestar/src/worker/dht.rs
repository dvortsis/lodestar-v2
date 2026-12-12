//! The worker's DHT (architecture §19.5; workers plan WK-10c): one node on
//! the shard its `Assign` names, finding keys for the claims and peers for
//! the fetch pool.
//!
//! - **A shard is fixed for a node's lifetime** (WK-4), so a new shard
//!   restarts the node, not the process: the old node is shut down (its
//!   state saved) and a new one bound on the same addresses. A new
//!   intensity is applied to the running node.
//! - **It runs only while the worker may work:** a session is up, its
//!   first `Assign` is in, the stages run and the assignment names a
//!   shard. A lost session pauses it at once: no samples, lookups or
//!   harvests (WK-5: the coordinator re-plans without this worker and
//!   widens the others' shares). The node is stopped if no session is
//!   back within [`LINGER`]; one that's back in time resumes, or restarts
//!   if its first `Assign` names another shard. A short drop so costs no
//!   restart, whose sampling suppression lasts six hours without the
//!   restart proof (`dht.safe_restart`).
//! - **The pool's peer requests** reach whichever node runs; with none,
//!   a request is dropped, which the pool reads as a refusal.
//! - A node that fails to bind is started again after a back-off (1 s
//!   doubling to 60 s), and one that stops by itself likewise: its step
//!   resets only once a node has run for a minute.
//! - **A worker's node serves no stored content** (S4-09): no peers, no
//!   BEP 33 filters and no samples in its answers, and no announce is
//!   stored ([`serves_nothing`]). It still answers as a node (ping,
//!   find_node, get_peers with nodes and a token), stays routable, samples,
//!   looks up and harvests as before. The coordinator's node serves as
//!   it always has.
//! - **With a crawl interface** (X-vpn-bind-worker; `dht.interface` or
//!   `LODESTAR_DHT_INTERFACE`), the node's sockets are pinned to it by the
//!   base's guard, as the main process's are (X-vpn-bind). No node starts
//!   while the interface is down, and a running one stops (its state
//!   saved) when it goes or comes back as a new link, so the next starts
//!   on fresh sockets. A start whose sockets can't be pinned holds the
//!   guard down (`bind_failed`) and is retried after the back-off; it
//!   never falls back to an unpinned socket.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use lodestar_cluster::assign::{Intensity, ShardSpec};
use lodestar_dht::node::{self as dht, Harvest, Node, Source, shard::Shard};
use lodestar_network_policy::iface::{self, Down, Guard, State};
use lodestar_pipeline::strategy;
use lodestar_sources::{Found, PeerRequest};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

/// How long a node's shutdown (its state save) may take before it's let
/// go. Its actor still finishes (and saves) by itself, and keeps its port
/// until then: a new node binding the same `[dht].bind` fails meanwhile
/// and is retried after the back-off.
pub const STOP_DEADLINE: Duration = Duration::from_secs(10);
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// How long a paused node waits for a session before it's stopped.
pub const LINGER: Duration = Duration::from_secs(60);
/// How often the running node's voted address is read, for `Hello`.
const ADDRESS_EVERY: Duration = Duration::from_secs(60);
/// Harvests waiting for the claims' queue; the node drops and counts the
/// rest, so the DHT never blocks.
const HARVEST_QUEUE: usize = 4096;

/// The policy every worker node runs with ([`dht::Config::held`]): it
/// holds every hash, so the node gives out nothing it stores. Set
/// explicitly on each node's config, overriding any the base carries.
fn serves_nothing() -> dht::HeldFilter {
    dht::HeldFilter::new(|_| true)
}

/// What the node should run with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Want {
    pub shard: ShardSpec,
    pub intensity: Intensity,
    /// The BEP 51 share (`Politeness::bep51_interval_scale`, WK-10e):
    /// applied to the running node from its next sample answer.
    pub sample_scale: u8,
}

/// What the DHT should do now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Desired {
    /// No node.
    #[default]
    Stop,
    /// Keep a running node, paused, for up to [`LINGER`]; start none.
    Pause,
    Run(Want),
}

/// The DHT's counters and state, for the heartbeat and the tests.
#[derive(Debug, Default)]
pub struct DhtCounts {
    /// Nodes started, and starts that failed (a bind error).
    pub starts: AtomicU64,
    pub start_failures: AtomicU64,
    /// Nodes stopped for a new shard, a lost session or a drain.
    pub stops: AtomicU64,
    /// Pauses for a lost session, and resumes when one came back in time.
    pub pauses: AtomicU64,
    pub resumes: AtomicU64,
    /// New intensities applied to a running node (no restart).
    pub intensity_changes: AtomicU64,
    /// New BEP 51 scales applied to a running node (no restart, WK-10e).
    pub scale_changes: AtomicU64,
    /// Keys the claims' queue had no room for (found again later).
    pub dropped: AtomicU64,
    /// Peer requests that arrived with no node running.
    pub refused: AtomicU64,
    /// This worker's public address as its DHT last voted it (from the
    /// saved state at start, then the running node), for `Hello`. Only a
    /// public address is kept.
    pub external_ip: std::sync::Mutex<Option<std::net::IpAddr>>,
}

impl DhtCounts {
    pub fn external_ip(&self) -> Option<std::net::IpAddr> {
        *self.external_ip.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn set_external_ip(&self, ip: Option<std::net::IpAddr>) {
        // A v4-mapped v6 address is the v4 one; a private or reserved
        // address says nothing to the planner. A later private or missing
        // vote keeps the last public address: the planner's grouping wants
        // the address peers saw, and a node with no vote yet has none.
        let ip = ip
            .map(|ip| ip.to_canonical())
            .filter(|ip| lodestar_network_policy::allows(std::net::SocketAddr::new(*ip, 1), false));
        if ip.is_some() {
            *self.external_ip.lock().unwrap_or_else(|e| e.into_inner()) = ip;
        }
    }
}

/// The address the last run voted, from its saved state; only from a run
/// on the same crawl interface (none counts as one), as the node itself
/// only reuses such a state (X-vpn-node-id-reset): another route's address
/// isn't this worker's.
fn saved_external_ip(base: &dht::Config) -> Option<std::net::IpAddr> {
    let state = lodestar_dht::state::State::load(base.state_path.as_deref()?).ok()??;
    if state.fits(base.guard.as_deref().map(Guard::interface)) {
        state.external_ip
    } else {
        None
    }
}

/// The running node's shard, `None` while none runs.
pub type Running = watch::Receiver<Option<ShardSpec>>;

/// Starts the DHT's task. It follows `want` until its sender is dropped,
/// then stops the node.
pub fn spawn(
    base: dht::Config,
    want: watch::Receiver<Desired>,
    finds: mpsc::Sender<Found>,
    requests: mpsc::Receiver<PeerRequest>,
    counts: Arc<DhtCounts>,
    linger: Duration,
) -> (tokio::task::JoinHandle<()>, Running) {
    let (running, rx) = watch::channel(None);
    // The address the last run voted, so the first `Hello` can carry it.
    counts.set_external_ip(saved_external_ip(&base));
    let task = tokio::spawn(
        Driver {
            base,
            linger,
            finds,
            counts,
            running,
            node: None,
            failing: None,
            held: false,
        }
        .run(want, requests),
    );
    (task, rx)
}

struct Live {
    node: Node,
    want: Want,
    harvests: mpsc::Receiver<Harvest>,
    /// Paused for a lost session: stopped at this deadline.
    linger: Option<Instant>,
    started: Instant,
    /// The crawl interface's generation the node's sockets were pinned
    /// under; `None` without an interface.
    generation: Option<u64>,
}

struct Driver {
    base: dht::Config,
    linger: Duration,
    finds: mpsc::Sender<Found>,
    counts: Arc<DhtCounts>,
    running: watch::Sender<Option<ShardSpec>>,
    node: Option<Live>,
    /// The error of the current streak of failed starts: warned once per
    /// streak, and again when the error changes; the rest are counted.
    /// Cleared by a start that works and by a target that isn't `Run`.
    failing: Option<std::io::ErrorKind>,
    /// Whether this driver holds the crawl interface's guard down
    /// (`bind_failed`) after a start whose sockets couldn't be pinned.
    /// Released by a start that works, by the interface going, and by a
    /// target that isn't `Run`.
    held: bool,
}

/// Whether a node may start now, given the crawl interface's guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Gate {
    /// It may, its sockets pinned under this generation (`None` without
    /// an interface).
    Open(Option<u64>),
    /// The interface is down: no node, so no packet, until it's back.
    Shut,
}

/// The back-off after a node stopped by itself: `prev` doubled while
/// each node `lived` less than a minute, up to a minute; the first step
/// again after one that ran longer (or the first time).
pub fn next_step(prev: Option<Duration>, lived: Duration) -> Duration {
    match prev {
        Some(step) if lived < RETRY_MAX => (step * 2).min(RETRY_MAX),
        _ => RETRY_FIRST,
    }
}

impl Driver {
    async fn run(
        mut self,
        mut want: watch::Receiver<Desired>,
        mut requests: mpsc::Receiver<PeerRequest>,
    ) {
        let mut requests_open = true;
        let mut retry: Option<(Instant, Duration)> = None;
        // The back-off step for a node that stops by itself.
        let mut crash: Option<Duration> = None;
        let mut address = tokio::time::interval(ADDRESS_EVERY);
        address.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut vpn = self.base.guard.as_ref().map(|g| g.subscribe());
        loop {
            let target = *want.borrow_and_update();
            // The crawl interface went, or came back as a new link: the
            // node's sockets are stale, so it stops (its state saved).
            if self.node.as_ref().is_some_and(|l| self.stale(l)) {
                self.stop().await;
            }
            // Nothing to start: a hold on the interface ends at once, even
            // in a back-off, since nothing is being pinned.
            if !matches!(target, Desired::Run(_)) {
                self.release();
            }
            let due = retry.is_none_or(|(at, _)| Instant::now() >= at);
            if due && let Err(()) = self.follow(target).await {
                let step = retry.map_or(RETRY_FIRST, |(_, s)| (s * 2).min(RETRY_MAX));
                retry = Some((Instant::now() + step, step));
            } else if self.node.is_some()
                || !matches!(target, Desired::Run(_))
                || self.gate() == Gate::Shut
            {
                // Waiting for the interface is no failure to back off from:
                // its next change wakes this loop.
                retry = None;
            }
            let linger = self.node.as_ref().and_then(|l| l.linger);
            let wake = retry.map(|(at, _)| at);
            tokio::select! {
                changed = want.changed() => if changed.is_err() { break },
                req = requests.recv(), if requests_open => match req {
                    Some(req) => self.forward(req),
                    None => requests_open = false,
                },
                h = harvest(&mut self.node) => match h {
                    Some(h) => self.found(h),
                    // The node stopped by itself: start it again, backing
                    // off while it keeps stopping within a minute.
                    None => {
                        let lived = self
                            .node
                            .as_ref()
                            .map_or(Duration::ZERO, |l| l.started.elapsed());
                        self.stop().await;
                        let step = next_step(crash, lived);
                        crash = Some(step);
                        retry = Some((Instant::now() + step, step));
                    }
                },
                () = sleep_until(wake) => {}
                _ = address.tick(), if self.node.is_some() => {
                    if let Some(live) = &self.node
                        && let Some(snap) = live.node.snapshot().await
                    {
                        self.counts.set_external_ip(snap.external_ip);
                    }
                }
                // No session came back in time.
                () = sleep_until(linger) => self.stop().await,
                // The crawl interface changed: looked at above.
                () = vpn_changed(&mut vpn) => {}
            }
        }
        self.stop().await;
        self.release();
    }

    /// The crawl interface's guard, if the base names one.
    fn guard(&self) -> Option<&Arc<Guard>> {
        self.base.guard.as_ref()
    }

    /// Whether a node may start now ([`Gate`]). Under this driver's own
    /// hold, a start is tried again while the last check found the link
    /// usable (its generation read before the start, so a link that
    /// changes meanwhile makes the node stale at once); a link that went
    /// meanwhile ends the hold.
    fn gate(&mut self) -> Gate {
        let Some(guard) = self.guard().cloned() else {
            return Gate::Open(None);
        };
        if let State::Up { generation } = guard.state() {
            return Gate::Open(Some(generation));
        }
        if self.held {
            if guard.link_up() {
                return Gate::Open(Some(guard.generation()));
            }
            self.release();
        }
        Gate::Shut
    }

    /// Whether `live`'s sockets are stale: its interface is no longer up
    /// under the generation they were pinned under.
    fn stale(&self, live: &Live) -> bool {
        match (self.guard(), live.generation) {
            (Some(g), Some(generation)) => g.state() != State::Up { generation },
            _ => false,
        }
    }

    /// Ends this driver's hold on the guard, if it has one.
    fn release(&mut self) {
        if std::mem::take(&mut self.held)
            && let Some(g) = self.guard()
        {
            g.release();
        }
    }

    /// Brings the node to `target`; `Err` when a start failed.
    async fn follow(&mut self, target: Desired) -> Result<(), ()> {
        // A streak of failed starts ends when nothing is to be started.
        if !matches!(target, Desired::Run(_)) {
            self.failing = None;
        }
        let t = match (&mut self.node, target) {
            (None, Desired::Stop | Desired::Pause) => return Ok(()),
            (Some(_), Desired::Stop) => {
                self.stop().await;
                return Ok(());
            }
            (Some(live), Desired::Pause) => {
                if live.linger.is_none() {
                    live.linger = Some(Instant::now() + self.linger);
                    self.counts.pauses.fetch_add(1, Ordering::Relaxed);
                    live.node.handle().set_paused(true).await;
                }
                return Ok(());
            }
            (Some(live), Desired::Run(t)) if live.want.shard == t.shard => {
                let handle = live.node.handle();
                if live.linger.take().is_some() {
                    self.counts.resumes.fetch_add(1, Ordering::Relaxed);
                    handle.set_paused(false).await;
                }
                if live.want.intensity != t.intensity {
                    live.want.intensity = t.intensity;
                    if handle.set_intensity(dht_intensity(t.intensity)).await {
                        self.counts
                            .intensity_changes
                            .fetch_add(1, Ordering::Relaxed);
                    }
                }
                if live.want.sample_scale != t.sample_scale {
                    live.want.sample_scale = t.sample_scale;
                    if handle.set_sample_scale(t.sample_scale).await {
                        self.counts.scale_changes.fetch_add(1, Ordering::Relaxed);
                    }
                }
                return Ok(());
            }
            (Some(_), Desired::Run(t)) => {
                self.stop().await;
                t
            }
            (None, Desired::Run(t)) => t,
        };
        let Gate::Open(generation) = self.gate() else {
            return Ok(());
        };
        // A decoded `ShardSpec` always makes a shard (WK-5 checks it).
        let shard = Shard::new(t.shard.prefixes(), t.shard.id_slots()).ok();
        let config = dht::Config {
            shard: shard.filter(|s| !s.is_full()),
            intensity: dht_intensity(t.intensity),
            sample_interval_scale: t.sample_scale,
            held: Some(serves_nothing()),
            ..self.base.clone()
        };
        let (tx, harvests) = mpsc::channel(HARVEST_QUEUE);
        let guard = self.guard().cloned();
        match Node::start(config, Some(tx)).await {
            Ok(node) => {
                self.failing = None;
                self.release();
                self.counts.starts.fetch_add(1, Ordering::Relaxed);
                lodestar_log::log_event!(
                    crate::logging::events::WORKER_DHT_STARTED,
                    first = lodestar_log::Count(u64::from(t.shard.prefixes().start)),
                    end = lodestar_log::Count(u64::from(t.shard.prefixes().end)),
                    slots = lodestar_log::Count(u64::from(t.shard.id_slots().count_ones()))
                );
                self.node = Some(Live {
                    node,
                    want: t,
                    harvests,
                    linger: None,
                    started: Instant::now(),
                    generation,
                });
                self.running.send_replace(Some(t.shard));
                Ok(())
            }
            // The interface went between the gate and the pin: wait for
            // it again (its change wakes the loop).
            Err(e) if guard.is_some() && iface::is_while_down(&e) => {
                self.release();
                Ok(())
            }
            // The interface is there but the sockets can't be pinned to it
            // (Linux before 5.7 without `CAP_NET_RAW`): fail closed. The
            // guard is held down, so the crawl reads "VPN down" through the
            // retries instead of flapping up between them, as the main
            // process's DHT does (X-vpn-bind).
            Err(e) if guard.is_some() && iface::is_refused(&e) => {
                self.counts.start_failures.fetch_add(1, Ordering::Relaxed);
                if self.failing.replace(e.kind()) != Some(e.kind()) {
                    lodestar_log::log_event!(
                        lodestar_pipeline::log_events::VPN_PIN_FAILED,
                        error = lodestar_log::Error::new(&e)
                    );
                }
                if let Some(guard) = &guard {
                    guard.hold(Down::BindFailed);
                }
                self.held = true;
                Err(())
            }
            Err(e) => {
                self.counts.start_failures.fetch_add(1, Ordering::Relaxed);
                // Once per streak, and again if the error changes: a port
                // that stays taken would otherwise warn every minute for good.
                if self.failing.replace(e.kind()) != Some(e.kind()) {
                    lodestar_log::log_event!(
                        crate::logging::events::WORKER_DHT_START_FAILED,
                        error = lodestar_log::Error::new(&e)
                    );
                }
                Err(())
            }
        }
    }

    /// Stops the node, saving its state within [`STOP_DEADLINE`].
    async fn stop(&mut self) {
        let Some(live) = self.node.take() else {
            return;
        };
        // A save that fails or overruns loses only routing state: the next
        // node bootstraps again.
        let _ = tokio::time::timeout(STOP_DEADLINE, live.node.shutdown()).await;
        self.counts.stops.fetch_add(1, Ordering::Relaxed);
        // Said once it's saved, so a stop that waits for it waits for that.
        self.running.send_replace(None);
    }

    /// Hands a pool request to the node; dropped (a refusal) with none.
    fn forward(&self, req: PeerRequest) {
        let Some(live) = &self.node else {
            self.counts.refused.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let PeerRequest {
            key,
            admit,
            session,
            permit,
            ask,
        } = req;
        // The worker's pool doesn't stream (`streaming_peers` off): a
        // session, if any, is refused and the request answered as before.
        if let Some(session) = session {
            let _ = session.send(None);
        }
        let ask = lodestar_pipeline::DhtSource::node_ask(ask);
        live.node
            .handle()
            .request_peers_asked(key, admit, permit, ask);
    }

    fn found(&self, h: Harvest) {
        let strategy = match h.source {
            Source::Sample => strategy::SAMPLE,
            Source::GetPeers => strategy::GET_PEERS,
            Source::Announce => strategy::ANNOUNCE,
            // Answers to `Node::get_peers`, which the worker never asks;
            // the pool's own lookups answer through their admissions.
            Source::Lookup => return,
        };
        let found = Found::key(h.info_hash, strategy).with_peers(h.peers);
        if self.finds.try_send(found).is_err() {
            self.counts.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Waits, up to [`STOP_DEADLINE`] and a second, for the DHT's task to
/// end, which it does once the runtime is gone, after stopping (and
/// saving) its node. For a process about to exit (`lodestar worker` after
/// its runtime is dropped). Waiting for the task, not for "no node", also
/// covers a drop while a node was starting.
pub async fn stopped(mut running: Running) {
    let _ = tokio::time::timeout(STOP_DEADLINE + Duration::from_secs(1), async {
        // `changed` fails once the task's sender is gone.
        while running.changed().await.is_ok() {}
    })
    .await;
}

async fn harvest(node: &mut Option<Live>) -> Option<Harvest> {
    match node {
        Some(live) => live.harvests.recv().await,
        None => std::future::pending().await,
    }
}

/// Returns when the crawl interface's state changes; never without one.
async fn vpn_changed(vpn: &mut Option<watch::Receiver<State>>) {
    match vpn {
        Some(rx) => {
            if rx.changed().await.is_err() {
                // The guard is gone (the process is stopping): nothing
                // changes any more.
                *vpn = None;
            }
        }
        None => std::future::pending().await,
    }
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

pub fn dht_intensity(i: Intensity) -> dht::Intensity {
    match i {
        Intensity::Low => dht::Intensity::Low,
        Intensity::Balanced => dht::Intensity::Balanced,
        Intensity::Aggressive => dht::Intensity::Aggressive,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use lodestar_metainfo::InfoHash;
    use lodestar_network_policy::iface::{Interface, Link};
    #[cfg(any(target_os = "linux", windows))]
    use std::sync::atomic::AtomicBool;
    use tokio::sync::oneshot;

    /// Loopback as a link, for Windows, which binds its address and sets
    /// its index (1) on each socket.
    #[cfg(any(target_os = "linux", windows))]
    fn loopback() -> Link {
        Link {
            index: Some(1),
            addrs: vec!["127.0.0.1".parse().unwrap()],
        }
    }

    /// A guard on loopback whose probe the test switches between up
    /// (`lo`'s real check on Linux, loopback's link on Windows) and down
    /// (missing), as the main process's VPN hold tests do. Checked once at
    /// creation; after that only when the test calls `poll`.
    #[cfg(any(target_os = "linux", windows))]
    pub(crate) fn switched(up: bool) -> (Arc<Guard>, Arc<AtomicBool>) {
        let on = Arc::new(AtomicBool::new(up));
        let o = on.clone();
        let guard = Guard::with_probe(Interface::parse("lo").unwrap(), move |i| {
            if !o.load(Ordering::SeqCst) {
                return Err(Down::Missing);
            }
            if cfg!(target_os = "linux") {
                iface::check(i)
            } else {
                Ok(loopback())
            }
        });
        (guard, on)
    }

    /// Flips a [`switched`] guard and checks it, off the async threads.
    #[cfg(any(target_os = "linux", windows))]
    pub(crate) async fn switch(guard: &Arc<Guard>, on: &AtomicBool, up: bool) {
        on.store(up, Ordering::SeqCst);
        let g = guard.clone();
        let state = tokio::task::spawn_blocking(move || g.poll()).await.unwrap();
        assert_eq!(state.is_up(), up, "{state:?}");
    }

    /// Waits up to 20 s for `what`, then fails with what it saw.
    async fn until<T: std::fmt::Debug>(name: &str, mut what: impl FnMut() -> (bool, T)) -> T {
        let start = Instant::now();
        loop {
            let (done, seen) = what();
            if done {
                return seen;
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "{name}: still {seen:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn run_on(shard: ShardSpec) -> Desired {
        Desired::Run(Want {
            shard,
            intensity: Intensity::Balanced,
            sample_scale: 1,
        })
    }

    /// X-vpn-node-id-reset: the address the last run voted is offered to
    /// the coordinator only when it was saved on this run's crawl interface
    /// (none counts as one), as the node only reuses such a state. (A
    /// private or reserved one is then still dropped by `set_external_ip`:
    /// `runtime`'s `hello_reports_the_saved_public_address_and_the_memory`.)
    #[test]
    fn the_saved_address_is_reported_only_from_the_same_interface() {
        use lodestar_dht::state::{Binding, State as Saved};
        let ip: std::net::IpAddr = "203.0.113.7".parse().unwrap();
        let wg = |name: &str| Interface::parse(name).unwrap();
        let guard = |name: &str| Guard::with_probe(wg(name), |_| Err(Down::Missing));
        // (saved under, this run's interface, reported)
        let cases = [
            (None, None, true),
            (None, Some("wg0"), false),
            (Some("wg0"), Some("wg0"), true),
            (Some("wg0"), Some("wg1"), false),
            (Some("wg0"), None, false),
        ];
        for (was, now, reported) in cases {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("dht-state.bin");
            Saved {
                external_ip: Some(ip),
                iface: was.map(|n| Binding::of(&wg(n))),
                ..Default::default()
            }
            .save(&path)
            .unwrap();
            let base = dht::Config {
                state_path: Some(path),
                guard: now.map(guard),
                ..dht::Config::default()
            };
            let want = reported.then_some(ip);
            assert_eq!(saved_external_ip(&base), want, "{was:?} then {now:?}");
        }
        // No state, or none kept: nothing to report.
        assert_eq!(saved_external_ip(&dht::Config::default()), None);
    }

    /// X-vpn-bind-worker, fail closed: a crawl interface whose sockets
    /// can't be pinned (a probe that wrongly says it's up: Linux has no
    /// such device, Windows no index for it, other platforms pin nothing)
    /// starts no node. The guard is held down as `bind_failed` through the
    /// retries, and the bootstrap node, on loopback, never hears a packet.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_interface_that_cant_be_pinned_holds_the_crawl_and_sends_nothing() {
        let bootstrap = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        bootstrap.set_nonblocking(true).unwrap();
        let guard = Guard::with_probe(Interface::parse("lsnone0").unwrap(), |_| {
            Ok(Link {
                index: None,
                addrs: vec!["127.0.0.1".parse().unwrap()],
            })
        });
        assert!(guard.state().is_up(), "the probe says it's up");
        let base = dht::Config {
            bind: vec!["0.0.0.0:0".parse().unwrap()],
            bootstrap: vec![bootstrap.local_addr().unwrap().to_string()],
            state_path: None,
            allow_private: true,
            guard: Some(guard.clone()),
            ..dht::Config::default()
        };
        let shard = ShardSpec::new(0..256, 0xff).unwrap();
        let (want_tx, want) = watch::channel(run_on(shard));
        let (finds, _rx) = mpsc::channel(4);
        let (_requests, req_rx) = mpsc::channel(4);
        let counts = Arc::new(DhtCounts::default());
        let (task, running) = spawn(base, want, finds, req_rx, counts.clone(), LINGER);
        // The first start and one retry after the back-off.
        until("two refused starts", || {
            let n = counts.start_failures.load(Ordering::Relaxed);
            (n >= 2, n)
        })
        .await;
        assert_eq!(guard.state(), State::Down(Down::BindFailed));
        assert_eq!(counts.starts.load(Ordering::Relaxed), 0);
        assert!(running.borrow().is_none());
        let mut buf = [0u8; 2048];
        let heard = bootstrap.recv_from(&mut buf);
        assert!(
            heard
                .as_ref()
                .is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock),
            "a packet went out unpinned: {heard:?}"
        );
        // Nothing to start any more: the hold ends with it.
        want_tx.send_replace(Desired::Stop);
        until("the hold released", || {
            let s = guard.state();
            (s.is_up(), s)
        })
        .await;
        drop(want_tx);
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("the task ends with its sender")
            .unwrap();
    }

    /// X-vpn-bind-worker: a node pinned to the crawl interface (loopback
    /// here) starts only while it's up, reaches its bootstrap node through
    /// it, stops when it goes, and starts again on fresh sockets when it's
    /// back. Never a node, so never a packet, while it's down.
    #[cfg(any(target_os = "linux", windows))]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_pinned_node_follows_the_interface_down_and_back() {
        let bootstrap = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let (guard, on) = switched(false);
        let base = dht::Config {
            bind: vec!["0.0.0.0:0".parse().unwrap()],
            bootstrap: vec![bootstrap.local_addr().unwrap().to_string()],
            state_path: None,
            allow_private: true,
            guard: Some(guard.clone()),
            ..dht::Config::default()
        };
        let shard = ShardSpec::new(0..256, 0xff).unwrap();
        let (_want_tx, want) = watch::channel(run_on(shard));
        let (finds, _rx) = mpsc::channel(64);
        let (_requests, req_rx) = mpsc::channel(4);
        let counts = Arc::new(DhtCounts::default());
        let (_task, mut running) = spawn(base, want, finds, req_rx, counts.clone(), LINGER);
        // Down: waiting, not failing.
        assert!(running.borrow().is_none());
        assert_eq!(counts.start_failures.load(Ordering::Relaxed), 0);
        switch(&guard, &on, true).await;
        tokio::time::timeout(
            Duration::from_secs(20),
            running.wait_for(|r| *r == Some(shard)),
        )
        .await
        .expect("a node once the interface is up")
        .unwrap();
        // That its sockets went through the pin is `lodestar_dht`'s own
        // test (`vpn_bind`): `iface::pins()` is one count for the whole
        // process, which another test's pin would raise too.
        // Its first queries reach the bootstrap node through the interface.
        let mut buf = [0u8; 2048];
        tokio::time::timeout(Duration::from_secs(10), bootstrap.recv_from(&mut buf))
            .await
            .expect("the pinned node reached its bootstrap node")
            .unwrap();
        switch(&guard, &on, false).await;
        tokio::time::timeout(Duration::from_secs(20), running.wait_for(Option::is_none))
            .await
            .expect("the node stops when the interface goes")
            .unwrap();
        assert_eq!(counts.stops.load(Ordering::Relaxed), 1);
        switch(&guard, &on, true).await;
        tokio::time::timeout(
            Duration::from_secs(20),
            running.wait_for(|r| *r == Some(shard)),
        )
        .await
        .expect("a fresh node once it's back")
        .unwrap();
        assert_eq!(counts.starts.load(Ordering::Relaxed), 2);
        assert_eq!(counts.start_failures.load(Ordering::Relaxed), 0);
    }

    /// With no node, a pool request is refused at once (its admission
    /// closes), never held; and a closed `want` ends the task.
    #[tokio::test]
    async fn a_request_with_no_node_is_refused() {
        let (want_tx, want) = watch::channel(Desired::Stop);
        let (finds, _rx) = mpsc::channel(4);
        let (requests, req_rx) = mpsc::channel(4);
        let counts = Arc::new(DhtCounts::default());
        let (task, running) = spawn(
            dht::Config::default(),
            want,
            finds,
            req_rx,
            counts.clone(),
            LINGER,
        );
        let (admit, admitted) = oneshot::channel();
        requests
            .send(PeerRequest {
                key: InfoHash([7; 20]),
                admit,
                session: None,
                permit: None,
                ask: None,
            })
            .await
            .unwrap();
        assert!(admitted.await.is_err(), "refused: the admission closed");
        assert_eq!(counts.refused.load(Ordering::Relaxed), 1);
        assert!(running.borrow().is_none());
        drop(want_tx);
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("the task ends with its sender")
            .unwrap();
    }

    /// X-capacity-source-by-pool-reason: the worker's `forward` hands the
    /// pool's reason to its node. A node on loopback with no bootstrap and
    /// an hour's tick keeps what it admits queued, so its slots fill; the
    /// refusal past them must count under the pool's own ask, never
    /// `other`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn forward_passes_the_pools_reason_to_the_node() {
        use lodestar_sources::pool::{AskClass, AskKind, PoolAsk};
        let base = dht::Config {
            bind: vec!["127.0.0.1:0".parse().unwrap()],
            bootstrap: Vec::new(),
            state_path: None,
            allow_private: true,
            tick: Duration::from_secs(3600),
            ..dht::Config::default()
        };
        let (tx, harvests) = mpsc::channel(HARVEST_QUEUE);
        let node = Node::start(base.clone(), Some(tx)).await.unwrap();
        let (finds, _finds_rx) = mpsc::channel(4);
        let (running, _running_rx) = watch::channel(None);
        let counts = Arc::new(DhtCounts::default());
        let want = Want {
            shard: ShardSpec::new(0..128, 0xff).unwrap(),
            intensity: Intensity::Balanced,
            sample_scale: 1,
        };
        let mut driver = Driver {
            base,
            linger: LINGER,
            finds,
            counts: counts.clone(),
            running,
            node: Some(Live {
                node,
                want,
                harvests,
                linger: None,
                started: Instant::now(),
                generation: None,
            }),
            failing: None,
            held: false,
        };
        let ask = PoolAsk {
            kind: AskKind::Arrival,
            class: AskClass::Hinted,
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        // Admitted lookups stay held so their slots stay taken.
        let mut held = Vec::new();
        let mut refused = false;
        for _ in 0..4 * dht::PEER_REQUEST_CAPACITY {
            let (admit, admitted) = oneshot::channel();
            driver.forward(PeerRequest {
                key: InfoHash([9; 20]),
                admit,
                session: None,
                permit: None,
                ask: Some(ask),
            });
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match tokio::time::timeout(left, admitted).await {
                Ok(Ok(Some(lookup))) => held.push(lookup),
                Ok(Ok(None) | Err(_)) => {
                    refused = true;
                    break;
                }
                Err(_) => panic!("no answer from the node"),
            }
        }
        assert!(refused, "the node's slots never filled");
        let live = driver.node.as_ref().expect("a node");
        let snap = live.node.stats();
        assert_eq!(snap.peer_rejected_capacity, 1, "{snap:?}");
        let mut want = [0; dht::Ask::ALL.len()];
        want[lodestar_pipeline::DhtSource::node_ask(Some(ask)).index()] = 1;
        assert_eq!(snap.peer_capacity_rejections_by_ask, want);
        assert_eq!(counts.refused.load(Ordering::Relaxed), 0);
        drop(held);
        driver.stop().await;
    }

    #[test]
    fn a_node_that_keeps_stopping_backs_off() {
        let short = Duration::from_secs(5);
        assert_eq!(next_step(None, short), RETRY_FIRST);
        let mut step = None;
        let mut seen = Vec::new();
        for _ in 0..8 {
            let s = next_step(step, short);
            seen.push(s.as_secs());
            step = Some(s);
        }
        assert_eq!(seen, [1, 2, 4, 8, 16, 32, 60, 60], "doubles to the cap");
        // One that ran a minute or more starts the back-off over.
        assert_eq!(next_step(Some(RETRY_MAX), RETRY_MAX), RETRY_FIRST);
    }

    #[test]
    fn a_v4_mapped_address_is_kept_as_v4_and_private_ones_are_not() {
        let c = DhtCounts::default();
        c.set_external_ip(Some("::ffff:81.2.69.7".parse().unwrap()));
        assert_eq!(c.external_ip(), Some("81.2.69.7".parse().unwrap()));
        // A private vote, or none, keeps the last public address.
        c.set_external_ip(Some("10.0.0.2".parse().unwrap()));
        c.set_external_ip(None);
        assert_eq!(c.external_ip(), Some("81.2.69.7".parse().unwrap()));
        for ip in ["100.64.1.1", "127.0.0.1", "::ffff:192.168.1.1"] {
            let fresh = DhtCounts::default();
            fresh.set_external_ip(Some(ip.parse().unwrap()));
            assert_eq!(fresh.external_ip(), None, "{ip}");
        }
    }

    /// A taken port: the start fails (counted, retried after the back-off)
    /// and the node starts once the port is free.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_bind_is_retried_until_it_works() {
        let held = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = held.local_addr().unwrap();
        let base = dht::Config {
            bind: vec![addr],
            bootstrap: Vec::new(),
            state_path: None,
            allow_private: true,
            ..dht::Config::default()
        };
        let shard = ShardSpec::new(0..128, 0xff).unwrap();
        let (_want_tx, want) = watch::channel(Desired::Run(Want {
            shard,
            intensity: Intensity::Balanced,
            sample_scale: 1,
        }));
        let (finds, _rx) = mpsc::channel(4);
        let (_requests, req_rx) = mpsc::channel(4);
        let counts = Arc::new(DhtCounts::default());
        let (_task, mut running) = spawn(base, want, finds, req_rx, counts.clone(), LINGER);
        let deadline = Duration::from_secs(20);
        let start = Instant::now();
        while counts.start_failures.load(Ordering::Relaxed) == 0 {
            assert!(start.elapsed() < deadline, "no failed start");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(running.borrow().is_none());
        drop(held);
        tokio::time::timeout(deadline, running.wait_for(|r| *r == Some(shard)))
            .await
            .expect("started once the port was free")
            .unwrap();
        assert!(counts.starts.load(Ordering::Relaxed) == 1);
    }

    /// What a worker node's answer to one query carried, owned.
    #[derive(Debug, Default)]
    struct Answer {
        values: Vec<std::net::SocketAddr>,
        token: Option<Vec<u8>>,
        blooms: bool,
        samples: Option<usize>,
        num: Option<u32>,
    }

    /// A loopback peer that queries a worker's node over KRPC.
    struct Asker {
        sock: tokio::net::UdpSocket,
        to: std::net::SocketAddr,
        tid: u16,
    }

    impl Asker {
        async fn new(to: std::net::SocketAddr) -> Asker {
            Asker {
                sock: tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap(),
                to,
                tid: 0,
            }
        }

        /// Sends `method`; the reply with its transaction id. The node's own
        /// queries to us (its verification ping) are answered meanwhile, so
        /// this peer counts as one that answered: a node that served would
        /// send it BEP 33 filters.
        async fn ask(&mut self, method: lodestar_dht::krpc::Method<'_>) -> Answer {
            use lodestar_dht::krpc::{self, Body, Message, Query};
            self.tid += 1;
            let tid = self.tid.to_be_bytes();
            let msg = Message {
                transaction_id: &tid,
                version: None,
                ip: None,
                read_only: false,
                body: Body::Query(Query {
                    id: lodestar_dht::NodeId([0x5a; 20]),
                    method,
                }),
            };
            self.sock.send_to(&msg.encode(), self.to).await.unwrap();
            let mut buf = vec![0u8; 4096];
            let answer = async {
                loop {
                    let (n, from) = self.sock.recv_from(&mut buf).await.unwrap();
                    let Ok(m) = krpc::parse(&buf[..n]) else {
                        continue;
                    };
                    if let Body::Query(_) = m.body {
                        let pong = Message {
                            transaction_id: m.transaction_id,
                            version: None,
                            ip: None,
                            read_only: false,
                            body: Body::Response(krpc::Response {
                                id: lodestar_dht::NodeId([0x5a; 20]),
                                ..krpc::Response::default()
                            }),
                        };
                        self.sock.send_to(&pong.encode(), from).await.unwrap();
                        continue;
                    }
                    let (Body::Response(r), true) = (m.body, m.transaction_id == tid) else {
                        continue;
                    };
                    return Answer {
                        values: r.values,
                        token: r.token.map(<[u8]>::to_vec),
                        blooms: r.seeds_bloom.is_some() || r.peers_bloom.is_some(),
                        samples: r.samples.map(|s| s.len()),
                        num: r.num,
                    };
                }
            };
            tokio::time::timeout(Duration::from_secs(10), answer)
                .await
                .expect("an answer within 10 s")
        }

        fn get_peers(h: InfoHash) -> lodestar_dht::krpc::Method<'static> {
            lodestar_dht::krpc::Method::GetPeers {
                info_hash: h,
                want: Default::default(),
                scrape: true,
                noseed: false,
            }
        }

        /// Announces itself for `h` (a token first), then asks for `h`'s
        /// peers and for samples: what the node gives out.
        async fn announce_then_look(&mut self, h: InfoHash) -> (Answer, Answer) {
            let token = self.ask(Self::get_peers(h)).await.token.expect("a token");
            self.ask(lodestar_dht::krpc::Method::AnnouncePeer {
                info_hash: h,
                port: 6881,
                implied_port: false,
                token: &token,
                seed: true,
            })
            .await;
            let peers = self.ask(Self::get_peers(h)).await;
            let samples = self
                .ask(lodestar_dht::krpc::Method::SampleInfohashes {
                    target: lodestar_dht::NodeId([0x70; 20]),
                    want: Default::default(),
                })
                .await;
            (peers, samples)
        }
    }

    /// Gives out nothing: no peers or filters for `h`, but nodes' worth
    /// of an answer and a token, and no samples.
    fn serves_nothing_for(peers: &Answer, samples: &Answer) {
        assert!(peers.values.is_empty(), "no peers: {peers:?}");
        assert!(!peers.blooms, "no BEP 33 filters: {peers:?}");
        assert!(peers.token.is_some(), "still answers as a node");
        assert_eq!(samples.samples, Some(0), "no samples: {samples:?}");
        assert_eq!(samples.num, Some(0));
    }

    /// A worker's DHT task on a loopback port of its own, running `shard`.
    struct OnLoopback {
        want: watch::Sender<Desired>,
        running: Running,
        found: mpsc::Receiver<Found>,
        counts: Arc<DhtCounts>,
        addr: std::net::SocketAddr,
        _task: tokio::task::JoinHandle<()>,
    }

    impl OnLoopback {
        async fn start(base: dht::Config, shard: ShardSpec) -> OnLoopback {
            let addr = std::net::UdpSocket::bind("127.0.0.1:0")
                .unwrap()
                .local_addr()
                .unwrap();
            let base = dht::Config {
                bind: vec![addr],
                bootstrap: Vec::new(),
                state_path: None,
                allow_private: true,
                ..base
            };
            let (want, rx) = watch::channel(Desired::Stop);
            let (finds, found) = mpsc::channel(64);
            let (_requests, req_rx) = mpsc::channel(4);
            let counts = Arc::new(DhtCounts::default());
            let (task, running) = spawn(base, rx, finds, req_rx, counts.clone(), LINGER);
            let mut n = OnLoopback {
                want,
                running,
                found,
                counts,
                addr,
                _task: task,
            };
            n.run(shard).await;
            n
        }

        async fn run(&mut self, shard: ShardSpec) {
            self.want.send_replace(Desired::Run(Want {
                shard,
                intensity: Intensity::Balanced,
                sample_scale: 1,
            }));
            tokio::time::timeout(
                Duration::from_secs(20),
                self.running.wait_for(|r| *r == Some(shard)),
            )
            .await
            .expect("the node runs")
            .unwrap();
        }

        /// The next find of `h`, within 10 s.
        async fn found(&mut self, h: InfoHash) -> Found {
            let wait = async {
                loop {
                    let f = self.found.recv().await.expect("the finds stay open");
                    if f.key == h {
                        return f;
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(10), wait)
                .await
                .expect("found within 10 s")
        }
    }

    fn key(i: u8) -> InfoHash {
        InfoHash([i; 20])
    }

    /// S4-09: a worker's node gives out nothing it stores, from its first
    /// start: after a peer announces a hash to it, asking for that hash's
    /// peers gets nodes and a token but no peers or filters, and its
    /// samples are empty. What it learns still reaches the claims: the
    /// announce and the get_peers each as a find of their own.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_worker_node_follows_the_policy() {
        let shard = ShardSpec::new(0..256, 0xff).unwrap();
        let mut n = OnLoopback::start(dht::Config::default(), shard).await;
        let mut peer = Asker::new(n.addr).await;
        let (peers, samples) = peer.announce_then_look(key(1)).await;
        serves_nothing_for(&peers, &samples);
        // The first get_peers was a passive find, the announce another.
        let first = n.found(key(1)).await;
        assert_eq!(first.strategy, strategy::GET_PEERS);
        let announced = n.found(key(1)).await;
        assert_eq!(announced.strategy, strategy::ANNOUNCE);
        assert_eq!(announced.peers.len(), 1, "with the announcing peer");
        // A get_peers for a hash it never saw: found too, nothing given.
        let other = peer.ask(Asker::get_peers(key(2))).await;
        assert!(other.values.is_empty() && other.token.is_some());
        assert_eq!(n.found(key(2)).await.strategy, strategy::GET_PEERS);
    }

    /// The same after the node is restarted for a new shard, and while it
    /// is paused.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_worker_node_follows_the_policy_across_restarts_and_while_paused() {
        let mut n = OnLoopback::start(
            dht::Config::default(),
            ShardSpec::new(0..128, 0xff).unwrap(),
        )
        .await;
        // A new shard: a new node on the same port.
        n.run(ShardSpec::new(128..256, 0xff).unwrap()).await;
        assert_eq!(n.counts.starts.load(Ordering::Relaxed), 2);
        let mut peer = Asker::new(n.addr).await;
        let (peers, samples) = peer.announce_then_look(key(3)).await;
        serves_nothing_for(&peers, &samples);
        // Paused (as for a lost session): the node lingers, and still answers
        // with nothing it stored. (The counter moves as the pause is sent,
        // so the ask can reach the node just before it pauses; the answer is
        // the same either way, since a pause doesn't change what it serves.)
        n.want.send_replace(Desired::Pause);
        let start = Instant::now();
        while n.counts.pauses.load(Ordering::Relaxed) == 0 {
            assert!(start.elapsed() < Duration::from_secs(10), "paused");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let paused = peer.ask(Asker::get_peers(key(3))).await;
        assert!(paused.values.is_empty() && !paused.blooms, "{paused:?}");
        assert!(paused.token.is_some());
    }

    /// No base can turn the policy off: one that carries a filter of its
    /// own (here, one that holds nothing) is overridden.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_worker_nodes_policy_overrides_its_base() {
        let base = dht::Config {
            held: Some(dht::HeldFilter::new(|_| false)),
            ..dht::Config::default()
        };
        let n = OnLoopback::start(base, ShardSpec::new(0..256, 0xff).unwrap()).await;
        let mut peer = Asker::new(n.addr).await;
        let (peers, samples) = peer.announce_then_look(key(4)).await;
        serves_nothing_for(&peers, &samples);
    }

    #[test]
    fn intensities_map_one_to_one() {
        assert_eq!(dht_intensity(Intensity::Low), dht::Intensity::Low);
        assert_eq!(dht_intensity(Intensity::Balanced), dht::Intensity::Balanced);
        assert_eq!(
            dht_intensity(Intensity::Aggressive),
            dht::Intensity::Aggressive
        );
    }
}
