//! The fleet's shares: politeness, failover and companions.
//!
//! **What 1.0 has instead of §19.8's wording.** No source plugin runs on a
//! worker in v1, so there's no per-host token lease (PL-2), no singleton
//! to fail over and no companion rule (PL-3), all 1.1. What's shared is
//! what a remote peer sees of one public address, and what moves when a
//! worker goes is its DHT shard. So this checks:
//! - **politeness:** the members behind one address together get at most
//!   one install's connections to any peer IP and its BEP 51 rate;
//! - **failover:** a worker that's gone keeps its share until its last dials
//!   must have ended, 19 s after it was last heard from, and not past the
//!   next tick, and the others then cover the whole keyspace;
//! - **companions:** what a worker claims to have changes nothing it's
//!   given, and an assignment is the 56 bytes that have no field for a
//!   plugin.
//!
//! The planner, its members, the server's snapshot and the wire are the
//! real ones. `Placement`, which joins them in `serve`, is in the binary,
//! where a test here can't link it.
//!
//! **Not seen here:** when a worker stops dialling (`lodestar_cluster`'s
//! `cutoff`, and the worker's runtime).

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lodestar_cluster::assign::Assignment;
use lodestar_cluster::placement::{Membership, Planner, Share};
use lodestar_cluster::proto::{Capabilities, Hello, ToWorker};
use lodestar_cluster::{
    Clock, Credentials, Joining, WorkerConfig, WorkerEvent, WorkerId, WorkerSession, connect, join,
};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::chaos::plan::{Cut, Rng};
use super::chaos::relay::Relay;
use super::chaos::{DEADLINE, wait_until};
use super::{Base, ensure, lock};

/// §19.2: a heartbeat every 5 s, and a session silent for three is closed.
/// Its share is kept longer: 10 s until the worker stops dialling, 8 s for
/// the last dial and 1 s for a late timer.
const BEAT: Duration = Duration::from_secs(5);
const SESSION_MS: i64 = 15_000;
const SHARE_MS: i64 = 19_000;

/// One install's connections to a peer IP, and an assignment's bytes: what
/// they must be, not what the code says.
const PER_PEER_IP: u32 = 2;
const ASSIGNMENT_LEN: usize = 56;

/// Steps after the first two joins.
const STEPS: usize = 14;
const MOST: usize = 7;

pub const STEP_NAMES: [&str; 8] = [
    "join", "drop", "return", "cut off", "move", "pause", "drain", "restart",
];
/// Public addresses, the coordinator's first.
const PLACES: u8 = 3;

fn place(n: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(81, 2, 69, 10 + n))
}

fn remotes() -> impl Iterator<Item = IpAddr> {
    (0..64).map(|n| IpAddr::V4(Ipv4Addr::new(93, 184, 216, n)))
}

/// What a worker says of its address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Says {
    Its,
    Nothing,
    /// Its own and another's: it may leave through either.
    Two(u8),
}

fn says(rng: &mut Rng) -> Says {
    match rng.below(8) {
        0 => Says::Nothing,
        1 => Says::Two(rng.below(usize::from(PLACES)) as u8),
        _ => Says::Its,
    }
}

/// What a worker has been given, as it applies it (WK-10b): the first
/// assignment of a session, then only newer ones.
#[derive(Default)]
struct Given {
    assignment: Option<Assignment>,
    fresh: bool,
    wrong: Vec<String>,
    ended: bool,
}

type Beat = oneshot::Sender<bool>;

struct Node {
    id: WorkerId,
    creds: Credentials,
    relay: Relay,
    /// Where it really is.
    at: u8,
    says: Says,
    companions: u64,
    given: Arc<Mutex<Given>>,
    live: Option<(mpsc::Sender<Beat>, JoinHandle<()>)>,
    /// Base time of its last heartbeat (or session start), and whether
    /// it's paused or draining.
    heard: i64,
    paused: bool,
    draining: bool,
    /// It hasn't reported in since the coordinator's restart.
    unheard: bool,
}

impl Node {
    /// It runs no DHT.
    fn resting(&self) -> bool {
        self.paused || self.draining
    }
}

async fn listen(mut s: WorkerSession, given: Arc<Mutex<Given>>, mut beats: mpsc::Receiver<Beat>) {
    loop {
        tokio::select! {
            e = s.next_event() => match e {
                Some(WorkerEvent::Assign(a)) => {
                    let mut g = lock(&given);
                    match Assignment::from_message(&a) {
                        // The server's empty greeting.
                        Ok(None) => {}
                        Ok(Some(new)) => {
                            if a.payload.len() != ASSIGNMENT_LEN || new.encode() != Some(a.payload) {
                                g.wrong.push(format!("an assignment with more in it: {new:?}"));
                            }
                            let old = g.assignment.map_or(0, |o| o.revision);
                            if g.fresh || new.revision > old {
                                if new.revision < old {
                                    g.wrong.push(format!("revision {} after {old}", new.revision));
                                }
                                g.assignment = Some(new);
                                g.fresh = false;
                            }
                        }
                        Err(e) => g.wrong.push(format!("a refused assignment: {e:?}")),
                    }
                }
                Some(WorkerEvent::Ended(_)) | None => break,
                Some(_) => {}
            },
            Some(tx) = beats.recv() => {
                let _ = tx.send(s.heartbeat().await.is_ok());
            }
        }
    }
    lock(&given).ended = true;
}

/// What a passing run saw.
#[derive(Debug, Default)]
pub struct Report {
    pub steps: BTreeSet<&'static str>,
    pub plans: usize,
    /// The most members one address had.
    pub most_shared: usize,
    /// Each plan, for comparing two runs: the coordinator's share, and
    /// each worker's whole assignment but its revision.
    trace: Vec<(Share, Vec<Assignment>)>,
}

struct Fleet {
    base: Base,
    members: Membership,
    /// The base clock's start on the machine's.
    began: (Instant, i64),
    nodes: Vec<Node>,
    claims: bool,
    report: Report,
}

impl Fleet {
    fn members(base: &Base) -> Membership {
        // Numbered from the clock, as `Placement` does.
        let mut p = Planner::starting_at(true, u64::try_from(base.clock.now_ms()).expect("now"));
        p.set_coordinator_ips(vec![place(0)]);
        Membership::new(p)
    }

    /// The base clock's time.
    fn now(&self) -> Instant {
        let ms = self.base.clock.now_ms() - self.began.1;
        self.began.0 + Duration::from_millis(u64::try_from(ms).expect("forward"))
    }

    async fn join(&mut self, at: u8, says: Says, companions: u64) -> Result<(), String> {
        let i = self.nodes.len();
        let relay = Relay::start(self.base.coord().addr).await;
        let joining = Joining::new(self.base.token(&format!("fleet-{i}")).await)
            .map_err(|e| format!("a joining key: {e}"))?;
        let creds = join(
            &relay.addr.to_string(),
            joining,
            self.base.clock.clone(),
            DEADLINE,
        )
        .await
        .map_err(|e| format!("a join: {e:?}"))?;
        self.nodes.push(Node {
            id: creds.worker(),
            creds,
            relay,
            at,
            says,
            companions: if self.claims { companions } else { 0 },
            given: Arc::default(),
            live: None,
            heard: 0,
            paused: false,
            draining: false,
            unheard: false,
        });
        self.connect(i).await
    }

    async fn connect(&mut self, i: usize) -> Result<(), String> {
        let clock: Arc<dyn Clock> = self.base.clock.clone();
        let n = &mut self.nodes[i];
        let link = connect(&n.relay.addr.to_string(), &n.creds, clock.clone(), DEADLINE)
            .await
            .map_err(|e| format!("node {i}'s connection: {e:?}"))?;
        let external_ips = match n.says {
            Says::Its => vec![place(n.at)],
            Says::Nothing => vec![],
            Says::Two(other) => vec![place(n.at), place(other)],
        };
        let hello = Hello::new(
            n.id.0,
            Capabilities {
                external_ips,
                companions: n.companions,
                ..Capabilities::default()
            },
        );
        let config = WorkerConfig {
            auto_heartbeat: false,
            ..WorkerConfig::default()
        };
        let session = WorkerSession::start(link, hello, clock, config)
            .await
            .map_err(|e| format!("node {i}'s welcome: {e:?}"))?;
        {
            let mut g = lock(&n.given);
            (g.fresh, g.ended) = (true, false);
        }
        let (tx, rx) = mpsc::channel(4);
        n.live = Some((tx, tokio::spawn(listen(session, n.given.clone(), rx))));
        (n.heard, n.unheard) = (self.base.clock.now_ms(), false);
        Ok(())
    }

    async fn beat(&mut self, i: usize) -> Result<(), String> {
        let n = &mut self.nodes[i];
        let Some((beats, _)) = &n.live else {
            return Ok(());
        };
        let (tx, rx) = oneshot::channel();
        let sent = beats.send(tx).await.is_ok();
        ensure(sent && rx.await.unwrap_or(false), || {
            format!("node {i}'s heartbeat failed")
        })?;
        n.heard = self.base.clock.now_ms();
        Ok(())
    }

    /// Its connection drops, and the coordinator sees it.
    async fn drop_link(&mut self, i: usize) -> Result<(), String> {
        let n = &mut self.nodes[i];
        if let Some((_, task)) = n.live.take() {
            task.abort();
        }
        n.relay.sever();
        n.relay.heal();
        let (server, id) = (self.base.server().clone(), n.id);
        wait_until("the coordinator to see it gone", DEADLINE, || {
            let on = (server.snapshot().workers.iter()).any(|w| w.worker == id && w.connected);
            (!on, on)
        })
        .await
        .map(drop)
    }

    /// `Placement::sync`: the server's connected workers become the
    /// planner's members, and each member's assignment is queued to it.
    fn sync(&mut self) {
        let fleet = self.base.server().snapshot();
        let after = Duration::from_millis(SHARE_MS as u64);
        let (_, refused) = self.members.update(&fleet.workers, self.now(), after);
        assert!(refused.is_empty(), "there's room for {MOST}");
        for w in self.members.planner.workers() {
            let a = self.members.planner.assignment(w).expect("a member's");
            let msg = a.to_message().expect("a valid assignment");
            // A full queue is retried by the next sync.
            let _ = self.base.server().send(w, ToWorker::Assign(msg));
        }
    }

    /// The plan holds: one install per address, one keyspace, no gaps.
    fn check(&mut self) -> Result<(), String> {
        // Each with every address it may be seen from.
        let mut members: Vec<(Vec<u8>, u32, Share)> =
            vec![(vec![0], 0, self.members.planner.coordinator())];
        for n in &self.nodes {
            let Some(a) = self.members.planner.assignment(n.id) else {
                continue;
            };
            ensure(a.fetch && a.prepare, || format!("{a:?} runs no fetch"))?;
            // Every other worker has a part: there are never more than 8
            // members, the most that run the DHT behind one address.
            // One counted after a restart and not back yet has a part too.
            let resting = n.resting() && !n.unheard;
            ensure(resting != a.dht.is_some(), || {
                format!(
                    "{:?} (resting: {}) has the share {:?}",
                    n.id,
                    n.resting(),
                    a.dht
                )
            })?;
            let share = Share {
                dht: a.dht,
                politeness: a.politeness,
            };
            let places = match n.says {
                Says::Two(other) => vec![n.at, other],
                Says::Its | Says::Nothing => vec![n.at],
            };
            members.push((places, n.id.0, share));
        }
        let mut walked = [0u8; 256];
        for (_, _, s) in &members {
            for p in s.dht.iter().flat_map(|d| d.prefixes()) {
                walked[usize::from(p)] += 1;
            }
        }
        ensure(walked.iter().all(|n| *n == 1), || {
            let odd = walked.iter().filter(|n| **n != 1).count();
            format!("{odd} DHT prefixes not walked exactly once: {members:?}")
        })?;
        // Workers whose addresses overlap share one install's connections
        // between them, so one address may have none to some peer.
        for ip in remotes() {
            let reached = (members.iter()).any(|m| m.2.politeness.connections_to(ip) > 0);
            ensure(reached, || {
                format!("nobody may connect to {ip}: {members:?}")
            })?;
        }
        for at in 0..PLACES {
            let here: Vec<&Share> = (members.iter())
                .filter(|m| m.0.contains(&at))
                .map(|m| &m.2)
                .collect();
            self.report.most_shared = self.report.most_shared.max(here.len());
            for ip in remotes() {
                let open: u32 = (here.iter())
                    .map(|s| u32::from(s.politeness.connections_to(ip)))
                    .sum();
                ensure(open <= PER_PEER_IP, || {
                    format!("{open} connections to {ip} from {}: {here:?}", place(at))
                })?;
            }
            let dht = || here.iter().filter(|s| s.dht.is_some());
            let rate: f64 = dht()
                .map(|s| 1.0 / f64::from(s.politeness.bep51_interval_scale))
                .sum();
            ensure(rate <= 1.0 + 1e-9, || {
                format!("a BEP 51 rate of {rate} from {}: {here:?}", place(at))
            })?;
            let mut slots = 0u8;
            for s in dht().filter_map(|s| s.dht) {
                ensure(slots & s.id_slots() == 0, || {
                    format!("two members of {} share an id slot", place(at))
                })?;
                slots |= s.id_slots();
            }
        }
        self.report.plans += 1;
        let given = (self.nodes.iter())
            .filter_map(|n| self.members.planner.assignment(n.id))
            .map(|a| Assignment { revision: 0, ..*a })
            .collect();
        self.report.trace.push((members[0].2, given));
        Ok(())
    }

    /// Every worker that can be reached has exactly its part of the plan.
    async fn delivered(&self) -> Result<(), String> {
        for n in self
            .nodes
            .iter()
            .filter(|n| n.live.is_some() && !n.relay.is_cut())
        {
            let want = self.members.planner.assignment(n.id).copied();
            let given = n.given.clone();
            wait_until("its assignment to arrive", DEADLINE, || {
                let g = lock(&given);
                let there = g.assignment == want && want.is_some();
                (there || g.ended, (g.assignment, want))
            })
            .await?;
            let (wrong, ended) = {
                let g = lock(&given);
                (g.wrong.clone(), g.ended)
            };
            ensure(!ended, || format!("{:?}'s session ended", n.id))?;
            ensure(wrong.is_empty(), || format!("{:?}: {wrong:?}", n.id))?;
        }
        Ok(())
    }

    async fn settle(&mut self) -> Result<(), String> {
        self.sync();
        self.check()?;
        self.delivered().await
    }

    fn live(&self) -> Vec<usize> {
        (0..self.nodes.len())
            .filter(|&i| self.nodes[i].live.is_some())
            .collect()
    }

    /// Cut off, silently: its session ends once its last heartbeat is 15 s
    /// old, and it's a member until 19 s; both at the first tick after.
    async fn fail_over(&mut self, i: usize, cut: Cut) -> Result<(), String> {
        // Whether or not it had heard of the plan, it has now.
        self.beat(i).await?;
        // `serve` looks every second; the steps below are longer.
        self.settle().await?;
        self.nodes[i].relay.cut(cut);
        let id = self.nodes[i].id;
        for _ in 0..5 {
            self.base.clock.advance(BEAT);
            for j in self.live() {
                if j != i {
                    self.beat(j).await?;
                }
            }
            self.base.server().tick().await;
            self.settle().await?;
            let silent = self.base.clock.now_ms() - self.nodes[i].heard;
            let member = self.members.planner.is_member(id);
            let connected = (self.base.server().snapshot().workers.iter())
                .any(|w| w.worker == id && w.connected);
            ensure(connected == (silent <= SESSION_MS), || {
                format!("{id:?}, silent for {silent} ms, connected: {connected}")
            })?;
            ensure(member == (silent < SHARE_MS), || {
                format!("{id:?}, silent for {silent} ms, is a member: {member}")
            })?;
            if !member {
                return self.drop_link(i).await;
            }
        }
        Err(format!("{id:?} was never dropped"))
    }

    async fn step(&mut self, rng: &mut Rng) -> Result<(), String> {
        let live = self.live();
        let down: Vec<usize> = (0..self.nodes.len())
            .filter(|i| !live.contains(i))
            .collect();
        let pick = |rng: &mut Rng, of: &[usize]| of[rng.below(of.len())];
        let at = |rng: &mut Rng| rng.below(usize::from(PLACES)) as u8;
        let name = match rng.below(9) {
            0 | 1 if self.nodes.len() < MOST => {
                let (at, says) = (at(rng), says(rng));
                self.join(at, says, rng.next_u64()).await?;
                "join"
            }
            2 if !live.is_empty() => {
                self.drop_link(pick(rng, &live)).await?;
                "drop"
            }
            3 if !down.is_empty() => {
                self.connect(pick(rng, &down)).await?;
                "return"
            }
            4 if !live.is_empty() => {
                let cut = [Cut::Up, Cut::Down, Cut::Both][rng.below(3)];
                self.fail_over(pick(rng, &live), cut).await?;
                "cut off"
            }
            5 if !live.is_empty() => {
                // A new address comes with a new session.
                let i = pick(rng, &live);
                self.drop_link(i).await?;
                (self.nodes[i].at, self.nodes[i].says) = (at(rng), says(rng));
                self.connect(i).await?;
                "move"
            }
            6 if !live.is_empty() => {
                let i = pick(rng, &live);
                let id = self.nodes[i].id;
                let server = self.base.server();
                // A drain stands either way.
                let paused = self.nodes[i].paused;
                let done = if paused {
                    server.unpause(id)
                } else {
                    server.pause(id)
                };
                ensure(done, || format!("{id:?} (paused: {paused}): no change"))?;
                self.nodes[i].paused = !paused;
                "pause"
            }
            7 if !live.is_empty() => {
                let i = pick(rng, &live);
                ensure(self.base.server().drain(self.nodes[i].id), || {
                    "a drain refused".to_owned()
                })?;
                self.nodes[i].draining = true;
                "drain"
            }
            8 => {
                self.base.restart().await;
                self.members = Fleet::members(&self.base);
                let (now, after) = (self.now(), Duration::from_millis(SHARE_MS as u64));
                let all: Vec<WorkerId> = self.nodes.iter().map(|n| n.id).collect();
                self.members.expect(all, now, after);
                for n in &mut self.nodes {
                    n.unheard = true;
                }
                for i in 0..self.nodes.len() {
                    let to = self.base.coord().addr;
                    self.nodes[i].relay.retarget(to);
                    // A pause or drain is kept by `serve`, not the server.
                    (self.nodes[i].paused, self.nodes[i].draining) = (false, false);
                    if self.nodes[i].live.is_some() {
                        self.drop_link(i).await?;
                        self.connect(i).await?;
                    }
                }
                "restart"
            }
            _ => return Ok(()),
        };
        self.report.steps.insert(name);
        self.settle()
            .await
            .map_err(|e| format!("after a {name}: {e}"))
    }

    async fn run(seed: u64, claims: bool) -> Result<Report, String> {
        let base = Base::start(&format!("fleet-{seed:x}-{claims}"), &[]).await;
        let mut f = Fleet {
            members: Fleet::members(&base),
            began: (Instant::now(), base.clock.now_ms()),
            base,
            nodes: Vec::new(),
            claims,
            report: Report::default(),
        };
        let mut rng = Rng::new(seed);
        let out = async {
            // Two at the coordinator's own address, as behind one router.
            for _ in 0..2 {
                f.join(0, Says::Its, rng.next_u64()).await?;
                f.settle().await?;
            }
            for n in 0..STEPS {
                f.step(&mut rng)
                    .await
                    .map_err(|e| format!("step {n}: {e}"))?;
            }
            Ok(())
        }
        .await;
        for n in &mut f.nodes {
            if let Some((_, task)) = n.live.take() {
                task.abort();
            }
        }
        f.base.stop().await;
        out.map(|()| f.report)
            .map_err(|e: String| format!("fleet seed {seed:#x}: {e}"))
    }
}

/// One seed, with every worker claiming companions and then with none
/// doing so: the plans are the same.
pub async fn run(seed: u64) -> Result<Report, String> {
    let (with, without) = tokio::join!(Fleet::run(seed, true), Fleet::run(seed, false));
    let (with, without) = (with?, without?);
    ensure(with.trace == without.trace, || {
        format!("fleet seed {seed:#x}: claimed companions changed a plan")
    })?;
    Ok(with)
}
