//! The worker's connection to the coordinator, kept up for as long as it
//! runs (architecture §19.6, workers plan WK-2).
//!
//! - **Connect** over the cluster library's mutual-TLS WebSocket
//!   ([`Tcp`]), say `Hello`, and hand everything the session doesn't
//!   handle itself to the runtime ([`Work`]).
//! - **Reconnect** with capped exponential back-off and equal jitter
//!   ([`Backoff`]): 1 s, 2 s, 4 s … up to 2 minutes, each wait between half
//!   and all of that step. It resets once a session has lasted a minute. The wait itself
//!   is injected ([`Wait`]), so a test sees each one without waiting (the
//!   binary may not depend on tokio's `test-util`, which CI checks).
//! - **Renew** the certificate at half-life (or at once when `Welcome`
//!   says a CA is being rotated out), save the new credentials, then
//!   reconnect at once on them: the coordinator checks the certificate a
//!   session was opened with, so a session left on the old one would be
//!   stopped when that one expires.
//! - **Stop** on `Drain` (finish the runtime's leases, report them, say
//!   `Drained`), on `Stop(Revoked)` or an expired certificate (at once:
//!   the user must join again), on another major version, and on a local
//!   shutdown. Anything else ends in a reconnect.

use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::time::Duration;

use lodestar_cluster::proto::{
    Capabilities, HeldLease, Hello, MAX_OUTCOME_BATCH, OutcomeItem, ReconcileAnswer, RenewRefusal,
    StopReason,
};
use lodestar_cluster::{
    ClientError, Clock, Credentials, RENEW_MIN_INTERVAL_SECS, SessionHandle, WorkerConfig,
    WorkerEvent, WorkerLink, WorkerSession,
};

use super::Layout;

/// Where the worker's status lines go: stderr in the binary, a buffer in
/// tests. Every line is fixed text plus names, addresses and numbers;
/// never a token or a key.
pub type Report = Arc<dyn Fn(&str) + Send + Sync>;

/// How the worker dials the coordinator.
pub trait Connect: Send + Sync {
    fn link(
        &self,
        creds: &Credentials,
    ) -> impl Future<Output = Result<WorkerLink, ClientError>> + Send;
}

/// The cluster port over TCP, mutual TLS and the WebSocket upgrade.
#[derive(Debug, Clone)]
pub struct Tcp {
    /// `host:port`.
    pub addr: String,
    pub clock: Arc<dyn Clock>,
    pub within: Duration,
}

impl Connect for Tcp {
    fn link(
        &self,
        creds: &Credentials,
    ) -> impl Future<Output = Result<WorkerLink, ClientError>> + Send {
        lodestar_cluster::connect(&self.addr, creds, self.clock.clone(), self.within)
    }
}

/// What runs on the worker. WK-2's is [`Idle`]; WK-10 (`worker/runtime.rs`)
/// puts the DHT and the fetch pool behind it.
pub trait Work: Send {
    /// What `Hello` reports besides the cores, asked before each connect.
    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }
    /// Bumped when the work wants a fresh session (its public address
    /// changed, or a snapshot needs sending again): the session ends and
    /// connects again at once, with a new `Hello`. The work debounces it.
    fn reconnects(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        None
    }
    /// A session started: its handle for claims, reports and results, until
    /// [`disconnected`](Self::disconnected). Called before any of its
    /// events.
    fn connected(&mut self, _session: SessionHandle) {}
    /// The session ended; a new one may follow.
    fn disconnected(&mut self) {}
    /// Something the coordinator sent that the session doesn't handle
    /// itself: `Assign`, re-granted leases, hints, snapshots, …
    fn event(&mut self, event: WorkerEvent);
    /// A drain: take no new work, finish what's under way and return the
    /// outcomes to report. Leases left out go back to the coordinator with
    /// `Drained`, which re-grants them.
    fn drain(&mut self) -> impl Future<Output = Vec<OutcomeItem>> + Send;
    /// The worker's own lease count, when it wants it compared with the
    /// coordinator's (a spool replay has finished, WK-11); the session
    /// asks for a heartbeat and passes the answer to
    /// [`reconciled`](Self::reconciled).
    fn reconcile(&mut self) -> Option<u32> {
        None
    }
    /// The coordinator's lease count for this worker.
    fn reconciled(&mut self, _worker: u32, _coordinator: u32) {}
    /// Every lease the work still holds (keys held and results not yet
    /// committed), asked once on each new session (CLUSTER-01) and when
    /// the counts differed after a replay (WK-11b): the coordinator gives
    /// back the ones it has on record from earlier sessions that the list
    /// leaves out. `None`: no complete list now (asked again at the next
    /// upkeep while this session hasn't listed yet).
    fn holding(&mut self) -> Option<Vec<HeldLease>> {
        None
    }
    /// Whether the session should list once more: this session's first
    /// list named leases the work is done with, and the time a coordinator
    /// may need to write their results is over. [`holding`](Self::holding)
    /// leaves them out from then on.
    fn relist(&mut self) -> bool {
        false
    }
    /// The coordinator's answer to the list.
    fn listed(&mut self, _answer: ReconcileAnswer) {}
    /// A local stop with no session to hand work back on (CLUSTER-05):
    /// take no new work, finish what's under way and keep what's fetched
    /// for the next start (the spool). The session bounds it.
    fn stop(&mut self) -> impl Future<Output = ()> + Send {
        std::future::ready(())
    }
}

/// Which of a session's lists have been sent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Listed {
    first: bool,
    /// The second one ([`Work::relist`]), or none is to be sent.
    again: bool,
}

impl Listed {
    const NO_MORE: Listed = Listed {
        first: true,
        again: true,
    };
}

/// The idle runtime: connected, doing no work. The binary runs WK-10's
/// runtime; the session's tests use this.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Default)]
pub struct Idle;

impl Work for Idle {
    fn event(&mut self, _event: WorkerEvent) {}

    async fn drain(&mut self) -> Vec<OutcomeItem> {
        Vec::new()
    }
}

/// The next bump of a work's reconnect counter; never, without one or
/// once its sender is gone.
async fn changed(r: &mut Option<tokio::sync::watch::Receiver<u64>>) {
    if let Some(rx) = r
        && rx.changed().await.is_ok()
    {
        return;
    }
    std::future::pending().await
}

/// Why the worker stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The coordinator drained it.
    Drained,
    /// Stopped here (Ctrl-C, SIGTERM).
    Shutdown,
    /// Its certificate was revoked: join again.
    Revoked,
    /// Its certificate expired: join again.
    Expired,
    /// The coordinator speaks another major version: update.
    Outdated { coordinator_major: u16 },
    /// The coordinator says `Hello` named another worker than the
    /// certificate.
    IdentityMismatch,
    /// Another worker with the same credentials connected.
    Replaced,
}

/// What a session's end means: stop, or connect again.
fn exit_for(reason: StopReason) -> Option<Exit> {
    match reason {
        StopReason::Revoked => Some(Exit::Revoked),
        StopReason::VersionMismatch { coordinator_major } => {
            Some(Exit::Outdated { coordinator_major })
        }
        StopReason::IdentityMismatch => Some(Exit::IdentityMismatch),
        StopReason::Drained => Some(Exit::Drained),
        StopReason::Replaced => Some(Exit::Replaced),
        StopReason::Protocol | StopReason::HeartbeatTimeout | StopReason::Shutdown => None,
    }
}

/// Capped exponential back-off with equal jitter.
#[derive(Debug, Clone)]
pub struct Backoff {
    base: Duration,
    cap: Duration,
    attempt: u32,
}

impl Backoff {
    pub fn new(base: Duration, cap: Duration) -> Backoff {
        Backoff {
            base: base.max(Duration::from_millis(1)),
            cap: cap.max(base),
            attempt: 0,
        }
    }

    /// The next wait: the step `min(cap, base · 2^n)`, of which the first
    /// half is fixed and the second scaled by `jitter` (any `u64`, so a
    /// random one spreads it evenly).
    pub fn next(&mut self, jitter: u64) -> Duration {
        let step = self
            .base
            .saturating_mul(1u32 << self.attempt.min(20))
            .min(self.cap);
        self.attempt = self.attempt.saturating_add(1);
        let half = step / 2;
        let spread = u64::try_from((step - half).as_millis()).unwrap_or(u64::MAX);
        half + Duration::from_millis(if spread == 0 {
            0
        } else {
            jitter % (spread + 1)
        })
    }

    pub fn reset(&mut self) {
        self.attempt = 0;
    }
}

/// How the worker waits between attempts: [`sleep`] in the binary.
pub type Wait = Arc<dyn Fn(Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// A real wait.
pub fn sleep() -> Wait {
    Arc::new(|d| Box::pin(tokio::time::sleep(d)))
}

/// A random `u64` for the jitter (0 if the system's source fails: the
/// wait is then the step's lower half, still bounded).
pub fn random_jitter() -> u64 {
    getrandom::u64().unwrap_or(0)
}

/// [`Settings::stop_deadline`] by default: three times the runtime's own
/// 10 s drain deadline (stages, results, outcomes), to leave the sends room.
pub const STOP_DEADLINE: Duration = Duration::from_secs(30);

/// The part of a local stop's deadline kept for spooling what's fetched
/// when the coordinator doesn't take it back (CLUSTER-05).
pub const SPOOL_RESERVE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub struct Settings {
    pub backoff_base: Duration,
    pub backoff_cap: Duration,
    /// Each dial: TCP, TLS and the upgrade.
    pub connect_timeout: Duration,
    /// How often a session checks whether to renew or has expired.
    pub upkeep_every: Duration,
    /// The most a local stop spends handing work back (CLUSTER-05):
    /// within the 60 s the Docker and Unraid templates give a stop, with
    /// room for the DHT to save its state after.
    pub stop_deadline: Duration,
    /// After a renewal that failed for another reason than "too soon".
    pub renew_retry_secs: i64,
    /// A session that lasts this long resets the back-off.
    pub stable_after: Duration,
    pub session: WorkerConfig,
    /// The protocol minor this worker says it speaks (`Hello`), for tests
    /// that play an older worker; a build always says its own.
    #[cfg(test)]
    pub minor: u16,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            backoff_base: Duration::from_secs(1),
            backoff_cap: Duration::from_secs(120),
            connect_timeout: Duration::from_secs(15),
            upkeep_every: Duration::from_secs(60),
            stop_deadline: STOP_DEADLINE,
            renew_retry_secs: 600,
            stable_after: Duration::from_secs(60),
            // Reported to the coordinator (`About`), for its Workers list.
            session: WorkerConfig {
                version: Some(env!("LODESTAR_BUILD_VERSION").to_string()),
                ..WorkerConfig::default()
            },
            #[cfg(test)]
            minor: lodestar_cluster::proto::PROTOCOL_MINOR,
        }
    }
}

/// A joined worker, ready to run.
pub struct Worker<C> {
    pub layout: Layout,
    pub creds: Credentials,
    pub connect: C,
    pub clock: Arc<dyn Clock>,
    pub settings: Settings,
    pub report: Report,
    pub jitter: fn() -> u64,
    pub wait: Wait,
}

/// How one session ended.
enum Ended {
    Exit(Exit),
    /// The connection is gone: wait, then connect again.
    Lost,
    /// A local stop that already disconnected the work: stop.
    Stopped,
    /// Renewed: connect again at once on the new certificate.
    Renewed,
    /// The work asked for a fresh session: connect again at once.
    Reconnect,
}

/// The state of renewal across sessions.
#[derive(Debug, Default)]
struct Renewing {
    /// Don't try again before this (unix seconds).
    after: i64,
    /// The renewed credentials couldn't be saved yet.
    unsaved: bool,
}

impl<C: Connect> Worker<C> {
    fn say(&self, line: &str) {
        (self.report)(line);
    }

    fn expired(&self) -> bool {
        self.clock.now_secs() > self.creds.not_after()
    }

    fn hello(&self, mut caps: Capabilities) -> Hello {
        caps.cores = std::thread::available_parallelism()
            .map_or(1, |n| u16::try_from(n.get()).unwrap_or(u16::MAX));
        #[cfg_attr(not(test), allow(unused_mut))]
        let mut hello = Hello::new(self.creds.worker().0, caps);
        #[cfg(test)]
        {
            hello.minor = self.settings.minor;
        }
        hello
    }

    /// Runs until the worker must stop, connecting again whenever the
    /// connection drops, or until `shutdown` completes.
    pub async fn run<W: Work>(mut self, mut work: W, shutdown: impl Future<Output = ()>) -> Exit {
        let mut shutdown = pin!(shutdown);
        let mut backoff = Backoff::new(self.settings.backoff_base, self.settings.backoff_cap);
        let mut renewing = Renewing::default();
        loop {
            if self.expired() {
                return Exit::Expired;
            }
            let hello = self.hello(work.capabilities());
            let attempt = async {
                let link = self.connect.link(&self.creds).await?;
                WorkerSession::start(
                    link,
                    hello,
                    self.clock.clone(),
                    self.settings.session.clone(),
                )
                .await
            };
            let started = tokio::select! {
                () = shutdown.as_mut() => return self.stop_offline(&mut work).await,
                r = attempt => r,
            };
            match started {
                Ok(session) => {
                    self.say(&format!("connected as worker {}", self.creds.name()));
                    let since = std::time::Instant::now();
                    work.connected(session.handle());
                    let ended = self
                        .drive(session, &mut work, &mut renewing, shutdown.as_mut())
                        .await;
                    if matches!(ended, Ended::Stopped) {
                        return Exit::Shutdown;
                    }
                    work.disconnected();
                    // Only a session that lasted resets the back-off: a
                    // coordinator that accepts and drops at once still gets
                    // longer and longer waits.
                    if since.elapsed() >= self.settings.stable_after {
                        backoff.reset();
                    }
                    match ended {
                        Ended::Exit(exit) => return exit,
                        Ended::Renewed => continue,
                        Ended::Reconnect => {
                            self.say("connecting again: the worker asked for a fresh session");
                            continue;
                        }
                        Ended::Stopped => return Exit::Shutdown,
                        Ended::Lost => self.say("the connection to the coordinator was lost"),
                    }
                }
                Err(ClientError::Stopped(reason)) => {
                    if let Some(exit) = exit_for(reason) {
                        return self.or_expired(exit);
                    }
                    self.say("the coordinator turned the connection away for now");
                }
                Err(e) => self.say(&format!("couldn't connect: {e}")),
            }
            let wait = backoff.next((self.jitter)());
            self.say(&format!("connecting again in {:.1} s", wait.as_secs_f64()));
            tokio::select! {
                () = shutdown.as_mut() => return self.stop_offline(&mut work).await,
                () = (self.wait)(wait) => {}
            }
        }
    }

    /// A certificate that has run out is reported as expired, whatever the
    /// coordinator called it (a session whose certificate expires is
    /// stopped as revoked).
    fn or_expired(&self, exit: Exit) -> Exit {
        if exit == Exit::Revoked && self.expired() {
            Exit::Expired
        } else {
            exit
        }
    }

    async fn drive<W: Work>(
        &mut self,
        mut session: WorkerSession,
        work: &mut W,
        renewing: &mut Renewing,
        mut shutdown: Pin<&mut impl Future<Output = ()>>,
    ) -> Ended {
        let mut renew_now = session.welcome().renew_now;
        let mut draining = false;
        // Every new session lists what the work holds once (CLUSTER-01).
        let mut listed = Listed::default();
        let mut upkeep = tokio::time::interval(self.settings.upkeep_every);
        upkeep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Asks made before this session don't end it.
        let mut reconnects = work.reconnects();
        if let Some(r) = &mut reconnects {
            r.borrow_and_update();
        }
        loop {
            tokio::select! {
                () = shutdown.as_mut() => return self.local_stop(session, work, draining).await,
                () = changed(&mut reconnects), if !draining => return Ended::Reconnect,
                event = session.next_event() => match event {
                    None | Some(WorkerEvent::Ended(None)) => return Ended::Lost,
                    Some(WorkerEvent::Ended(Some(reason))) => {
                        return match exit_for(reason) {
                            Some(exit) => Ended::Exit(self.or_expired(exit)),
                            None => Ended::Lost,
                        };
                    }
                    Some(WorkerEvent::Drain) => {
                        // Asked again after each reconnect until it's done.
                        if !draining {
                            draining = true;
                            self.say("draining: finishing the current work, then stopping");
                            if drain(&session, work).await.is_err() {
                                return Ended::Lost;
                            }
                        }
                    }
                    Some(WorkerEvent::ClockSkewed { offset_ms }) => self.say(&format!(
                        "this machine's clock is {} s off the coordinator's; \
                         set it to update automatically (NTP)",
                        offset_ms / 1000
                    )),
                    Some(other) => work.event(other),
                },
                _ = upkeep.tick() => {
                    // A stop isn't held up by an upkeep waiting on the
                    // coordinator (a list, a heartbeat, a renewal): it's
                    // dropped, and the stop's deadline runs from the signal.
                    let (end, stopping) = tokio::select! {
                        end = self.upkeep(&session, work, renewing, &mut renew_now, &mut listed) => (end, false),
                        () = shutdown.as_mut() => (None, true),
                    };
                    if stopping {
                        return self.local_stop(session, work, draining).await;
                    }
                    if let Some(end) = end {
                        return end;
                    }
                }
            }
        }
    }

    /// The periodic check: expiry, a pending save, and renewal.
    async fn upkeep<W: Work>(
        &mut self,
        session: &WorkerSession,
        work: &mut W,
        renewing: &mut Renewing,
        renew_now: &mut bool,
        listed: &mut Listed,
    ) -> Option<Ended> {
        let now = self.clock.now_secs();
        if self.expired() {
            return Some(Ended::Exit(Exit::Expired));
        }
        self.reconcile(session, work, listed).await;
        if renewing.unsaved {
            self.persist(renewing);
        }
        if !(*renew_now || self.creds.needs_renewal(now)) || now < renewing.after {
            return None;
        }
        let Ok(renewal) = self.creds.begin_renewal() else {
            renewing.after = now + self.settings.renew_retry_secs;
            return None;
        };
        match session.renew(renewal.public_key()).await {
            Ok(Ok(grant)) => match self.creds.renewed(renewal, grant, now) {
                Ok(fresh) => {
                    self.creds = fresh;
                    *renew_now = false;
                    renewing.unsaved = true;
                    self.persist(renewing);
                    self.say("certificate renewed; connecting again with it");
                    Some(Ended::Renewed)
                }
                Err(e) => {
                    self.say(&format!("the renewed certificate was refused: {e}"));
                    renewing.after = now + self.settings.renew_retry_secs;
                    None
                }
            },
            Ok(Err(RenewRefusal::Revoked)) => Some(Ended::Exit(Exit::Revoked)),
            Ok(Err(RenewRefusal::Expired)) => Some(Ended::Exit(Exit::Expired)),
            Ok(Err(RenewRefusal::TooSoon)) => {
                *renew_now = false;
                renewing.after = now + RENEW_MIN_INTERVAL_SECS;
                None
            }
            Ok(Err(RenewRefusal::Failed)) | Err(_) => {
                renewing.after = now + self.settings.renew_retry_secs;
                None
            }
        }
    }

    /// Lease reconciliation (WK-11, WK-11b, CLUSTER-01).
    ///
    /// - **Once on every new session:** the work's list goes to the
    ///   coordinator, whatever the counts say, so a lease handed to an
    ///   earlier session and lost with it (a dropped connection, a
    ///   restart inside the lease TTL) goes back for re-grant instead of
    ///   being renewed by heartbeats until the worker leaves. The work may
    ///   hold the list back ([`Work::holding`] `None`, a spool not yet
    ///   replayed); it's asked again at each upkeep until it gives one.
    /// - **Once more, when the first list named finished leases**
    ///   ([`Work::relist`]): a coordinator that crashed or stopped between
    ///   accepting a result and writing it has the lease back on record,
    ///   and would keep it with this worker, which is done with it. The
    ///   second list leaves it out, so it goes back for re-grant.
    /// - **After a spool replay drains** (WK-11): the counts are compared,
    ///   and a difference sends the list too.
    ///
    /// A list the coordinator refused, an older coordinator that takes
    /// none, or a list too long to send counts as sent; one that got no
    /// answer is sent again at the next upkeep.
    async fn reconcile<W: Work>(&self, session: &WorkerSession, work: &mut W, listed: &mut Listed) {
        let compare = work.reconcile();
        let again = listed.first && !listed.again && work.relist();
        let mut differs = !listed.first || again;
        if let Some(mine) = compare
            && let Ok(ack) = session.heartbeat().await
        {
            work.reconciled(mine, ack.leases);
            differs |= mine != ack.leases;
        }
        if !differs {
            return;
        }
        let Some(list) = work.holding() else {
            return;
        };
        match session.holding(list).await {
            Ok(Some(answer)) => {
                // A second list refused (too soon after another, or paused) is sent
                // again; a first one counts as sent.
                let done = matches!(answer, ReconcileAnswer::Done { .. });
                work.listed(answer);
                listed.first = true;
                listed.again |= again && done;
            }
            // An older coordinator: no list, as before WK-11b.
            Ok(None) => *listed = Listed::NO_MORE,
            // Over `MAX_HOLDING`: a worker holding that many sends no list
            // (WK-11b), so it isn't built again at every upkeep.
            Err(ClientError::Invalid) => *listed = Listed::NO_MORE,
            Err(_) => {}
        }
    }

    /// A local stop with a session (CLUSTER-05), unless the coordinator's
    /// own drain already handed everything back: the same hand-back the
    /// coordinator can ask for. Fetched results go out, unreported
    /// outcomes are reported, and `Drained` hands back every lease left,
    /// for re-grant at once; the coordinator's `Stop(Drained)` confirms
    /// it. The session's events are read meanwhile, so grants and hints
    /// queued to it can't stall the connection; they're dropped, and
    /// `Drained` gives their leases back too.
    ///
    /// It has [`Settings::stop_deadline`] less [`SPOOL_RESERVE`]. If the
    /// session fails on the way or the time runs out, the work is
    /// disconnected and what's fetched goes to the spool instead
    /// ([`Work::stop`]), within the reserve. What's left after that goes
    /// back by the lease TTL, or by the next start's list (CLUSTER-01).
    async fn local_stop<W: Work>(
        &self,
        mut session: WorkerSession,
        work: &mut W,
        draining: bool,
    ) -> Ended {
        if draining {
            return Ended::Exit(Exit::Shutdown);
        }
        self.say("stopping: handing the current work back to the coordinator");
        let until =
            tokio::time::Instant::now() + self.settings.stop_deadline.saturating_sub(SPOOL_RESERVE);
        let handle = session.handle();
        let handover = async {
            let outcomes = work.drain().await;
            for batch in outcomes.chunks(MAX_OUTCOME_BATCH) {
                handle.report(batch.to_vec()).await?;
            }
            Ok::<(), ClientError>(())
        };
        let read = async { while session.next_event().await.is_some() {} };
        let handed = tokio::select! {
            r = tokio::time::timeout_at(until, handover) => matches!(r, Ok(Ok(()))),
            () = read => false,
        };
        // `drained` returns once it's written: wait for the coordinator's
        // `Stop(Drained)`, sent once it has evicted the leases, so nothing
        // queued ahead of it is lost to a reset as the connection drops.
        // Events are read while `Drained` waits to go out too: a full event
        // queue stalls the session, and `Drained` with it.
        let confirmed = async {
            let mut sent = std::pin::pin!(handle.drained());
            let mut written = false;
            loop {
                tokio::select! {
                    r = &mut sent, if !written => {
                        if r.is_err() {
                            return false;
                        }
                        written = true;
                    }
                    // The coordinator says this once it has evicted the
                    // leases. Read in the same wake as `drained`'s reply, it
                    // counts once that reply says `Drained` was written; a
                    // stop for another drain ends the session and fails it.
                    event = session.next_event() => match event {
                        Some(WorkerEvent::Ended(Some(StopReason::Drained))) => {
                            return written || (&mut sent).await.is_ok();
                        }
                        None | Some(WorkerEvent::Ended(_)) => return false,
                        Some(_) => {}
                    },
                }
            }
        };
        let handed = handed && matches!(tokio::time::timeout_at(until, confirmed).await, Ok(true));
        if handed {
            return Ended::Exit(Exit::Shutdown);
        }
        self.say("stopping: the coordinator didn't take the work back in time; keeping it for the next start");
        work.disconnected();
        let _ = tokio::time::timeout(SPOOL_RESERVE, work.stop()).await;
        Ended::Stopped
    }

    /// A local stop with no session (CLUSTER-05): what's fetched goes to
    /// the spool ([`Work::stop`]) within [`Settings::stop_deadline`], to be
    /// sent on the next start.
    async fn stop_offline<W: Work>(&self, work: &mut W) -> Exit {
        let _ = tokio::time::timeout(self.settings.stop_deadline, work.stop()).await;
        Exit::Shutdown
    }

    /// Saves the current credentials; on failure they stay in memory (the
    /// old ones on disk still work until they expire) and the save is
    /// tried again at the next check.
    fn persist(&self, renewing: &mut Renewing) {
        match self.layout.save(&self.creds) {
            Ok(()) => renewing.unsaved = false,
            Err(e) => self.say(&format!(
                "couldn't save the renewed credentials (trying again): {e}"
            )),
        }
    }
}

/// Finishes the runtime's work, reports it, and says `Drained`.
async fn drain<W: Work>(session: &WorkerSession, work: &mut W) -> Result<(), ClientError> {
    let outcomes = work.drain().await;
    for batch in outcomes.chunks(MAX_OUTCOME_BATCH) {
        session.report(batch.to_vec()).await?;
    }
    session.drained().await
}

#[cfg(test)]
pub(crate) mod tests {
    //! Against a real `ClusterServer` over TCP and mutual TLS, on one
    //! controllable clock; the back-off with its waits recorded.

    use std::path::Path;
    use std::sync::Mutex;
    use std::time::Instant;

    use lodestar_cluster::proto::{ClaimItem, DenyReason, GrantItem, Outcome};
    use lodestar_cluster::{
        Claim, ClusterServer, Coordinator, JoinToken, LEAF_LIFETIME_SECS, ManualClock, Pki,
        ServerConfig, WorkerId,
    };
    use lodestar_integrations::SecretStore;
    use lodestar_metainfo::InfoHash;
    use lodestar_store::{SourceId, Store, StoreConfig};
    use tokio::sync::oneshot;
    use tokio::task::JoinHandle;

    use super::*;
    use crate::worker::{self, JoinFailure, REFUSED};

    const DEADLINE: Duration = Duration::from_secs(20);

    /// Polls `what` until it holds; fails with what it last saw.
    pub(crate) async fn until<T: std::fmt::Debug>(
        name: &str,
        mut what: impl FnMut() -> (bool, T),
    ) -> T {
        let start = Instant::now();
        loop {
            let (done, seen) = what();
            if done {
                return seen;
            }
            assert!(start.elapsed() < DEADLINE, "{name}: still {seen:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// A coordinator's PKI on `dir`'s store and key file.
    fn pki(dir: &Path, now: i64) -> Pki {
        let mut store = Store::open(dir.join("lodestar.db"), StoreConfig::default()).unwrap();
        let secrets = SecretStore::open_or_create(dir).unwrap();
        let coordinator = Coordinator::open(&mut store, &secrets, now).unwrap();
        Pki {
            coordinator,
            store,
            secrets,
        }
    }

    struct Coord {
        server: Arc<ClusterServer>,
        addr: String,
        serving: JoinHandle<()>,
    }

    /// A cluster server on any free port; ticks only by hand.
    async fn coordinator(dir: &Path, clock: &Arc<ManualClock>) -> Coord {
        let server = ClusterServer::new(
            pki(dir, clock.now_secs()),
            clock.clone(),
            ServerConfig {
                auto_tick: false,
                ..ServerConfig::default()
            },
            None,
        )
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let serving = tokio::spawn(server.clone().serve(listener));
        Coord {
            server,
            addr,
            serving,
        }
    }

    impl Coord {
        async fn token(&self, name: &str) -> String {
            let token = self.server.create_join_token(name).await.unwrap();
            token.expose().to_string()
        }

        fn connected(&self, worker: WorkerId) -> bool {
            self.server
                .snapshot()
                .workers
                .iter()
                .any(|w| w.worker == worker && w.connected)
        }

        async fn stop(self) {
            self.server.shutdown();
            self.serving.await.unwrap();
        }
    }

    /// Dials whatever address the test sets (a coordinator restarted on
    /// another port).
    #[derive(Clone)]
    struct Dial {
        addr: Arc<Mutex<String>>,
        clock: Arc<dyn Clock>,
    }

    impl Connect for Dial {
        fn link(
            &self,
            creds: &Credentials,
        ) -> impl Future<Output = Result<WorkerLink, ClientError>> + Send {
            let addr = self.addr.lock().unwrap().clone();
            let clock = self.clock.clone();
            async move { lodestar_cluster::connect(&addr, creds, clock, DEADLINE).await }
        }
    }

    /// Every line the worker printed.
    #[derive(Clone, Default)]
    pub(crate) struct Lines(Arc<Mutex<Vec<String>>>);

    impl Lines {
        pub(crate) fn report(&self) -> Report {
            let lines = self.0.clone();
            Arc::new(move |l: &str| lines.lock().unwrap().push(l.to_owned()))
        }

        pub(crate) fn all(&self) -> String {
            self.0.lock().unwrap().join("\n")
        }
    }

    fn settings() -> Settings {
        Settings {
            backoff_base: Duration::from_millis(10),
            backoff_cap: Duration::from_millis(200),
            connect_timeout: DEADLINE,
            upkeep_every: Duration::from_millis(20),
            // One second to hand work back, then the spool reserve.
            stop_deadline: SPOOL_RESERVE + Duration::from_secs(1),
            ..Settings::default()
        }
    }

    struct Running {
        exit: JoinHandle<Exit>,
        stop: oneshot::Sender<()>,
    }

    impl Running {
        async fn exit(self) -> Exit {
            let Running { exit, stop } = self;
            let exit = tokio::time::timeout(DEADLINE, exit).await;
            drop(stop);
            exit.expect("the worker stopped in time").unwrap()
        }

        async fn shutdown(self) -> Exit {
            let _ = self.stop.send(());
            tokio::time::timeout(DEADLINE, self.exit)
                .await
                .expect("the worker stopped in time")
                .unwrap()
        }
    }

    /// Runs the worker saved in `layout` (a restart reads the folder
    /// again).
    fn run<W: Work + 'static>(
        layout: &Layout,
        dial: &Dial,
        clock: &Arc<ManualClock>,
        lines: &Lines,
        work: W,
    ) -> Running {
        run_with(layout, dial, clock, lines, work, settings())
    }

    fn run_with<W: Work + 'static>(
        layout: &Layout,
        dial: &Dial,
        clock: &Arc<ManualClock>,
        lines: &Lines,
        work: W,
        settings: Settings,
    ) -> Running {
        let worker = Worker {
            layout: layout.clone(),
            creds: layout.load().unwrap().expect("joined"),
            connect: dial.clone(),
            clock: clock.clone(),
            settings,
            report: lines.report(),
            jitter: || 0,
            wait: sleep(),
        };
        let (stop, rx) = oneshot::channel::<()>();
        let exit = tokio::spawn(worker.run(work, async move {
            let _ = rx.await;
        }));
        Running { exit, stop }
    }

    struct Setup {
        _coord_dir: tempfile::TempDir,
        _worker_dir: tempfile::TempDir,
        coord_path: std::path::PathBuf,
        clock: Arc<ManualClock>,
        coord: Coord,
        layout: Layout,
        dial: Dial,
        lines: Lines,
        worker: WorkerId,
        token: String,
    }

    /// A coordinator and a worker joined to it.
    async fn joined() -> Setup {
        let coord_dir = tempfile::tempdir().unwrap();
        let worker_dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(ManualClock::starting_now());
        let coord = coordinator(coord_dir.path(), &clock).await;
        let layout = Layout::new(worker_dir.path());
        let token = coord.token("w1").await;
        let creds = worker::join(
            &layout,
            &coord.addr,
            JoinToken::parse(&token).unwrap(),
            clock.clone(),
        )
        .await
        .unwrap();
        assert_eq!(layout.load_address().unwrap(), Some(coord.addr.clone()));
        let dial = Dial {
            addr: Arc::new(Mutex::new(coord.addr.clone())),
            clock: clock.clone(),
        };
        Setup {
            coord_path: coord_dir.path().to_path_buf(),
            _coord_dir: coord_dir,
            _worker_dir: worker_dir,
            clock,
            coord,
            layout,
            dial,
            lines: Lines::default(),
            worker: creds.worker(),
            token,
        }
    }

    impl Setup {
        fn run<W: Work + 'static>(&self, work: W) -> Running {
            run(&self.layout, &self.dial, &self.clock, &self.lines, work)
        }

        fn run_with<W: Work + 'static>(&self, work: W, settings: Settings) -> Running {
            run_with(
                &self.layout,
                &self.dial,
                &self.clock,
                &self.lines,
                work,
                settings,
            )
        }

        async fn until_connected(&self, coord: &Coord) {
            until("connected", || {
                (coord.connected(self.worker), coord.server.snapshot())
            })
            .await;
        }

        /// Nothing the worker printed carries the token, nor its secret
        /// part on its own.
        fn assert_no_token(&self) {
            let all = self.lines.all();
            let secret = &self.token[4..60];
            assert!(
                !all.contains(&self.token) && !all.to_lowercase().contains(secret),
                "the token reached the output:\n{all}"
            );
        }
    }

    /// Compares once with a lease count of its own, lists nothing, and
    /// keeps the coordinator's answers (WK-11b).
    #[derive(Clone, Default)]
    struct Listing {
        compared: Arc<Mutex<bool>>,
        answers: Arc<Mutex<Vec<ReconcileAnswer>>>,
    }

    impl Work for Listing {
        fn event(&mut self, _: WorkerEvent) {}

        async fn drain(&mut self) -> Vec<OutcomeItem> {
            Vec::new()
        }

        fn reconcile(&mut self) -> Option<u32> {
            let mut c = self.compared.lock().unwrap();
            (!std::mem::replace(&mut *c, true)).then_some(0)
        }

        fn holding(&mut self) -> Option<Vec<HeldLease>> {
            Some(Vec::new())
        }

        fn listed(&mut self, answer: ReconcileAnswer) {
            self.answers.lock().unwrap().push(answer);
        }
    }

    /// When the counts differ after a replay, the session sends the list
    /// and the coordinator gives back the lease this worker no longer
    /// knows (one from before this session).
    #[tokio::test]
    async fn a_drift_sends_the_list_and_the_lost_lease_goes_back() {
        let s = joined().await;
        let key = InfoHash([3; 20]);
        let authority = s.coord.server.authority();
        authority.claim(
            s.worker,
            Claim {
                key,
                source: SourceId::new(0).unwrap(),
                strategy: 0,
                at: s.clock.now_secs(),
            },
            s.clock.now_secs(),
        );
        let work = Listing::default();
        let running = s.run(work.clone());
        let answers = until("answered", || {
            let a = work.answers.lock().unwrap().clone();
            (!a.is_empty(), a)
        })
        .await;
        assert!(
            matches!(
                answers[..],
                [ReconcileAnswer::Done {
                    returned: 1,
                    unknown: 0,
                    ..
                }]
            ),
            "{answers:?}"
        );
        assert_eq!(s.coord.server.snapshot().reconcile_returned, 1);
        assert_eq!(running.shutdown().await, Exit::Shutdown);
    }

    /// Claims `n` keys from `first` for the worker straight on the
    /// coordinator's authority: leases on record that no session of the
    /// worker was handed, as if lost with an earlier one.
    fn lost_leases(s: &Setup, first: u8, n: u8) {
        let authority = s.coord.server.authority();
        for i in first..first + n {
            authority.claim(
                s.worker,
                Claim {
                    key: InfoHash([i; 20]),
                    source: SourceId::new(0).unwrap(),
                    strategy: 0,
                    at: s.clock.now_secs(),
                },
                s.clock.now_secs(),
            );
        }
    }

    /// Lists on every new session, never comparing counts; holds its
    /// list back for its first `defer` asks (a spool not replayed yet).
    #[derive(Clone, Default)]
    struct EverySession {
        defer: u32,
        asked: Arc<Mutex<u32>>,
        answers: Arc<Mutex<Vec<ReconcileAnswer>>>,
    }

    impl Work for EverySession {
        fn event(&mut self, _: WorkerEvent) {}

        async fn drain(&mut self) -> Vec<OutcomeItem> {
            Vec::new()
        }

        fn holding(&mut self) -> Option<Vec<HeldLease>> {
            let mut asked = self.asked.lock().unwrap();
            *asked += 1;
            (*asked > self.defer).then(Vec::new)
        }

        fn listed(&mut self, answer: ReconcileAnswer) {
            self.answers.lock().unwrap().push(answer);
        }
    }

    /// CLUSTER-01: a worker back with nothing held, and no replay to
    /// trigger WK-11's comparison, lists on its new session anyway, and
    /// the leases on record from before go back at once. A restart within
    /// one heartbeat interval of the last list lists again and isn't
    /// refused as too soon.
    #[tokio::test]
    async fn every_new_session_lists_and_gets_the_lost_leases_back() {
        let s = joined().await;
        let authority = s.coord.server.authority();
        lost_leases(&s, 1, 2);
        let work = EverySession {
            defer: 2,
            ..EverySession::default()
        };
        let first = s.run(work.clone());
        let answers = until("answered", || {
            let a = work.answers.lock().unwrap().clone();
            (!a.is_empty(), a)
        })
        .await;
        assert!(
            matches!(answers[..], [ReconcileAnswer::Done { returned: 2, .. }]),
            "{answers:?}"
        );
        // Held back twice, then sent; asked no more on this session.
        assert_eq!(*work.asked.lock().unwrap(), 3);
        // Re-granted at once, to the one live worker, under new tokens on
        // this session: none waits.
        assert_eq!(authority.pending(), 0);
        assert_eq!(authority.held_by(s.worker), 2);
        assert_eq!(first.shutdown().await, Exit::Shutdown);

        // The stop drained: the two went back, waiting for a worker.
        until("disconnected", || (!s.coord.connected(s.worker), ())).await;
        assert_eq!((authority.held_by(s.worker), authority.pending()), (0, 2));

        // Back at once, the clock not moved: listed again. The two waiting
        // are granted on the new session and kept; the three lost with an
        // earlier one go back.
        lost_leases(&s, 10, 3);
        let second = s.run(EverySession {
            defer: 0,
            ..work.clone()
        });
        let answers = until("answered again", || {
            let a = work.answers.lock().unwrap().clone();
            (a.len() == 2, a)
        })
        .await;
        assert!(
            matches!(answers[1], ReconcileAnswer::Done { returned: 3, .. }),
            "{answers:?}"
        );
        assert_eq!(s.coord.server.snapshot().reconcile_refused, 0);
        assert_eq!(s.coord.server.snapshot().reconcile_returned, 5);
        assert_eq!(second.shutdown().await, Exit::Shutdown);
    }

    /// Names one lease in its first list and leaves it out of its second,
    /// which it asks for as soon as the first is answered.
    #[derive(Clone, Default)]
    struct Twice {
        lease: Option<HeldLease>,
        answers: Arc<Mutex<Vec<ReconcileAnswer>>>,
        asked: Arc<Mutex<u32>>,
    }

    impl Work for Twice {
        fn event(&mut self, _: WorkerEvent) {}

        async fn drain(&mut self) -> Vec<OutcomeItem> {
            Vec::new()
        }

        fn holding(&mut self) -> Option<Vec<HeldLease>> {
            let first = self.answers.lock().unwrap().is_empty();
            Some(self.lease.filter(|_| first).into_iter().collect())
        }

        fn relist(&mut self) -> bool {
            *self.asked.lock().unwrap() += 1;
            true
        }

        fn listed(&mut self, answer: ReconcileAnswer) {
            self.answers.lock().unwrap().push(answer);
        }
    }

    /// A worker done with a lease the coordinator has back on record lists
    /// it at first, and keeps it; its second list gives the lease back. A
    /// second list refused as too soon is sent again, and one that's
    /// answered is the session's last.
    #[tokio::test]
    async fn a_second_list_gives_back_a_lease_the_worker_is_done_with() {
        let s = joined().await;
        lost_leases(&s, 1, 1);
        let authority = s.coord.server.authority();
        let key = InfoHash([1; 20]);
        let old = authority.get(&key).unwrap().token;
        let work = Twice {
            lease: Some(HeldLease {
                key: key.0,
                token: old.0,
            }),
            ..Twice::default()
        };
        let running = s.run(work.clone());
        // Too soon after the first while the clock stands still.
        let answers = until("a refusal", || {
            let a = work.answers.lock().unwrap().clone();
            (a.len() >= 2, a)
        })
        .await;
        assert!(
            matches!(
                answers[..2],
                [
                    ReconcileAnswer::Done { returned: 0, .. },
                    ReconcileAnswer::Refused
                ]
            ),
            "{answers:?}"
        );
        assert_eq!(authority.get(&key).unwrap().token, old, "kept until then");
        s.clock.advance(s.coord.server.heartbeat_interval());
        let answers = until("the second list's answer", || {
            let a = work.answers.lock().unwrap().clone();
            let done = |x: &&ReconcileAnswer| matches!(x, ReconcileAnswer::Done { .. });
            (a.iter().filter(done).count() == 2, a)
        })
        .await;
        assert!(
            matches!(
                answers.last(),
                Some(ReconcileAnswer::Done { returned: 1, .. })
            ),
            "{answers:?}"
        );
        assert_ne!(authority.get(&key).map(|l| l.token), Some(old));
        assert_eq!(running.shutdown().await, Exit::Shutdown);
        // Never asked, nor sent, again after it.
        assert_eq!(work.answers.lock().unwrap().len(), answers.len());
        assert_eq!(*work.asked.lock().unwrap() as usize, answers.len() - 1);
    }

    /// Keeps its session's handle, to claim from the test.
    #[derive(Clone, Default)]
    struct Claiming(Arc<Mutex<Option<SessionHandle>>>);

    impl Work for Claiming {
        fn connected(&mut self, session: SessionHandle) {
            *self.0.lock().unwrap() = Some(session);
        }

        fn event(&mut self, _: WorkerEvent) {}

        async fn drain(&mut self) -> Vec<OutcomeItem> {
            Vec::new()
        }
    }

    /// CLUSTER-02: the worker's lease cap follows the pool cap of the
    /// assignment sent to it. Claims for new keys past it are denied as
    /// busy (counted apart) and never leased; a claim for a key it holds
    /// still gets its lease back.
    #[tokio::test]
    async fn claims_past_the_lease_cap_are_denied_and_never_leased() {
        let s = joined().await;
        let work = Claiming::default();
        let running = s.run(work.clone());
        s.until_connected(&s.coord).await;
        let authority = s.coord.server.authority();
        assert_eq!(
            authority.lease_cap(s.worker),
            Some(ClusterServer::lease_cap_for(
                lodestar_cluster::assign::DEFAULT_POOL_CAP
            ))
        );
        let mut assignment = crate::worker::runtime::tests::assignment(1, 0, 0);
        let mut a = lodestar_cluster::assign::Assignment::from_message(&assignment)
            .unwrap()
            .unwrap();
        a.pool_cap = 2;
        assignment = a.to_message().unwrap();
        s.coord
            .server
            .send(
                s.worker,
                lodestar_cluster::proto::ToWorker::Assign(assignment),
            )
            .unwrap();
        assert_eq!(authority.lease_cap(s.worker), Some(4));
        until("a session", || (work.0.lock().unwrap().is_some(), ())).await;
        let handle = work.0.lock().unwrap().clone().unwrap();
        let item = |i: u8| ClaimItem {
            key: [i; 20],
            source: 0,
            strategy: 0,
            discovered_ms: s.clock.now_ms(),
            hints: Vec::new(),
        };
        let granted = |answers: &[GrantItem]| {
            answers
                .iter()
                .filter(|g| matches!(g, GrantItem::Granted { .. }))
                .count()
        };
        let answers = handle.claim((1..=6).map(item).collect()).await.unwrap();
        assert_eq!(granted(&answers), 4, "{answers:?}");
        assert!(
            answers[4..].iter().all(|g| matches!(
                g,
                GrantItem::Denied {
                    reason: DenyReason::Busy,
                    ..
                }
            )),
            "{answers:?}"
        );
        assert_eq!(authority.held_by(s.worker), 4);
        assert_eq!(s.coord.server.snapshot().busy_capped, 2);
        // Its own key again: the lease, not a denial.
        let again = handle.claim(vec![item(1), item(7)]).await.unwrap();
        assert!(matches!(again[0], GrantItem::Granted { .. }), "{again:?}");
        assert!(matches!(again[1], GrantItem::Denied { .. }), "{again:?}");
        assert_eq!(authority.held_by(s.worker), 4);
        assert_eq!(running.shutdown().await, Exit::Shutdown);
    }

    /// Records how a local stop went (CLUSTER-05).
    #[derive(Clone, Default)]
    struct Stopping {
        drained: Arc<Mutex<bool>>,
        stopped: Arc<Mutex<bool>>,
    }

    impl Work for Stopping {
        fn event(&mut self, _: WorkerEvent) {}

        async fn drain(&mut self) -> Vec<OutcomeItem> {
            *self.drained.lock().unwrap() = true;
            Vec::new()
        }

        async fn stop(&mut self) {
            *self.stopped.lock().unwrap() = true;
        }
    }

    /// CLUSTER-05: a local stop with a session drains: the work hands its
    /// results and outcomes over, and `Drained` gives back every lease it
    /// held, for re-grant now rather than after the TTL.
    #[tokio::test]
    async fn a_local_stop_drains_and_hands_the_leases_back() {
        let s = joined().await;
        let work = Stopping::default();
        let running = s.run(work.clone());
        s.until_connected(&s.coord).await;
        lost_leases(&s, 1, 4);
        let authority = s.coord.server.authority();
        assert_eq!(authority.held_by(s.worker), 4);
        assert_eq!(running.shutdown().await, Exit::Shutdown);
        assert!(*work.drained.lock().unwrap());
        assert!(!*work.stopped.lock().unwrap());
        // No wait: the stop ended on the coordinator's confirmation, sent
        // once it had taken every lease back.
        assert_eq!(authority.held_by(s.worker), 0);
        assert_eq!(authority.pending(), 4);
        assert!(!s.lines.all().contains("keeping it for the next start"));
        assert!(
            s.lines
                .all()
                .contains("stopping: handing the current work back")
        );
    }

    /// Floods its own session with large events as its drain ends, more
    /// than a one-slot event queue holds.
    struct Flooding {
        server: Arc<ClusterServer>,
        worker: WorkerId,
    }

    impl Work for Flooding {
        fn event(&mut self, _: WorkerEvent) {}

        async fn drain(&mut self) -> Vec<OutcomeItem> {
            // Large, so they're still arriving once the hand-back is done.
            for revision in 1..64 {
                let msg =
                    lodestar_cluster::proto::ToWorker::Assign(lodestar_cluster::proto::Assign {
                        revision,
                        payload: vec![0; lodestar_cluster::proto::MAX_OPAQUE],
                    });
                if self.server.send(self.worker, msg).is_err() {
                    break;
                }
            }
            // Returned only once several are on the wire, so the session's
            // loop is already blocked on its one-slot queue when `Drained`
            // reaches it: that's the stall a stop that doesn't read events
            // meets (it then waits out its deadline).
            let full = self.server.queued_bytes(self.worker).unwrap_or(0);
            let need = 4 * lodestar_cluster::proto::MAX_OPAQUE;
            let start = Instant::now();
            while self
                .server
                .queued_bytes(self.worker)
                .is_some_and(|q| q + need > full)
            {
                assert!(start.elapsed() < DEADLINE, "the flood never left");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Vec::new()
        }
    }

    /// X-worker-839-followups: the stop reads the session's events while
    /// `Drained` waits to go out, so a full event queue can't hold it up:
    /// the stop ends on the coordinator's confirmation, not on its deadline.
    #[tokio::test]
    async fn a_full_event_queue_doesnt_hold_up_a_local_stop() {
        let s = joined().await;
        let mut quick = settings();
        quick.session.event_queue = 1;
        // Ten seconds to hand ~8 MiB back on a slow runner; a stop that
        // stalls waits it out, past `shutdown`'s deadline or with the log line.
        quick.stop_deadline = SPOOL_RESERVE + Duration::from_secs(10);
        let work = Flooding {
            server: s.coord.server.clone(),
            worker: s.worker,
        };
        let running = s.run_with(work, quick);
        s.until_connected(&s.coord).await;
        lost_leases(&s, 1, 3);
        assert_eq!(running.shutdown().await, Exit::Shutdown);
        let authority = s.coord.server.authority();
        assert_eq!(authority.held_by(s.worker), 0);
        assert!(
            !s.lines.all().contains("keeping it for the next start"),
            "{}",
            s.lines.all()
        );
    }

    /// A drain that never finishes, a stop that records itself, and how
    /// often the work was disconnected.
    #[derive(Clone, Default)]
    struct Hanging {
        stopped: Arc<Mutex<bool>>,
        disconnects: Arc<Mutex<u32>>,
    }

    impl Work for Hanging {
        fn event(&mut self, _: WorkerEvent) {}

        fn disconnected(&mut self) {
            *self.disconnects.lock().unwrap() += 1;
        }

        async fn drain(&mut self) -> Vec<OutcomeItem> {
            std::future::pending().await
        }

        async fn stop(&mut self) {
            *self.stopped.lock().unwrap() = true;
        }
    }

    /// CLUSTER-05: a hand-back that doesn't finish within the stop's
    /// deadline (a stalled coordinator, a stuck stage) still ends: the work
    /// is disconnected once and keeps what's fetched ([`Work::stop`]),
    /// within the spool reserve.
    #[tokio::test]
    async fn a_stop_not_taken_back_in_time_keeps_the_work() {
        let s = joined().await;
        let work = Hanging::default();
        let running = s.run(work.clone());
        s.until_connected(&s.coord).await;
        let started = Instant::now();
        assert_eq!(running.shutdown().await, Exit::Shutdown);
        assert!(started.elapsed() < settings().stop_deadline + Duration::from_secs(5));
        assert!(*work.stopped.lock().unwrap());
        assert_eq!(*work.disconnects.lock().unwrap(), 1);
        assert!(s.lines.all().contains("keeping it for the next start"));
    }

    /// CLUSTER-05: a local stop with no session keeps what's fetched
    /// ([`Work::stop`]) instead of dropping it.
    #[tokio::test]
    async fn a_local_stop_without_a_session_keeps_what_is_fetched() {
        let s = joined().await;
        // Nothing listens there: every dial fails.
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        *s.dial.addr.lock().unwrap() = closed.local_addr().unwrap().to_string();
        drop(closed);
        let work = Stopping::default();
        let running = s.run(work.clone());
        until("a failed dial", || {
            let all = s.lines.all();
            (all.contains("couldn't connect"), all)
        })
        .await;
        assert_eq!(running.shutdown().await, Exit::Shutdown);
        assert!(*work.stopped.lock().unwrap());
        assert!(!*work.drained.lock().unwrap());
    }

    #[tokio::test]
    async fn join_then_restart_then_reconnect_to_a_restarted_coordinator() {
        let mut s = joined().await;
        let first = s.run(Idle);
        s.until_connected(&s.coord).await;
        assert_eq!(first.shutdown().await, Exit::Shutdown);
        until("disconnected", || (!s.coord.connected(s.worker), ())).await;

        // A restart runs from the saved credentials.
        let second = s.run(Idle);
        s.until_connected(&s.coord).await;
        assert_eq!(s.coord.server.snapshot().sessions, 2);

        // The coordinator restarts (on another port here): the worker
        // connects again by itself, after a back-off wait.
        let fresh = coordinator(&s.coord_path, &s.clock).await;
        *s.dial.addr.lock().unwrap() = fresh.addr.clone();
        let old = std::mem::replace(&mut s.coord, fresh);
        old.stop().await;
        s.until_connected(&s.coord).await;
        assert_eq!(second.shutdown().await, Exit::Shutdown);
        let all = s.lines.all();
        assert!(all.contains("connecting again in"), "{all}");
        s.assert_no_token();
    }

    /// Asks for a fresh session when told to.
    #[derive(Clone)]
    struct Asking(Arc<tokio::sync::watch::Sender<u64>>);

    impl Work for Asking {
        fn reconnects(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
            Some(self.0.subscribe())
        }

        fn event(&mut self, _: WorkerEvent) {}

        async fn drain(&mut self) -> Vec<OutcomeItem> {
            Vec::new()
        }
    }

    /// WK-10d: a work that asks for a fresh session gets one at once, with
    /// no back-off wait; an ask from before the session doesn't end it.
    #[tokio::test]
    async fn the_work_can_ask_for_a_fresh_session() {
        let s = joined().await;
        let ask = Arc::new(tokio::sync::watch::channel(0u64).0);
        ask.send_replace(1); // before any session: not an ask for this one
        let running = s.run(Asking(ask.clone()));
        s.until_connected(&s.coord).await;
        assert_eq!(s.coord.server.snapshot().sessions, 1);
        ask.send_replace(2);
        until("a second session", || {
            let n = s.coord.server.snapshot().sessions;
            (n == 2 && s.coord.connected(s.worker), n)
        })
        .await;
        let all = s.lines.all();
        assert!(all.contains("asked for a fresh session"), "{all}");
        assert!(!all.contains("connecting again in"), "no back-off: {all}");
        assert_eq!(running.shutdown().await, Exit::Shutdown);
    }

    #[tokio::test]
    async fn a_reused_or_expired_token_fails_with_one_message() {
        let s = joined().await;
        let before = s.layout.load().unwrap().unwrap().worker();
        // Reused.
        let again = worker::join(
            &s.layout,
            &s.coord.addr,
            JoinToken::parse(&s.token).unwrap(),
            s.clock.clone(),
        )
        .await;
        assert!(matches!(again, Err(JoinFailure::Refused)), "{again:?}");
        assert_eq!(again.unwrap_err().to_string(), REFUSED);
        // The saved credentials are untouched.
        assert_eq!(s.layout.load().unwrap().unwrap().worker(), before);

        // Expired: a token lasts 15 minutes.
        let late = s.coord.token("w2").await;
        s.clock.advance(Duration::from_secs(16 * 60));
        let dir = tempfile::tempdir().unwrap();
        let other = Layout::new(dir.path());
        let expired = worker::join(
            &other,
            &s.coord.addr,
            JoinToken::parse(&late).unwrap(),
            s.clock.clone(),
        )
        .await;
        let message = expired.unwrap_err().to_string();
        assert_eq!(message, REFUSED);
        assert!(!message.contains(&late) && !message.contains(&s.token));
        assert!(other.load().unwrap().is_none(), "nothing saved");
        assert!(other.load_address().unwrap().is_none());
    }

    #[tokio::test]
    async fn renews_at_half_life_and_reconnects_on_the_new_certificate() {
        let s = joined().await;
        let not_after = s.layout.load().unwrap().unwrap().not_after();
        let running = s.run(Idle);
        s.until_connected(&s.coord).await;
        let sessions = s.coord.server.snapshot().sessions;

        // Half-life: renewed, saved, and connected again on it.
        s.clock.advance(Duration::from_secs(
            u64::try_from(LEAF_LIFETIME_SECS / 2).unwrap(),
        ));
        let renewed = until("renewed on disk", || {
            let now = s.layout.load().unwrap().unwrap().not_after();
            (now > not_after, now)
        })
        .await;
        assert_eq!(renewed, s.clock.now_secs() + LEAF_LIFETIME_SECS);
        until("a new session", || {
            let snap = s.coord.server.snapshot();
            (
                snap.sessions > sessions && s.coord.connected(s.worker),
                snap.sessions,
            )
        })
        .await;

        // Past the old certificate's end: the coordinator's sweep (which
        // stops sessions on certificates that no longer stand) leaves the
        // worker alone, and it can still connect afresh.
        s.clock.advance(Duration::from_secs(
            u64::try_from(LEAF_LIFETIME_SECS / 2 + 60).unwrap(),
        ));
        s.coord.server.tick().await;
        let after = s.coord.server.snapshot().sessions;
        until("connected after the old certificate expired", || {
            let snap = s.coord.server.snapshot();
            (
                s.coord.connected(s.worker) && snap.revoked == 0,
                (snap.sessions, after),
            )
        })
        .await;
        assert!(!running.exit.is_finished(), "{}", s.lines.all());
        assert_eq!(running.shutdown().await, Exit::Shutdown);
        assert!(s.lines.all().contains("certificate renewed"));
        s.assert_no_token();
    }

    #[tokio::test]
    async fn a_revoked_worker_stops_within_one_heartbeat() {
        let s = joined().await;
        let running = s.run(Idle);
        s.until_connected(&s.coord).await;
        // Revoked by another process on the same store (the CLI, or the
        // API's own connection): the server learns of it on its next tick.
        {
            let mut other = pki(&s.coord_path, s.clock.now_secs());
            other
                .coordinator
                .revoke(&mut other.store, s.worker)
                .unwrap();
        }
        s.coord.server.tick().await;
        assert_eq!(running.exit().await, Exit::Revoked);
        // It doesn't come back.
        assert!(!s.coord.connected(s.worker));
    }

    /// Keys and their fencing tokens.
    type Leases = Arc<Mutex<Vec<([u8; 20], u64)>>>;

    /// Holds what it's re-granted; on a drain, reports each as found.
    #[derive(Clone, Default)]
    struct Holding {
        held: Leases,
        drained: Arc<Mutex<bool>>,
    }

    impl Work for Holding {
        fn event(&mut self, event: WorkerEvent) {
            if let WorkerEvent::Regranted(items) = event {
                for item in items {
                    if let lodestar_cluster::proto::GrantItem::Granted { key, token, .. } = item {
                        self.held.lock().unwrap().push((key, token));
                    }
                }
            }
        }

        async fn drain(&mut self) -> Vec<OutcomeItem> {
            *self.drained.lock().unwrap() = true;
            self.held
                .lock()
                .unwrap()
                .iter()
                .map(|&(key, token)| OutcomeItem {
                    key,
                    token,
                    outcome: Outcome::PeerFound { reason: 1 },
                })
                .collect()
        }
    }

    #[tokio::test]
    async fn a_drain_finishes_and_reports_the_leases_then_stops() {
        let s = joined().await;
        let work = Holding::default();
        let running = s.run(work.clone());
        s.until_connected(&s.coord).await;

        // A lease that comes back from another worker is re-granted here.
        let key = InfoHash([7; 20]);
        let authority = s.coord.server.authority();
        let elsewhere = WorkerId(999);
        authority.claim(
            elsewhere,
            Claim {
                key,
                source: SourceId::new(0).unwrap(),
                strategy: 0,
                at: s.clock.now_secs(),
            },
            s.clock.now_secs(),
        );
        assert_eq!(authority.evict(elsewhere), 1);
        s.coord.server.tick().await;
        until("re-granted here", || {
            let held = work.held.lock().unwrap().clone();
            (!held.is_empty(), held)
        })
        .await;

        assert!(s.coord.server.drain(s.worker));
        assert_eq!(running.exit().await, Exit::Drained);
        assert!(*work.drained.lock().unwrap());
        // Reported, so the lease ended with its outcome rather than going
        // back for a re-grant.
        let snap = s.coord.server.snapshot();
        assert_eq!((snap.outcomes, snap.pending), (1, 0), "{snap:?}");
        assert!(s.coord.server.lease(&key).is_none());
        assert!(s.lines.all().contains("draining"));
    }

    #[tokio::test]
    async fn an_expired_certificate_stops_before_dialling() {
        let s = joined().await;
        s.clock.advance(Duration::from_secs(
            u64::try_from(LEAF_LIFETIME_SECS + 1).unwrap(),
        ));
        let running = s.run(Idle);
        assert_eq!(running.exit().await, Exit::Expired);
        assert_eq!(s.coord.server.snapshot().sessions, 0);
    }

    #[test]
    fn which_stops_end_the_worker() {
        let table = [
            (StopReason::Revoked, Some(Exit::Revoked)),
            (
                StopReason::VersionMismatch {
                    coordinator_major: 2,
                },
                Some(Exit::Outdated {
                    coordinator_major: 2,
                }),
            ),
            (StopReason::IdentityMismatch, Some(Exit::IdentityMismatch)),
            (StopReason::Drained, Some(Exit::Drained)),
            (StopReason::Replaced, Some(Exit::Replaced)),
            // Passing: connect again.
            (StopReason::Protocol, None),
            (StopReason::HeartbeatTimeout, None),
            (StopReason::Shutdown, None),
        ];
        for (reason, want) in table {
            assert_eq!(exit_for(reason), want, "{reason:?}");
        }
    }

    #[tokio::test]
    async fn a_revocation_after_the_certificate_ran_out_reads_as_expired() {
        let s = joined().await;
        let worker = Worker {
            layout: s.layout.clone(),
            creds: s.layout.load().unwrap().unwrap(),
            connect: s.dial.clone(),
            clock: s.clock.clone(),
            settings: settings(),
            report: s.lines.report(),
            jitter: || 0,
            wait: sleep(),
        };
        assert_eq!(worker.or_expired(Exit::Revoked), Exit::Revoked);
        assert_eq!(worker.or_expired(Exit::Drained), Exit::Drained);
        s.clock.advance(Duration::from_secs(
            u64::try_from(LEAF_LIFETIME_SECS + 1).unwrap(),
        ));
        assert_eq!(worker.or_expired(Exit::Revoked), Exit::Expired);
        assert_eq!(worker.or_expired(Exit::Replaced), Exit::Replaced);
    }

    #[tokio::test]
    async fn a_renewal_that_cant_be_saved_is_kept_and_saved_later() {
        let s = joined().await;
        let not_after = s.layout.load().unwrap().unwrap().not_after();
        let running = s.run(Idle);
        s.until_connected(&s.coord).await;
        let sessions = s.coord.server.snapshot().sessions;
        // The save can't replace its temporary file.
        let blocker = s.layout.cluster().join("credentials.tmp");
        std::fs::create_dir(&blocker).unwrap();
        std::fs::write(blocker.join("x"), b"").unwrap();
        s.clock.advance(Duration::from_secs(
            u64::try_from(LEAF_LIFETIME_SECS / 2).unwrap(),
        ));
        until("connected on the unsaved renewal", || {
            let snap = s.coord.server.snapshot();
            (
                snap.sessions > sessions
                    && s.coord.connected(s.worker)
                    && s.lines
                        .all()
                        .contains("couldn't save the renewed credentials"),
                snap.sessions,
            )
        })
        .await;
        assert_eq!(s.layout.load().unwrap().unwrap().not_after(), not_after);
        // Fixed: the next check saves it.
        std::fs::remove_dir_all(&blocker).unwrap();
        until("saved", || {
            let now = s.layout.load().unwrap().unwrap().not_after();
            (now > not_after, now)
        })
        .await;
        assert_eq!(running.shutdown().await, Exit::Shutdown);
    }

    #[test]
    fn backoff_doubles_to_the_cap_with_bounded_jitter() {
        let mut b = Backoff::new(Duration::from_secs(1), Duration::from_secs(120));
        let low: Vec<u64> = (0..10).map(|_| b.next(0).as_millis() as u64).collect();
        assert_eq!(
            low,
            [
                500, 1000, 2000, 4000, 8000, 16000, 32000, 60000, 60000, 60000
            ]
        );
        b.reset();
        assert_eq!(
            b.next(500),
            Duration::from_millis(1000),
            "the top of the step"
        );
        for jitter in [0, 1, 12_345, u64::MAX] {
            for _ in 0..40 {
                let d = b.next(jitter);
                assert!(d >= Duration::from_millis(500) && d <= Duration::from_secs(120));
            }
        }
        // Many attempts never overflow.
        for _ in 0..10_000 {
            assert!(b.next(7) <= Duration::from_secs(120));
        }
    }

    /// Always fails.
    struct Down;

    impl Connect for Down {
        fn link(
            &self,
            _creds: &Credentials,
        ) -> impl Future<Output = Result<WorkerLink, ClientError>> + Send {
            std::future::ready(Err(ClientError::Io(std::io::ErrorKind::ConnectionRefused)))
        }
    }

    /// A "coordinator" that welcomes each session, then drops it at once.
    struct Flapping;

    impl Connect for Flapping {
        fn link(
            &self,
            _creds: &Credentials,
        ) -> impl Future<Output = Result<WorkerLink, ClientError>> + Send {
            let (mut coord, worker) = lodestar_cluster::local_pair(16);
            tokio::spawn(async move {
                if let Ok(Some(lodestar_cluster::proto::ToCoordinator::Hello(h))) =
                    coord.recv().await
                {
                    let welcome = lodestar_cluster::proto::Welcome {
                        major: h.major,
                        minor: h.minor,
                        worker: h.worker,
                        heartbeat_ms: 60_000,
                        lease_ttl_secs: 600,
                        renew_now: false,
                    };
                    let _ = coord
                        .send(lodestar_cluster::proto::ToWorker::Welcome(welcome))
                        .await;
                }
                coord.close().await;
            });
            std::future::ready(Ok(worker))
        }
    }

    /// The waits a worker on `connect` asks for, until it has asked `n`.
    async fn waits_of<C: Connect + 'static>(
        connect: C,
        stable_after: Duration,
        n: usize,
    ) -> Vec<u128> {
        let dir = tempfile::tempdir().unwrap();
        let layout = Layout::new(dir.path());
        let clock = Arc::new(ManualClock::starting_now());
        layout
            .save(&crate::worker::tests::credentials(&clock))
            .unwrap();
        let waits = Arc::new(Mutex::new(Vec::new()));
        let seen = waits.clone();
        let lines = Lines::default();
        let worker = Worker {
            layout: layout.clone(),
            creds: layout.load().unwrap().unwrap(),
            connect,
            clock: clock.clone(),
            settings: Settings {
                backoff_base: Duration::from_secs(1),
                backoff_cap: Duration::from_secs(8),
                stable_after,
                ..Settings::default()
            },
            report: lines.report(),
            jitter: || 0,
            wait: Arc::new(move |d| {
                seen.lock().unwrap().push(d.as_millis());
                Box::pin(tokio::task::yield_now())
            }),
        };
        let (stop, rx) = oneshot::channel::<()>();
        let exit = tokio::spawn(worker.run(Idle, async move {
            let _ = rx.await;
        }));
        until("enough waits", || {
            let w = waits.lock().unwrap().clone();
            (w.len() >= n || exit.is_finished(), w)
        })
        .await;
        let _ = stop.send(());
        assert_eq!(exit.await.unwrap(), Exit::Shutdown, "{}", lines.all());
        let w = waits.lock().unwrap().clone();
        w[..n].to_vec()
    }

    #[tokio::test]
    async fn a_session_dropped_at_once_doesnt_reset_the_backoff() {
        let w = waits_of(Flapping, Duration::from_secs(60), 5).await;
        assert_eq!(w, [500, 1000, 2000, 4000, 4000]);
        // One that lasted resets it each time.
        let w = waits_of(Flapping, Duration::ZERO, 3).await;
        assert_eq!(w, [500, 500, 500]);
    }

    /// The waits between attempts follow the back-off: 0.5 s, 1 s, 2 s …
    /// with no jitter, capped. Each is recorded, not waited.
    #[tokio::test]
    async fn reconnect_waits_follow_the_backoff() {
        let w = waits_of(Down, Duration::from_secs(60), 6).await;
        assert_eq!(w, [500, 1000, 2000, 4000, 4000, 4000]);
    }
}
