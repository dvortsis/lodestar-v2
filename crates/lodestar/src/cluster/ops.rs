//! The workers API's side in the binary (architecture §19.6, §19.7;
//! workers plan WK-14): [`Workers`] answers `lodestar_api::workers` from
//! the cluster server and the placement planner, so the API crate never
//! reaches into cluster internals.
//!
//! - **The list** is the server's fleet snapshot joined with the
//!   certificates on record (for names, and for workers that haven't
//!   connected since this start) and the saved settings. Revoked workers
//!   aren't listed. Nothing in it is a peer address or key material.
//! - **Settings are saved** (pin, intensity, budget, pool cap and a
//!   pause) as one `settings` row per worker, `workers.prefs.<id>`, and
//!   re-applied when the coordinator starts: settings to the planner, and
//!   a pause to every cluster server as soon as it's built (turning
//!   workers off and on builds a new one), so a restart never un-pauses
//!   a worker the admin stopped. They're kept outside `cluster.`: any row
//!   there counts as "the cluster PKI exists". A row that doesn't read
//!   back is skipped with a warning (`workers.prefs_skipped`).
//! - **Before the worker runtime (WK-10)** pins, budgets and intensity are
//!   saved and planned, but nothing sends `Assign` yet, so workers don't
//!   apply them until WK-10's tick runs [`Placement::sync`]. Pause, drain,
//!   resume and revoke act at once: they're the cluster server's.
//! - **Revoke** stops the session and takes the leases back
//!   (`ClusterServer::revoke_worker`), then forgets the worker in the
//!   planner and deletes its row: disconnect first, so the next sync
//!   can't rejoin it with the defaults (#560's delta review).
//! - **No token is kept or logged.** `create_token` hands the one copy to
//!   the API, which returns it once.
//! - **Quarantine, release and purge** (WK-13, §19.4) go through the
//!   shared [`Standing`](super::quarantine::Standing): the row is saved
//!   and in force (the intake refuses the worker) before the cluster
//!   server pauses it and takes its leases back. A quarantine pause is the
//!   standing's, not the saved `paused` flag, so a release lifts it
//!   without ending a pause the admin set. A purge refuses the worker for
//!   good first, then revokes it as `revoke` does, then deletes what it
//!   stored step by step.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use lodestar_api::dto::workers::{
    DhtPin as PinDto, PurgeTorrents, QuarantineReason, Worker, WorkerBudget, WorkerIntensity,
    WorkerList, WorkerPatch, WorkerPurgePreview, WorkerQuarantine, WorkerRevoked,
    WorkerStatus as StatusDto,
};
use lodestar_api::ops::BoxFuture;
use lodestar_api::workers::{
    NewToken, PurgeBegun, PurgeFinished, PurgeStep, UnattributedStep, WorkersApi, WorkersError,
    display_name_valid,
};
use lodestar_cluster::assign::{Budget, Intensity};
use lodestar_cluster::placement::{DhtPin, WorkerSettings};
use lodestar_cluster::{
    ClusterError, ClusterServer, IssuedCert, JOIN_TOKEN_TTL_SECS, WorkerId, WorkerStatus,
};
use lodestar_store::{Store, StoreConfig};
use serde::{Deserialize, Serialize};

use super::placement::{Placement, PrefsFull};
use super::quarantine::{Reason, Standing};
use super::serve::ClusterHandle;
use crate::logging::events;

/// How often the follower checks for a newly built cluster server, to
/// re-apply saved pauses to it.
const FOLLOW_EVERY: Duration = Duration::from_millis(100);
/// How often the follower tries again to save a floor pause whose save
/// failed.
const RETRY_EVERY: Duration = Duration::from_secs(5);

/// How long after a purge revokes the worker its finish waits for what the
/// worker sent before to settle: the writer commits a batch within its
/// `batch_wait` (250 ms) and flushes held counts every `flush_every`
/// (5 s), so three flushes' worth with room for a busy writer. Measured
/// on the monotonic clock from the revoke, so a wall-clock step can't
/// stretch or skip it.
pub const PURGE_SETTLE: Duration = Duration::from_secs(15);

/// Each worker's saved settings: `workers.prefs.<id>`.
pub const PREFS_PREFIX: &str = "workers.prefs.";

fn prefs_key(worker: WorkerId) -> String {
    format!("{PREFS_PREFIX}{}", worker.0)
}

/// Each worker's display name, as plain text: `workers.label.<id>`. A row
/// of its own, so the prefs row's format (v1, which refuses unknown
/// fields) stays readable by older builds.
pub const LABEL_PREFIX: &str = "workers.label.";

fn label_key(worker: WorkerId) -> String {
    format!("{LABEL_PREFIX}{}", worker.0)
}

/// One worker's saved settings, as its row holds them (JSON, version 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Saved {
    v: u8,
    dht_off: bool,
    intensity: u8,
    cpu_permille: u16,
    ram_mb: u32,
    up_kbps: u32,
    down_kbps: u32,
    pool_cap: u32,
    paused: bool,
}

impl Default for Saved {
    fn default() -> Saved {
        Saved::from_parts(DhtPin::Auto, WorkerSettings::default())
    }
}

impl Saved {
    fn from_parts(pin: DhtPin, s: WorkerSettings) -> Saved {
        Saved {
            v: 1,
            dht_off: pin == DhtPin::Off,
            intensity: match s.intensity {
                Intensity::Low => 0,
                Intensity::Balanced => 1,
                Intensity::Aggressive => 2,
            },
            cpu_permille: s.budget.cpu_permille,
            ram_mb: s.budget.ram_mb,
            up_kbps: s.budget.up_kbps,
            down_kbps: s.budget.down_kbps,
            pool_cap: s.pool_cap,
            paused: false,
        }
    }

    fn pin(&self) -> DhtPin {
        if self.dht_off {
            DhtPin::Off
        } else {
            DhtPin::Auto
        }
    }

    fn intensity(&self) -> Intensity {
        match self.intensity {
            0 => Intensity::Low,
            2 => Intensity::Aggressive,
            _ => Intensity::Balanced,
        }
    }

    fn settings(&self) -> WorkerSettings {
        WorkerSettings {
            budget: Budget {
                cpu_permille: self.cpu_permille,
                ram_mb: self.ram_mb,
                up_kbps: self.up_kbps,
                down_kbps: self.down_kbps,
            },
            intensity: self.intensity(),
            pool_cap: self.pool_cap,
        }
    }

    /// A row this version wrote, within the API's ranges; anything else is
    /// skipped (the worker gets the defaults) rather than trusted.
    pub(crate) fn parse(text: &str) -> Option<Saved> {
        let s: Saved = serde_json::from_str(text).ok()?;
        let ok = s.v == 1
            && s.intensity <= 2
            && lodestar_api::workers::CPU_PERMILLE.contains(&s.cpu_permille)
            && lodestar_api::workers::RAM_MB.contains(&s.ram_mb)
            && lodestar_api::workers::KBPS.contains(&s.up_kbps)
            && lodestar_api::workers::KBPS.contains(&s.down_kbps)
            && lodestar_api::workers::POOL_CAP.contains(&s.pool_cap);
        ok.then_some(s)
    }

    /// Whether a row that doesn't parse may hold a pause: unless it's JSON
    /// that says `"paused": false`, it's read as paused (fails closed).
    pub(crate) fn maybe_paused(text: &str) -> bool {
        serde_json::from_str::<serde_json::Value>(text)
            .ok()
            .and_then(|v| v.get("paused").and_then(serde_json::Value::as_bool))
            != Some(false)
    }

    /// Saved paused (the cluster tick seeds a new server with it, WK-10d).
    pub(crate) fn paused(&self) -> bool {
        self.paused
    }

    fn text(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    fn apply(&mut self, p: &WorkerPatch) {
        if let Some(pin) = p.dht {
            self.dht_off = pin == PinDto::Off;
        }
        if let Some(i) = p.intensity {
            self.intensity = match i {
                WorkerIntensity::Low => 0,
                WorkerIntensity::Balanced => 1,
                WorkerIntensity::Aggressive => 2,
            };
        }
        if let Some(b) = p.budget {
            self.cpu_permille = b.cpu_permille;
            self.ram_mb = b.ram_mb;
            // Not supported: one saved by an earlier build goes with the
            // budget it was part of.
            self.up_kbps = 0;
            self.down_kbps = 0;
        }
        if let Some(cap) = p.pool_cap {
            self.pool_cap = cap;
        }
    }
}

/// The workers API over the cluster port and the planner.
pub struct Workers {
    cluster: ClusterHandle,
    placement: Arc<Placement>,
    /// A read-write connection for the settings rows and a purge's steps.
    store: Arc<Mutex<Store>>,
    /// Every worker's quarantine and purge (WK-13), shared with the
    /// intake and the pause source.
    standing: Arc<Standing>,
    /// A connection of its own for the remote torrents no worker is
    /// recorded for, whose reads scan `torrents` (WK-12's note): opened
    /// when first needed, so the settings rows never wait on one.
    unattributed: Arc<Mutex<Option<Store>>>,
    /// [`PURGE_SETTLE`], in milliseconds; tests shorten it.
    settle: std::sync::atomic::AtomicU64,
    /// When each purge begun in this process revoked its worker, on the
    /// monotonic clock: its finish settles from there. Every finish
    /// follows a begin in the same process (a purge cut short is begun
    /// again), so a missing entry only settles from now.
    revoked: Mutex<BTreeMap<WorkerId, std::time::Instant>>,
    saved: Mutex<BTreeMap<WorkerId, Saved>>,
    /// Display names, as their rows hold them.
    labels: Mutex<BTreeMap<WorkerId, String>>,
    /// Floor-budget pauses whose save failed: applied like saved ones, and
    /// saved again by the follower (at most every [`RETRY_EVERY`]) until
    /// they land. An admin's resume or revoke ends them.
    unsaved: Mutex<BTreeSet<WorkerId>>,
    /// Pauses held in memory only, never written: a saved row this start
    /// couldn't read (read as paused, failing closed; the row itself is
    /// left alone), or a paused row the planner had no room for. Applied
    /// like saved ones; an admin's resume or revoke ends them.
    held: Mutex<BTreeSet<WorkerId>>,
    /// When the follower last tried to save `unsaved`.
    retried: Mutex<Option<std::time::Instant>>,
    /// The server saved pauses were last applied to.
    applied_to: Mutex<Weak<ClusterServer>>,
    /// Itself, for work a request starts that must finish whether or not
    /// the request is dropped (a purge's start).
    me: Weak<Workers>,
    /// Held across every change to a worker's settings, from reading them
    /// to the row being written, so concurrent PATCH, pause, resume and
    /// revoke calls can't lose each other's changes or land out of order.
    edits: tokio::sync::Mutex<()>,
}

impl std::fmt::Debug for Workers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Workers").finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn failed(e: impl std::fmt::Display) -> WorkersError {
    WorkersError::Failed(e.to_string())
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

impl Workers {
    /// Opens its own store connection on `db`, reads every saved worker's
    /// settings and applies them to `placement`, so a restarted
    /// coordinator plans each worker as the admin left it. Rows that
    /// don't parse, or past `MAX_WORKERS`, are skipped.
    ///
    /// It spawns a follower (on the current Tokio runtime) that applies
    /// saved pauses to each new cluster server; it ends with the last
    /// `Arc`.
    pub fn open(
        cluster: ClusterHandle,
        placement: Arc<Placement>,
        db: &Path,
        config: StoreConfig,
    ) -> Result<Arc<Workers>, lodestar_store::Error> {
        let store = Store::open(db, config)?;
        let mut saved = BTreeMap::new();
        let mut held = BTreeSet::new();
        for (key, text) in store.settings_with_prefix(PREFS_PREFIX)? {
            let Some(id) = key
                .strip_prefix(PREFS_PREFIX)
                .and_then(|id| id.parse::<u32>().ok())
                .filter(|&id| id != 0)
            else {
                continue;
            };
            let w = WorkerId(id);
            let Some(s) = Saved::parse(&text) else {
                lodestar_log::log_event!(
                    events::WORKERS_PREFS_SKIPPED,
                    worker = lodestar_log::Count(u64::from(id))
                );
                // Its settings go back to the defaults, but not its pause:
                // a row that can't be read is read as paused.
                if Saved::maybe_paused(&text) {
                    held.insert(w);
                }
                continue;
            };
            if placement.set_settings(w, s.settings()).is_ok() && placement.pin(w, s.pin()).is_ok()
            {
                saved.insert(w, s);
            } else if s.paused {
                held.insert(w);
            }
        }
        // A row that isn't a valid name (edited by hand, say) is left
        // alone and not shown.
        let labels = store
            .settings_with_prefix(LABEL_PREFIX)?
            .into_iter()
            .filter_map(|(key, text)| {
                let id = key.strip_prefix(LABEL_PREFIX)?.parse::<u32>().ok()?;
                (id != 0 && display_name_valid(&text)).then_some((WorkerId(id), text))
            })
            .collect();
        let standing = cluster.standing().clone();
        let workers = Arc::new_cyclic(|me| Workers {
            me: me.clone(),
            cluster,
            placement,
            store: Arc::new(Mutex::new(store)),
            standing,
            unattributed: Arc::new(Mutex::new(None)),
            settle: std::sync::atomic::AtomicU64::new(PURGE_SETTLE.as_millis() as u64),
            revoked: Mutex::new(BTreeMap::new()),
            saved: Mutex::new(saved),
            labels: Mutex::new(labels),
            unsaved: Mutex::new(BTreeSet::new()),
            held: Mutex::new(held),
            retried: Mutex::new(None),
            applied_to: Mutex::new(Weak::new()),
            edits: tokio::sync::Mutex::new(()),
        });
        // A worker over its floor budget: the sink has paused it and taken
        // its leases back; this saves the pause (#607's review). With
        // `Workers` gone, or no runtime, the in-memory pause still stands.
        let floor = Arc::downgrade(&workers);
        workers.cluster.on_floor_over_budget(Arc::new(move |w| {
            let (Some(workers), Ok(rt)) = (floor.upgrade(), tokio::runtime::Handle::try_current())
            else {
                return;
            };
            rt.spawn(async move {
                workers.save_floor_pause(w).await;
            });
        }));
        // A failed re-verification quarantines its worker (WK-13b).
        workers
            .cluster
            .on_reverify_failed(Arc::new(ReverifyVerdicts(Arc::downgrade(&workers))));
        // Every session start asks it, on this server and on every server
        // started later (before it serves), so a pause stands whatever a
        // server forgot.
        let me = Arc::downgrade(&workers);
        workers.cluster.set_pause_source(Arc::new(move |w| {
            me.upgrade().is_some_and(|ws| ws.is_paused(w))
        }));
        let weak = Arc::downgrade(&workers);
        tokio::spawn(async move {
            while let Some(w) = weak.upgrade() {
                w.follow();
                w.save_unsaved().await;
                drop(w);
                tokio::time::sleep(FOLLOW_EVERY).await;
            }
        });
        workers.follow();
        Ok(workers)
    }

    /// Applies every saved pause to the cluster server, once per server.
    /// A server is built whenever workers are turned on, with an empty
    /// fleet; `ClusterServer::pause` marks a worker before it connects.
    fn follow(&self) -> Option<Arc<ClusterServer>> {
        let server = self.cluster.server()?;
        let mut last = lock(&self.applied_to);
        if !std::ptr::eq(last.as_ptr(), Arc::as_ptr(&server)) {
            for (w, s) in lock(&self.saved).iter() {
                if s.paused {
                    server.pause(*w);
                }
            }
            for w in lock(&self.unsaved).iter().chain(lock(&self.held).iter()) {
                server.pause(*w);
            }
            for w in self.standing.refused_workers() {
                server.pause(w);
            }
            // Again here, in case the server started while the source
            // was being set.
            if let Some(source) = self.cluster.pause_source() {
                server.set_pause_source(source);
            }
            *last = Arc::downgrade(&server);
        }
        Some(server)
    }

    /// Whether `w`'s pause is in force: saved, held unsaved, or a
    /// quarantine's or purge's.
    fn is_paused(&self, w: WorkerId) -> bool {
        self.admin_paused(w) || self.standing.get(w).refused()
    }

    /// Whether a pause the admin (or the floor budget) set is in force:
    /// saved, or held unsaved. A release leaves these standing.
    fn admin_paused(&self, w: WorkerId) -> bool {
        lock(&self.saved).get(&w).is_some_and(|s| s.paused)
            || lock(&self.unsaved).contains(&w)
            || lock(&self.held).contains(&w)
    }

    /// Saves each pause held unsaved, until it lands. One for a worker
    /// gone meanwhile is dropped. Failures stay quiet here: the first was
    /// logged.
    async fn save_unsaved(&self) {
        if lock(&self.unsaved).is_empty() {
            return;
        }
        {
            let mut last = lock(&self.retried);
            if last.is_some_and(|at| at.elapsed() < RETRY_EVERY) {
                return;
            }
            *last = Some(std::time::Instant::now());
        }
        let Some(server) = self.cluster.server() else {
            return;
        };
        let certs = server.try_certificates().await;
        self.save_unsaved_with(&server, certs).await;
    }

    /// One round of [`save_unsaved`](Self::save_unsaved), given the
    /// certificate lookup's answer. A failed lookup (`None`) skips the
    /// round and keeps every held pause. A worker is gone only when it
    /// isn't connected and the lookup found no certificate of it that
    /// stands; its pause is then dropped.
    async fn save_unsaved_with(&self, server: &ClusterServer, certs: Option<Vec<IssuedCert>>) {
        let Some(certs) = certs else {
            return;
        };
        let now = unix_now();
        let standing: BTreeSet<WorkerId> = certs
            .into_iter()
            .filter(|c| !c.revoked && now <= c.not_after)
            .map(|c| c.worker)
            .collect();
        let connected: BTreeSet<WorkerId> = server
            .snapshot()
            .workers
            .into_iter()
            .filter(|s| s.connected)
            .map(|s| s.worker)
            .collect();
        let pending: Vec<WorkerId> = lock(&self.unsaved).iter().copied().collect();
        for w in pending {
            let _edit = self.edits.lock().await;
            if !lock(&self.unsaved).contains(&w) {
                continue;
            }
            let gone = !standing.contains(&w) && !connected.contains(&w);
            if gone || self.set_paused(w, true).await.is_ok() {
                lock(&self.unsaved).remove(&w);
            }
        }
    }

    /// The planner this API pins and budgets; WK-10's tick syncs it.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn placement(&self) -> &Arc<Placement> {
        &self.placement
    }

    /// The cluster server, or `Off` while "Allow workers" is off: there's
    /// nothing to act on then (turn workers on to revoke one).
    fn server(&self) -> Result<Arc<ClusterServer>, WorkersError> {
        self.follow().ok_or(WorkersError::Off)
    }

    fn saved(&self, w: WorkerId) -> Saved {
        lock(&self.saved).get(&w).copied().unwrap_or_default()
    }

    /// Writes (or with `None`, deletes) a worker's row.
    async fn persist(&self, w: WorkerId, s: Option<Saved>) -> Result<(), WorkersError> {
        self.persist_with(w, s, None).await
    }

    /// Writes a worker's row and, with `label`, its display name's row
    /// (`Some(None)` deletes it), in one transaction. Deleting the row
    /// (`None`, a revoke or purge) deletes the display name's too.
    async fn persist_with(
        &self,
        w: WorkerId,
        s: Option<Saved>,
        label: Option<Option<String>>,
    ) -> Result<(), WorkersError> {
        let store = self.store.clone();
        let (key, label_key) = (prefs_key(w), label_key(w));
        tokio::task::spawn_blocking(move || {
            let mut store = lock(&store);
            let text = s.map(|s| s.text());
            let mut set: Vec<(&str, &str)> = Vec::new();
            let mut remove: Vec<&str> = Vec::new();
            match &text {
                Some(text) => set.push((&key, text)),
                None => remove.extend([key.as_str(), label_key.as_str()]),
            }
            match (&text, &label) {
                (Some(_), Some(Some(name))) => set.push((&label_key, name)),
                (Some(_), Some(None)) => remove.push(&label_key),
                _ => {}
            }
            store.update_settings_text(&set, &remove)
        })
        .await
        .map_err(failed)?
        .map_err(failed)
    }

    /// Every worker this coordinator knows: connected since it started, or
    /// holding a certificate that isn't revoked. With the newest name.
    async fn known(&self, server: &ClusterServer) -> BTreeMap<WorkerId, Known> {
        let mut out: BTreeMap<WorkerId, Known> = BTreeMap::new();
        let certs: Vec<IssuedCert> = server.certificates().await;
        for c in certs.into_iter().filter(|c| !c.revoked) {
            // Sorted by expiry: the last is the newest.
            out.entry(c.worker).or_default().name = Some(c.name);
        }
        for s in server.snapshot().workers {
            if s.worker == WorkerId::LOCAL {
                continue;
            }
            // Connected now, or holding a certificate that stands: an entry
            // with neither (revoked, expired, or a saved pause for a worker
            // whose certificate is gone) isn't a worker any more.
            if !s.connected && !out.contains_key(&s.worker) {
                continue;
            }
            let w = s.worker;
            out.entry(w).or_default().status = Some(s);
        }
        out
    }

    async fn one(&self, server: &ClusterServer, w: WorkerId) -> Result<Worker, WorkersError> {
        let known = self.known(server).await;
        let k = known.get(&w).ok_or(WorkersError::UnknownWorker)?;
        Ok(self.dto(w, k))
    }

    fn dto(&self, w: WorkerId, k: &Known) -> Worker {
        let s = self.saved(w);
        let st = k.status.as_ref();
        let record = self.standing.get(w);
        let quarantine = record.quarantined().then_some(match record.quarantined {
            Some((since, Reason::Admin)) => WorkerQuarantine {
                since: Some(since),
                reason: QuarantineReason::Admin,
            },
            Some((since, Reason::ReverifyFailed)) => WorkerQuarantine {
                since: Some(since),
                reason: QuarantineReason::ReverifyFailed,
            },
            None => WorkerQuarantine {
                since: None,
                reason: QuarantineReason::Unreadable,
            },
        });
        let live = st.filter(|s| s.last_seen_ms > 0);
        Worker {
            budget: WorkerBudget {
                cpu_permille: s.cpu_permille,
                down_kbps: s.down_kbps,
                ram_mb: s.ram_mb,
                up_kbps: s.up_kbps,
            },
            claimed: live.map(|s| s.stats.claimed),
            clock_offset_ms: live.map(|s| s.offset_ms),
            connected_since: st
                .and_then(|s| s.connected_since_ms)
                .map(|ms| ms.div_euclid(1000)),
            clock_skewed: st.is_some_and(|s| s.skewed),
            cpu_permille: live.map(|s| s.stats.cpu_permille),
            dht: match s.pin() {
                DhtPin::Auto => PinDto::Auto,
                DhtPin::Off => PinDto::Off,
            },
            display_name: lock(&self.labels).get(&w).cloned(),
            drained: st.is_some_and(|s| s.draining && !s.connected),
            external_ips: st
                .map(|s| s.external_ips.iter().map(ToString::to_string).collect())
                .unwrap_or_default(),
            fetched: live.map(|s| s.stats.fetched),
            id: w.0,
            intensity: match s.intensity() {
                Intensity::Low => WorkerIntensity::Low,
                Intensity::Balanced => WorkerIntensity::Balanced,
                Intensity::Aggressive => WorkerIntensity::Aggressive,
            },
            last_seen_at: live.map(|s| s.last_seen_ms.div_euclid(1000)),
            leases: st.map_or(0, |s| s.leases as u64),
            name: k.name.clone(),
            // The admin's pause (or the floor budget's): a quarantine's
            // shows as `quarantine`.
            paused: self.admin_paused(w) || (quarantine.is_none() && st.is_some_and(|s| s.paused)),
            pool_cap: s.pool_cap,
            processed: live.map(|s| s.stats.processed),
            quarantine,
            rss_mb: live.map(|s| s.stats.rss_mb),
            spool_bytes: live.map(|s| s.stats.spool_bytes),
            // Quarantined wins, connected or not: nothing it sends counts.
            // Draining wins over paused: it's the one that ends the session.
            status: match st {
                _ if quarantine.is_some() => StatusDto::Quarantined,
                Some(s) if s.connected && s.draining => StatusDto::Draining,
                Some(s) if s.connected && s.paused => StatusDto::Paused,
                Some(s) if s.connected => StatusDto::Online,
                _ => StatusDto::Offline,
            },
            version: st.and_then(|s| s.version.clone()),
            // The worker's word, and only while its session lasts.
            vpn_down: st.is_some_and(|s| s.connected && s.vpn_down),
        }
    }

    /// The worker, if this coordinator knows it, else `UnknownWorker`.
    async fn check(&self, server: &ClusterServer, w: WorkerId) -> Result<Known, WorkersError> {
        self.known(server)
            .await
            .remove(&w)
            .ok_or(WorkersError::UnknownWorker)
    }

    async fn list_now(&self) -> Result<WorkerList, WorkersError> {
        let Some(server) = self.follow() else {
            return Ok(WorkerList::new(
                false,
                self.cluster.start_failure(),
                Vec::new(),
            ));
        };
        let workers = self
            .known(&server)
            .await
            .iter()
            .map(|(w, k)| self.dto(*w, k))
            .collect();
        Ok(WorkerList::new(
            self.cluster.allowed(),
            self.cluster.start_failure(),
            workers,
        ))
    }

    async fn token_now(&self, name: String) -> Result<NewToken, WorkersError> {
        let (Some(server), Some(addr)) = (self.cluster.server(), self.cluster.local_addr()) else {
            return Err(WorkersError::Off);
        };
        let token = server.create_join_token(&name).await.map_err(|e| match e {
            ClusterError::InvalidName => WorkersError::BadName,
            ClusterError::NameInUse => WorkersError::NameInUse,
            ClusterError::TooManyTokens => WorkersError::TooManyTokens,
            other => failed(other),
        })?;
        lodestar_log::log_event!(events::WORKERS_TOKEN_CREATED);
        Ok(NewToken {
            token: token.expose().to_string(),
            name,
            expires_at: unix_now() + JOIN_TOKEN_TTL_SECS,
            port: addr.port(),
        })
    }

    async fn drain_now(&self, w: WorkerId) -> Result<Worker, WorkersError> {
        let server = self.server()?;
        self.check(&server, w).await?;
        if !server.drain(w) {
            return Err(WorkersError::NotConnected);
        }
        self.one(&server, w).await
    }

    /// Pauses a known worker, connected or not, and saves it.
    async fn pause_now(&self, w: WorkerId) -> Result<Worker, WorkersError> {
        let _edit = self.edits.lock().await;
        let server = self.server()?;
        self.check(&server, w).await?;
        self.set_paused(w, true).await?;
        // The server serving now: one built meanwhile already had the
        // saved pause applied by `follow`.
        self.server()?.pause(w);
        self.one(&server, w).await
    }

    /// Ends a drain and a pause, and saves it. A quarantined (or purged)
    /// worker is refused: only a release lifts a quarantine.
    async fn resume_now(&self, w: WorkerId) -> Result<Worker, WorkersError> {
        let _edit = self.edits.lock().await;
        let server = self.server()?;
        self.check(&server, w).await?;
        if self.standing.get(w).refused() {
            return Err(WorkersError::Quarantined);
        }
        if lock(&self.held).contains(&w) {
            self.release_held(w).await?;
        }
        self.set_paused(w, false).await?;
        lock(&self.unsaved).remove(&w);
        lock(&self.held).remove(&w);
        self.server()?.resume(w);
        self.one(&server, w).await
    }

    /// Saves the pause of a worker the sink paused for too many floor
    /// reports. A failure is logged once; the pause is then held unsaved
    /// (applied to every session, and saved again until it lands).
    ///
    /// Under `edits`, so it orders with an admin's calls (#607's review): a
    /// worker revoked meanwhile isn't saved again, and one an admin resumed
    /// meanwhile is paused again with the save, so the saved and live states
    /// agree.
    ///
    /// Returns the code it logged (`workers.pause_not_saved`), if any:
    /// `unknown_worker` for a worker removed meanwhile (#615's review),
    /// `prefs_full` or `failed` for a save that didn't land.
    async fn save_floor_pause(&self, w: WorkerId) -> Option<&'static str> {
        let _edit = self.edits.lock().await;
        let code = if let Some(server) = self.follow()
            && self.gone(&server, w).await
        {
            Some("unknown_worker")
        } else {
            let saved = self.set_paused(w, true).await;
            if let Some(server) = self.follow() {
                server.pause(w);
            }
            let code = saved.err().map(|e| match e {
                WorkersError::PrefsFull => "prefs_full",
                _ => "failed",
            });
            // Not saved: held, applied at every session start, and saved
            // again until it lands.
            if code.is_some() {
                lock(&self.unsaved).insert(w);
            }
            code
        };
        if let Some(code) = code {
            lodestar_log::log_event!(
                events::WORKERS_PAUSE_NOT_SAVED,
                worker = lodestar_log::Count(u64::from(w.0)),
                code = code
            );
        }
        code
    }

    /// Saves a pause or its end. The caller holds `edits`.
    async fn set_paused(&self, w: WorkerId, paused: bool) -> Result<(), WorkersError> {
        let mut s = self.saved(w);
        if s.paused == paused {
            return Ok(());
        }
        s.paused = paused;
        // A row is kept only for a worker the planner keeps settings for.
        if !self.placement.can_store(w) {
            return Err(WorkersError::PrefsFull);
        }
        // The row first: a failed write leaves the state as it was.
        self.persist(w, Some(s)).await?;
        lock(&self.saved).insert(w, s);
        Ok(())
    }

    async fn revoke_now(&self, w: WorkerId) -> Result<WorkerRevoked, WorkersError> {
        let _edit = self.edits.lock().await;
        let server = self.server()?;
        let known = self.check(&server, w).await?;
        // Disconnect (and take the leases back) first, then forget: a sync
        // in between can't rejoin it with the defaults.
        let (certificates, leases) = server.revoke_worker(w).await.map_err(failed)?;
        // Its floor reports not written yet go too (#607's review), and so
        // do the ones written: the owner's choice of 2026-11-14
        // (`docs/decisions/2026-11-14-X-sec-S6-02-03-r3.md`). Each key is
        // judged under the floor again by whoever fetches it next. A
        // delete that fails is tried again by the floor writer until it
        // lands; the revocation stands either way.
        let cluster = self.cluster.clone();
        let _ = tokio::task::spawn_blocking(move || cluster.revoke_floor_reports(w)).await;
        self.placement.forget(w);
        lock(&self.saved).remove(&w);
        lock(&self.labels).remove(&w);
        lock(&self.unsaved).remove(&w);
        lock(&self.held).remove(&w);
        // The revocation stands either way. A row left behind only gives
        // an id that can never reconnect its old settings at the next
        // start, so this failing doesn't fail the revoke.
        let _ = self.persist(w, None).await;
        lodestar_log::log_event!(
            events::WORKERS_REVOKED,
            worker = lodestar_log::Count(u64::from(w.0)),
            leases = lodestar_log::Count(leases as u64)
        );
        Ok(WorkerRevoked {
            certificates: certificates as u64,
            gone_within_secs: u32::try_from(server.heartbeat_interval().as_secs().max(1))
                .unwrap_or(u32::MAX),
            id: w.0,
            leases_returned: leases as u64,
            name: known.name,
        })
    }

    async fn update_now(&self, w: WorkerId, patch: WorkerPatch) -> Result<Worker, WorkersError> {
        let _edit = self.edits.lock().await;
        let server = self.server()?;
        self.check(&server, w).await?;
        let mut s = self.saved(w);
        s.apply(&patch);
        // A pause held in memory is written with the row, so it outlives
        // this process.
        s.paused |= self.held_or_unsaved(w);
        let full = |_: PrefsFull| WorkersError::PrefsFull;
        self.placement.set_settings(w, s.settings()).map_err(full)?;
        self.placement.pin(w, s.pin()).map_err(full)?;
        // The row first, as `set_paused` does. The planner was changed
        // above (it says whether there's room); a failed write is a 500
        // and the plan is corrected by the next PATCH or restart.
        self.persist_with(w, Some(s), patch.display_name.clone())
            .await?;
        lock(&self.saved).insert(w, s);
        match patch.display_name {
            Some(Some(name)) => {
                lock(&self.labels).insert(w, name);
            }
            Some(None) => {
                lock(&self.labels).remove(&w);
            }
            None => {}
        }
        lock(&self.held).remove(&w);
        lock(&self.unsaved).remove(&w);
        self.one(&server, w).await
    }

    /// Runs `f` on the settings connection, off the async runtime.
    async fn blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Store, &Standing) -> Result<T, lodestar_store::Error> + Send + 'static,
    ) -> Result<T, WorkersError> {
        let (store, standing) = (self.store.clone(), self.standing.clone());
        tokio::task::spawn_blocking(move || f(&mut lock(&store), &standing))
            .await
            .map_err(failed)?
            .map_err(failed)
    }

    /// Runs `f` on the connection kept for unattributed torrents, opening
    /// it first if needed.
    async fn unattributed<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Store) -> Result<T, lodestar_store::Error> + Send + 'static,
    ) -> Result<T, WorkersError> {
        let conn = self.unattributed.clone();
        let (db, config) = self.cluster.store_at();
        tokio::task::spawn_blocking(move || {
            let mut conn = lock(&conn);
            if conn.is_none() {
                *conn = Some(Store::open(&db, config)?);
            }
            match conn.as_mut() {
                Some(store) => f(store),
                None => unreachable!("opened above"),
            }
        })
        .await
        .map_err(failed)?
        .map_err(failed)
    }

    /// Quarantines a known worker, connected or not: saved and in force
    /// (the intake refuses it) first, then paused on the server serving
    /// now, with its leases taken back.
    async fn quarantine_now(&self, w: WorkerId) -> Result<Worker, WorkersError> {
        let _edit = self.edits.lock().await;
        let server = self.server()?;
        self.check(&server, w).await?;
        self.quarantine_for(w, Reason::Admin).await?;
        let server = self.server()?;
        self.one(&server, w).await
    }

    /// Quarantines `w` for `reason`: saved and in force first, then paused
    /// on the server serving now (if one is), with its leases taken back.
    /// The caller holds the edit lock.
    async fn quarantine_for(&self, w: WorkerId, reason: Reason) -> Result<(), WorkersError> {
        let fresh = !self.standing.get(w).quarantined();
        let now = unix_now();
        self.blocking(move |store, standing| standing.quarantine(store, w, reason, now))
            .await?;
        let leases = self.follow().map_or(0, |server| {
            server.pause(w);
            server.authority().evict(w)
        });
        if fresh {
            lodestar_log::log_event!(
                events::WORKERS_QUARANTINED,
                worker = lodestar_log::Count(u64::from(w.0)),
                reason = match reason {
                    Reason::Admin => "admin",
                    Reason::ReverifyFailed => "reverify_failed",
                },
                leases = lodestar_log::Count(leases as u64)
            );
        }
        Ok(())
    }

    /// A failed re-verification (WK-13b): `w` is quarantined, and only
    /// `w`. When the standing can't be saved, it's still paused on the
    /// server serving now, with its leases taken back, for this run; the
    /// next failed check tries the save again.
    async fn reverify_failed(&self, w: WorkerId) {
        let _edit = self.edits.lock().await;
        if self
            .quarantine_for(w, Reason::ReverifyFailed)
            .await
            .is_err()
            && let Some(server) = self.follow()
        {
            server.pause(w);
            server.authority().evict(w);
        }
    }

    /// Ends a known worker's quarantine. Its pause lifts unless the admin
    /// (or the floor budget) paused it too; a drain stands either way.
    async fn release_now(&self, w: WorkerId) -> Result<Worker, WorkersError> {
        let _edit = self.edits.lock().await;
        let server = self.server()?;
        self.check(&server, w).await?;
        let released = self
            .blocking(move |store, standing| standing.release(store, w, unix_now()))
            .await?;
        if released {
            let server = self.server()?;
            if !self.is_paused(w) {
                server.unpause(w);
            }
            lodestar_log::log_event!(
                events::WORKERS_RELEASED,
                worker = lodestar_log::Count(u64::from(w.0))
            );
        }
        self.one(&server, w).await
    }

    /// A worker a purge may target: any with a certificate on record,
    /// revoked or not, or a standing (a purge cut short after its
    /// certificate was gone). With its newest name and whether a
    /// certificate of it still stands.
    async fn purge_target(
        &self,
        server: &ClusterServer,
        w: WorkerId,
    ) -> Result<(Option<String>, bool), WorkersError> {
        let certs = server
            .try_certificates()
            .await
            .ok_or_else(|| failed("the certificate lookup failed"))?;
        let now = unix_now();
        let mine: Vec<&IssuedCert> = certs.iter().filter(|c| c.worker == w).collect();
        if mine.is_empty() && self.standing.get(w).is_empty() {
            return Err(WorkersError::UnknownWorker);
        }
        // Sorted by expiry: the last is the newest.
        let name = mine.last().map(|c| c.name.clone());
        let stands = mine.iter().any(|c| !c.revoked && now <= c.not_after);
        Ok((name, stands))
    }

    async fn purge_preview_now(
        &self,
        w: WorkerId,
        unattributed: bool,
    ) -> Result<WorkerPurgePreview, WorkersError> {
        let server = self.server()?;
        let (name, revokes) = self.purge_target(&server, w).await?;
        let stored = self
            .blocking(move |store, _| store.worker_torrents(w.0))
            .await?;
        let unattributed = if unattributed {
            let t = self
                .unattributed(|store| store.unattributed_remote_torrents())
                .await?;
            Some(PurgeTorrents {
                torrents: t.torrents,
                with_claims: t.with_claims,
            })
        } else {
            None
        };
        Ok(WorkerPurgePreview::new(
            w.0,
            name,
            revokes,
            PurgeTorrents {
                torrents: stored.torrents,
                with_claims: stored.with_claims,
            },
            stored.upgraded,
            unattributed,
        ))
    }

    /// Starts (or starts over) a purge: the worker is refused for good,
    /// saved and in force before anything else; then it's paused, revoked
    /// (its session stopped and its leases taken back) and forgotten, as
    /// [`revoke_now`](Self::revoke_now) does.
    async fn begin_purge_now(&self, w: WorkerId) -> Result<PurgeBegun, WorkersError> {
        let _edit = self.edits.lock().await;
        let server = self.server()?;
        let (name, _) = self.purge_target(&server, w).await?;
        let now = unix_now();
        self.blocking(move |store, standing| standing.purge(store, w, now))
            .await?;
        let server = self.server()?;
        server.pause(w);
        let (_, leases) = server.revoke_worker(w).await.map_err(failed)?;
        lock(&self.revoked).insert(w, std::time::Instant::now());
        // Logged before anything else can fail: it's refused and revoked,
        // so an admin can see a purge that never finished.
        lodestar_log::log_event!(
            events::WORKERS_PURGE_STARTED,
            worker = lodestar_log::Count(u64::from(w.0)),
            leases = lodestar_log::Count(leases as u64)
        );
        let cluster = self.cluster.clone();
        let _ = tokio::task::spawn_blocking(move || cluster.revoke_floor_reports(w)).await;
        self.placement.forget(w);
        lock(&self.saved).remove(&w);
        lock(&self.labels).remove(&w);
        lock(&self.unsaved).remove(&w);
        lock(&self.held).remove(&w);
        // Its settings and display name go as a revoke's do; its standing
        // stays, refusing it.
        let _ = self.persist(w, None).await;
        let torrents = self
            .blocking(move |store, _| store.worker_torrents(w.0))
            .await?
            .torrents;
        Ok(PurgeBegun { name, torrents })
    }

    /// One step of a purge begun: only for a worker the standing records
    /// as purged, so no call can delete a worker's torrents unrefused.
    async fn purge_step_now(&self, w: WorkerId) -> Result<PurgeStep, WorkersError> {
        if self.standing.get(w).purged_at.is_none() {
            return Err(WorkersError::UnknownWorker);
        }
        let step = self
            .blocking(move |store, _| {
                store.purge_worker_step(w.0, lodestar_store::workers::MAX_WORKER_PURGE_STEP)
            })
            .await?;
        Ok(PurgeStep {
            deleted: step.deleted.len() as u64,
            done: step.done,
        })
    }

    async fn purge_unattributed_now(&self, after: i64) -> Result<UnattributedStep, WorkersError> {
        let step = self
            .unattributed(move |store| {
                store.purge_unattributed_remote_step(
                    after,
                    lodestar_store::workers::MAX_WORKER_PURGE_STEP,
                )
            })
            .await?;
        Ok(UnattributedStep {
            deleted: step.deleted.len() as u64,
            next: step.next,
        })
    }

    /// Ends a purge. What the intake took from the worker before its
    /// purge was saved can still reach the store: results already past
    /// the writer's lease check, and counts held in memory until the
    /// writer's next flush. So it waits until [`PURGE_SETTLE`] after the
    /// purge revoked the worker (never longer than that from now), then
    /// deletes any of its torrents committed since the steps, then its
    /// Insights rows, and logs it.
    async fn finish_purge_now(
        &self,
        w: WorkerId,
        deleted: u64,
    ) -> Result<PurgeFinished, WorkersError> {
        if self.standing.get(w).purged_at.is_none() {
            return Err(WorkersError::UnknownWorker);
        }
        let settle = Duration::from_millis(self.settle.load(std::sync::atomic::Ordering::Relaxed));
        let revoked = lock(&self.revoked).get(&w).copied();
        let settled = revoked.unwrap_or_else(std::time::Instant::now) + settle;
        tokio::time::sleep_until(settled.into()).await;
        let mut torrents = 0;
        loop {
            let step = self.purge_step_now(w).await?;
            torrents += step.deleted;
            if step.done {
                break;
            }
        }
        let insights_rows = self
            .blocking(move |store, _| store.purge_worker_rollups(w.0))
            .await?;
        lock(&self.revoked).remove(&w);
        lodestar_log::log_event!(
            events::WORKERS_PURGED,
            worker = lodestar_log::Count(u64::from(w.0)),
            torrents = lodestar_log::Count(deleted + torrents)
        );
        Ok(PurgeFinished {
            torrents,
            insights_rows,
        })
    }

    /// Whether `w` is known to be gone: not connected, and a certificate
    /// lookup that answered found none of it that stands. A failed lookup
    /// never reads as gone.
    async fn gone(&self, server: &ClusterServer, w: WorkerId) -> bool {
        let Some(certs) = server.try_certificates().await else {
            return false;
        };
        let now = unix_now();
        let standing = certs
            .iter()
            .any(|c| c.worker == w && !c.revoked && now <= c.not_after);
        let connected = server
            .snapshot()
            .workers
            .iter()
            .any(|s| s.worker == w && s.connected);
        !standing && !connected
    }

    fn held_or_unsaved(&self, w: WorkerId) -> bool {
        lock(&self.held).contains(&w) || lock(&self.unsaved).contains(&w)
    }

    /// Writes `w`'s row as resumed when its pause is held in memory: a
    /// JSON object keeps its other fields with `"paused": false`; anything
    /// else becomes the defaults. So the next server doesn't pause it
    /// again.
    async fn release_held(&self, w: WorkerId) -> Result<(), WorkersError> {
        let store = self.store.clone();
        let key = prefs_key(w);
        tokio::task::spawn_blocking(move || {
            let mut store = lock(&store);
            let text = store.setting_text(&key)?;
            let resumed = text
                .as_deref()
                .and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok())
                .and_then(|mut v| {
                    v.as_object_mut()?
                        .insert("paused".into(), serde_json::Value::Bool(false));
                    Some(v.to_string())
                })
                .unwrap_or_else(|| Saved::default().text());
            store.update_settings_text(&[(&key, &resumed)], &[])
        })
        .await
        .map_err(failed)?
        .map_err(failed)
    }
}

/// What [`Workers::known`] found for one worker.
#[derive(Debug, Default)]
struct Known {
    name: Option<String>,
    status: Option<WorkerStatus>,
}

fn id(w: u32) -> WorkerId {
    WorkerId(w)
}

impl WorkersApi for Workers {
    fn list(&self) -> BoxFuture<'_, Result<WorkerList, WorkersError>> {
        Box::pin(self.list_now())
    }

    fn create_token(&self, name: String) -> BoxFuture<'_, Result<NewToken, WorkersError>> {
        Box::pin(self.token_now(name))
    }

    fn drain(&self, w: u32) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        Box::pin(self.drain_now(id(w)))
    }

    fn resume(&self, w: u32) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        Box::pin(self.resume_now(id(w)))
    }

    fn pause(&self, w: u32) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        Box::pin(self.pause_now(id(w)))
    }

    fn revoke(&self, w: u32) -> BoxFuture<'_, Result<WorkerRevoked, WorkersError>> {
        Box::pin(self.revoke_now(id(w)))
    }

    fn update(&self, w: u32, patch: WorkerPatch) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        Box::pin(self.update_now(id(w), patch))
    }

    fn quarantine(&self, w: u32) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        Box::pin(self.quarantine_now(id(w)))
    }

    fn release(&self, w: u32) -> BoxFuture<'_, Result<Worker, WorkersError>> {
        Box::pin(self.release_now(id(w)))
    }

    fn purge_preview(
        &self,
        w: u32,
        unattributed: bool,
    ) -> BoxFuture<'_, Result<WorkerPurgePreview, WorkersError>> {
        Box::pin(self.purge_preview_now(id(w), unattributed))
    }

    /// Runs in a task of its own that the request awaits: a request
    /// dropped once the purge is saved can't leave the worker connected
    /// and unrevoked.
    fn begin_purge(&self, w: u32) -> BoxFuture<'_, Result<PurgeBegun, WorkersError>> {
        let me = self.me.upgrade();
        Box::pin(async move {
            let me = me.ok_or_else(|| failed("the workers service stopped"))?;
            tokio::spawn(async move { me.begin_purge_now(id(w)).await })
                .await
                .map_err(failed)?
        })
    }

    fn purge_step(&self, w: u32) -> BoxFuture<'_, Result<PurgeStep, WorkersError>> {
        Box::pin(self.purge_step_now(id(w)))
    }

    fn purge_unattributed_step(
        &self,
        after: i64,
    ) -> BoxFuture<'_, Result<UnattributedStep, WorkersError>> {
        Box::pin(self.purge_unattributed_now(after))
    }

    fn finish_purge(
        &self,
        w: u32,
        deleted: u64,
    ) -> BoxFuture<'_, Result<PurgeFinished, WorkersError>> {
        Box::pin(self.finish_purge_now(id(w), deleted))
    }
}

/// Re-verification's verdicts (WK-13b): a failed check is logged, and
/// quarantines that worker through [`Workers`].
struct ReverifyVerdicts(Weak<Workers>);

impl lodestar_pipeline::reverify::Verdicts for ReverifyVerdicts {
    fn failed(
        &self,
        w: WorkerId,
        mismatch: lodestar_pipeline::reverify::Mismatch,
    ) -> BoxFuture<'static, ()> {
        lodestar_log::log_event!(
            events::WORKERS_REVERIFY_FAILED,
            worker = lodestar_log::Count(u64::from(w.0)),
            mismatch = mismatch.as_str()
        );
        let workers = self.0.upgrade();
        Box::pin(async move {
            if let Some(workers) = workers {
                workers.reverify_failed(w).await;
            }
        })
    }

    // The rest is only told, never a quarantine.

    fn flagged(&self, w: WorkerId, checked: u64, unverifiable: u64) {
        lodestar_log::log_event!(
            events::WORKERS_CHECKS_UNVERIFIABLE,
            worker = lodestar_log::Count(u64::from(w.0)),
            checked = lodestar_log::Count(checked),
            unverifiable = lodestar_log::Count(unverifiable)
        );
    }

    fn mostly_dropped(&self, w: WorkerId, picked: u64, dropped: u64) {
        lodestar_log::log_event!(
            events::WORKERS_CHECKS_DROPPED,
            worker = lodestar_log::Count(u64::from(w.0)),
            picked = lodestar_log::Count(picked),
            dropped = lodestar_log::Count(dropped)
        );
    }

    fn contradicted(&self, w: WorkerId) {
        lodestar_log::log_event!(
            events::WORKERS_CONTRADICTED,
            worker = lodestar_log::Count(u64::from(w.0))
        );
    }

    fn told(&self, w: WorkerId, day: lodestar_pipeline::reverify::WorkerChecks) {
        lodestar_log::log_event!(
            events::WORKERS_CHECKED,
            worker = lodestar_log::Count(u64::from(w.0)),
            results = lodestar_log::Count(day.results),
            checked = lodestar_log::Count(day.checked - day.unverifiable),
            per_100k = lodestar_log::Count(day.per_100k()),
            unverifiable = lodestar_log::Count(day.unverifiable),
            gone = lodestar_log::Count(day.gone),
            dropped = lodestar_log::Count(day.dropped),
            put_off = lodestar_log::Count(day.put_off)
        );
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::time::Instant;

    use lodestar_cluster::proto::{
        Capabilities, ClaimItem, DenyReason, GrantItem, Hello, Outcome, OutcomeItem, StopReason,
    };
    use lodestar_cluster::{
        Credentials, JoinToken, Joining, LeaseAuthority, NoEvents, SystemClock, WorkerConfig,
        WorkerEvent, WorkerSession,
    };

    use super::*;
    use crate::cluster::{Cluster, Wiring};
    use crate::config;

    const DEADLINE: Duration = Duration::from_secs(20);
    /// The app version the test workers report.
    const TEST_VERSION: &str = "1.2.3-test.4";

    /// Polls `what` until it holds; fails with what it last saw.
    async fn until<T: std::fmt::Debug, F: std::future::Future<Output = (bool, T)>>(
        name: &str,
        mut what: impl FnMut() -> F,
    ) -> T {
        let start = Instant::now();
        loop {
            let (done, seen) = what().await;
            if done {
                return seen;
            }
            assert!(start.elapsed() < DEADLINE, "{name}: still {seen:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    struct Coord {
        cluster: Cluster,
        workers: Arc<Workers>,
    }

    async fn coordinator(dir: &Path, enabled: bool) -> Coord {
        let authority = Arc::new(LeaseAuthority::new(1, 600, Arc::new(NoEvents)));
        coordinator_wired(dir, enabled, authority, None).await
    }

    /// A coordinator on `authority`, with `remote`'s intake when given (a
    /// pipeline's, as `serve` wires it).
    async fn coordinator_wired(
        dir: &Path,
        enabled: bool,
        authority: Arc<LeaseAuthority>,
        remote: Option<Arc<lodestar_pipeline::remote::RemoteIntake>>,
    ) -> Coord {
        crate::test_log::install();
        let placement = Arc::new(Placement::new(true));
        let cluster = Cluster::start(Wiring {
            db: dir.join("lodestar.db"),
            store: StoreConfig::default(),
            data_dir: dir.to_path_buf(),
            authority,
            remote,
            settings: config::Cluster {
                enabled,
                listen: SocketAddr::from(([127, 0, 0, 1], 0)),
                ..config::Cluster::default()
            },
            clock: Arc::new(SystemClock),
            placement: placement.clone(),
            fleet: None,
            coordinator_dht: None,
            coordinator_share: None,
            held: None,
        })
        .await
        .unwrap();
        let h = cluster.handle();
        if enabled {
            until("serving", || {
                let h = h.clone();
                async move { (h.server().is_some(), ()) }
            })
            .await;
        }
        let workers = Workers::open(
            h,
            placement,
            &dir.join("lodestar.db"),
            StoreConfig::default(),
        )
        .unwrap();
        // A purge's finish needn't wait for a writer here.
        workers
            .settle
            .store(0, std::sync::atomic::Ordering::Relaxed);
        Coord { cluster, workers }
    }

    impl Coord {
        fn addr(&self) -> String {
            self.cluster.handle().local_addr().unwrap().to_string()
        }

        async fn join(&self, name: &str) -> (Credentials, String) {
            let new = self.workers.create_token(name.into()).await.unwrap();
            let token = new.token.clone();
            let joining = Joining::new(JoinToken::parse(&token).unwrap()).unwrap();
            let creds =
                lodestar_cluster::join(&self.addr(), joining, Arc::new(SystemClock), DEADLINE)
                    .await
                    .unwrap();
            (creds, token)
        }

        async fn connect(&self, creds: &Credentials) -> WorkerSession {
            let link =
                lodestar_cluster::connect(&self.addr(), creds, Arc::new(SystemClock), DEADLINE)
                    .await
                    .unwrap();
            let caps = Capabilities {
                external_ips: vec!["81.2.69.7".parse().unwrap()],
                ..Capabilities::default()
            };
            let config = WorkerConfig {
                auto_heartbeat: false,
                version: Some(TEST_VERSION.to_string()),
                ..WorkerConfig::default()
            };
            let hello = Hello::new(creds.worker().0, caps);
            WorkerSession::start(link, hello, Arc::new(SystemClock), config)
                .await
                .unwrap()
        }

        async fn status(&self, w: WorkerId) -> Option<Worker> {
            let list = self.workers.list().await.unwrap();
            list.workers.into_iter().find(|x| x.id == w.0)
        }

        async fn wait_status(&self, w: WorkerId, want: StatusDto) -> Worker {
            until("status", || async move {
                let s = self.status(w).await;
                (s.as_ref().is_some_and(|s| s.status == want), s)
            })
            .await
            .unwrap()
        }

        async fn stop(self) {
            drop(self.workers);
            self.cluster.shutdown().await;
        }
    }

    fn claim(key: u8) -> Vec<ClaimItem> {
        vec![ClaimItem {
            key: [key; 20],
            source: 0,
            strategy: 0,
            discovered_ms: unix_now() * 1000,
            hints: vec![],
        }]
    }

    fn granted(items: &[GrantItem]) -> bool {
        matches!(items, [GrantItem::Granted { .. }])
    }

    /// Events already queued, without waiting for more: a heartbeat's ack
    /// comes after everything the coordinator sent before it.
    async fn queued(session: &mut WorkerSession) -> Vec<WorkerEvent> {
        session.heartbeat().await.unwrap();
        let mut out = Vec::new();
        while let Ok(Some(e)) = tokio::time::timeout(Duration::ZERO, session.next_event()).await {
            out.push(e);
        }
        out
    }

    #[tokio::test]
    async fn a_single_machine_lists_nothing_and_acts_on_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), false).await;
        let list = c.workers.list().await.unwrap();
        assert_eq!(list, WorkerList::new(false, None, vec![]));
        assert_eq!(
            c.workers.create_token("w1".into()).await.unwrap_err(),
            WorkersError::Off
        );
        for e in [
            c.workers.drain(1).await.unwrap_err(),
            c.workers.pause(1).await.unwrap_err(),
            c.workers.resume(1).await.unwrap_err(),
            c.workers
                .update(1, WorkerPatch::default())
                .await
                .unwrap_err(),
        ] {
            assert_eq!(e, WorkersError::Off);
        }
        assert_eq!(c.workers.revoke(1).await.unwrap_err(), WorkersError::Off);
        // Nothing was created: no settings rows, no PKI.
        let store = Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
        assert!(store.settings_with_prefix(PREFS_PREFIX).unwrap().is_empty());
        assert!(store.settings_with_prefix("cluster.").unwrap().is_empty());
        c.stop().await;
    }

    #[tokio::test]
    async fn drain_pause_resume_on_a_real_worker() {
        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), true).await;
        let (creds, token) = c.join("w1").await;
        let w = creds.worker();
        let s = c.connect(&creds).await;
        let online = c.wait_status(w, StatusDto::Online).await;
        assert_eq!(online.name.as_deref(), Some("w1"));
        assert_eq!(online.external_ips, vec!["81.2.69.7".to_string()]);
        assert!(granted(&s.claim(claim(1)).await.unwrap()));

        // Paused: connected, no new leases, never told to drain.
        assert_eq!(
            c.workers.pause(w.0).await.unwrap().status,
            StatusDto::Paused
        );
        let denied = s.claim(claim(2)).await.unwrap();
        assert!(matches!(
            denied[..],
            [GrantItem::Denied {
                reason: DenyReason::Draining,
                ..
            }]
        ));
        assert_eq!(
            c.status(w).await.unwrap().leases,
            1,
            "it keeps what it holds"
        );
        // A pause survives a reconnect and is never turned into a drain.
        drop(s);
        let mut s = c.connect(&creds).await;
        let events = queued(&mut s).await;
        assert!(!events.contains(&WorkerEvent::Drain), "{events:?}");
        assert_eq!(
            c.wait_status(w, StatusDto::Paused).await.status,
            StatusDto::Paused
        );
        assert!(!granted(&s.claim(claim(3)).await.unwrap()));

        assert_eq!(
            c.workers.resume(w.0).await.unwrap().status,
            StatusDto::Online
        );
        assert!(granted(&s.claim(claim(4)).await.unwrap()));

        // Drain: the worker is told; draining shows over a pause.
        c.workers.pause(w.0).await.unwrap();
        assert_eq!(
            c.workers.drain(w.0).await.unwrap().status,
            StatusDto::Draining
        );
        let start = Instant::now();
        loop {
            let e = queued(&mut s).await;
            if e.contains(&WorkerEvent::Drain) {
                break;
            }
            assert!(start.elapsed() < DEADLINE, "no drain: {e:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            c.workers.resume(w.0).await.unwrap().status,
            StatusDto::Online
        );
        assert_eq!(
            c.workers.drain(99).await.unwrap_err(),
            WorkersError::UnknownWorker
        );
        // No response but the create carries the token: every action's,
        // from the real binary.
        let patch = WorkerPatch {
            pool_cap: Some(9),
            ..WorkerPatch::default()
        };
        let mut bodies = vec![
            serde_json::to_string(&c.workers.list().await.unwrap()).unwrap(),
            serde_json::to_string(&c.workers.pause(w.0).await.unwrap()).unwrap(),
            serde_json::to_string(&c.workers.resume(w.0).await.unwrap()).unwrap(),
            serde_json::to_string(&c.workers.drain(w.0).await.unwrap()).unwrap(),
            serde_json::to_string(&c.workers.update(w.0, patch).await.unwrap()).unwrap(),
        ];
        bodies.push(serde_json::to_string(&c.workers.revoke(w.0).await.unwrap()).unwrap());
        for b in &bodies {
            assert!(!b.contains(&token) && !b.contains(&token[4..60]), "{b}");
        }
        c.stop().await;
    }

    /// A drain outlives the worker's session: the list says so while it's
    /// offline, and a resume then ends it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_drained_worker_that_left_can_be_resumed() {
        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), true).await;
        let (creds, _) = c.join("w1").await;
        let w = creds.worker();
        let s = c.connect(&creds).await;
        c.wait_status(w, StatusDto::Online).await;
        assert!(!c.workers.drain(w.0).await.unwrap().drained);
        drop(s);
        assert!(c.wait_status(w, StatusDto::Offline).await.drained);
        // It came back meanwhile: it drains again, and one resume ends that.
        let s = c.connect(&creds).await;
        assert!(!c.wait_status(w, StatusDto::Draining).await.drained);
        assert_eq!(
            c.workers.resume(w.0).await.unwrap().status,
            StatusDto::Online
        );
        drop(s);
        assert!(!c.wait_status(w, StatusDto::Offline).await.drained);
        // Resumed while it's away: it comes back to work.
        let s = c.connect(&creds).await;
        c.wait_status(w, StatusDto::Online).await;
        c.workers.drain(w.0).await.unwrap();
        drop(s);
        c.wait_status(w, StatusDto::Offline).await;
        let back = c.workers.resume(w.0).await.unwrap();
        assert!(!back.drained && back.status == StatusDto::Offline);
        let _s = c.connect(&creds).await;
        c.wait_status(w, StatusDto::Online).await;
        c.stop().await;
    }

    /// Claims `n` keys (first byte 200, then the index) and reports each
    /// one a floor drop (`Lost(Blocked)`) under its token.
    async fn report_floor_drops(s: &WorkerSession, n: usize) {
        let items: Vec<ClaimItem> = (0..n)
            .map(|i| {
                let mut key = [200u8; 20];
                key[1..9].copy_from_slice(&(i as u64).to_le_bytes());
                ClaimItem {
                    key,
                    source: 0,
                    strategy: 0,
                    discovered_ms: unix_now() * 1000,
                    hints: vec![],
                }
            })
            .collect();
        let grants = s.claim(items).await.unwrap();
        let reports: Vec<OutcomeItem> = grants
            .iter()
            .map(|g| match g {
                GrantItem::Granted { key, token, .. } => OutcomeItem {
                    key: *key,
                    token: *token,
                    outcome: Outcome::Lost {
                        reason: lodestar_sources::Loss::Blocked as u8,
                    },
                },
                GrantItem::Denied { .. } => panic!("denied: {g:?}"),
            })
            .collect();
        s.report(reports).await.unwrap();
    }

    /// #607's delta review: the first floor report over a worker's budget
    /// pauses it, takes its leases back, and saves the pause, so Workers
    /// shows it paused and a new server (or a restart) keeps it paused.
    #[tokio::test]
    async fn a_worker_over_its_floor_budget_stays_paused() {
        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), true).await;
        let (creds, _) = c.join("w1").await;
        let w = creds.worker();
        let s = c.connect(&creds).await;
        c.wait_status(w, StatusDto::Online).await;
        // Holding a lease it won't report: evicted with the rest.
        assert!(granted(&s.claim(claim(9)).await.unwrap()));
        report_floor_drops(&s, crate::cluster::serve::FLOOR_BUDGET + 1).await;
        let workers = &c.workers;
        until("saved as paused", || async move {
            (workers.saved(w).paused, ())
        })
        .await;
        c.wait_status(w, StatusDto::Paused).await;
        // About's row counts it.
        let about = crate::system::workers_row(Some(&c.workers.list().await.unwrap()));
        assert_eq!(
            (about.state, about.count),
            (
                Some(lodestar_api::dto::system::ConnectionState::On),
                Some(1)
            )
        );
        let h = c.cluster.handle();
        let leases = |server: &ClusterServer| {
            server
                .snapshot()
                .workers
                .iter()
                .find(|x| x.worker == w)
                .map(|x| x.leases)
        };
        assert_eq!(leases(&h.server().unwrap()), Some(0), "leases taken back");
        // The row is in the store, so it outlives this process.
        let store = Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
        let row = store.settings_with_prefix(PREFS_PREFIX).unwrap();
        assert!(
            row.iter()
                .any(|(_, t)| Saved::parse(t).is_some_and(|s| s.paused))
        );
        drop(store);
        // A new server (workers off and on) has it paused before serving.
        drop(s);
        h.set_allowed(false);
        until("off", || {
            let h = h.clone();
            async move { (h.server().is_none(), ()) }
        })
        .await;
        h.set_allowed(true);
        let new = until("on again", || {
            let h = h.clone();
            async move {
                let s = h.server();
                (s.is_some(), s)
            }
        })
        .await
        .unwrap();
        assert!(
            new.snapshot()
                .workers
                .iter()
                .any(|x| x.worker == w && x.paused)
        );
        let s = c.connect(&creds).await;
        assert!(!granted(&s.claim(claim(5)).await.unwrap()));
        drop(s);
        c.stop().await;
    }

    /// #607's review: the over-budget save orders with an admin's calls. A
    /// worker revoked before it runs isn't saved again; one an admin
    /// resumed before it runs is paused again, saved and live alike.
    #[tokio::test]
    async fn the_floor_pause_save_follows_a_resume_or_a_revoke() {
        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), true).await;
        let server = c.cluster.handle().server().unwrap();
        let paused = |w: WorkerId| {
            server
                .snapshot()
                .workers
                .iter()
                .any(|x| x.worker == w && x.paused)
        };

        // The sink paused it; the admin resumed it; then the save runs.
        let (one, _) = c.join("w1").await;
        let w1 = one.worker();
        assert!(server.pause(w1));
        c.workers.resume(w1.0).await.unwrap();
        assert!(!paused(w1));
        assert_eq!(c.workers.save_floor_pause(w1).await, None);
        assert!(
            c.workers.saved(w1).paused && paused(w1),
            "saved and live agree"
        );

        // The sink paused it; the admin revoked it; then the save runs.
        let (two, _) = c.join("w2").await;
        let w2 = two.worker();
        assert!(server.pause(w2));
        c.workers.revoke(w2.0).await.unwrap();
        // Removed meanwhile: not saved, and said so (#615's review).
        assert_eq!(c.workers.save_floor_pause(w2).await, Some("unknown_worker"));
        assert!(!c.workers.saved(w2).paused);
        let store = Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
        assert!(
            store
                .settings_with_prefix(PREFS_PREFIX)
                .unwrap()
                .iter()
                .all(|(k, _)| *k != prefs_key(w2))
        );
        drop(store);
        c.stop().await;
    }

    /// #607's delta review: revoking a worker forgets its floor reports not
    /// written yet and its budget window, and refuses its later reports.
    #[tokio::test]
    async fn revoking_a_worker_forgets_its_floor_reports() {
        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), true).await;
        let (creds, _) = c.join("w1").await;
        let w = creds.worker();
        let h = c.cluster.handle();
        // A budget used up: its next report would be over it.
        for i in 0..crate::cluster::serve::FLOOR_BUDGET {
            assert!(h.floor_report_for_test(w, i as u8, i / 256));
        }
        assert!(!h.floor_report_for_test(w, 255, 999));
        c.workers.revoke(w.0).await.unwrap();
        assert_eq!(h.floor_pending_for_test(w), 0);
        assert!(!h.floor_report_for_test(w, 1, 1000), "refused from now on");
        assert_eq!(h.floor_pending_for_test(w), 0);
        c.stop().await;
    }

    #[tokio::test]
    async fn a_revoked_worker_is_gone_within_one_heartbeat() {
        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), true).await;
        let (creds, token) = c.join("w1").await;
        let w = creds.worker();
        let mut s = c.connect(&creds).await;
        c.wait_status(w, StatusDto::Online).await;
        assert!(granted(&s.claim(claim(1)).await.unwrap()));
        assert!(granted(&s.claim(claim(2)).await.unwrap()));
        c.workers
            .update(
                w.0,
                WorkerPatch {
                    pool_cap: Some(1234),
                    ..WorkerPatch::default()
                },
            )
            .await
            .unwrap();

        let heartbeat = c.cluster.handle().server().unwrap().heartbeat_interval();
        // The production heartbeat (§19.2, 5 s): the gate means what it
        // says, and the bound below is relative to it.
        assert_eq!(
            heartbeat,
            lodestar_cluster::ServerConfig::default().heartbeat
        );
        let start = Instant::now();
        let r = c.workers.revoke(w.0).await.unwrap();
        assert_eq!(
            (r.id, r.leases_returned, r.name.as_deref()),
            (w.0, 2, Some("w1"))
        );
        assert!(r.certificates >= 1);
        assert_eq!(u64::from(r.gone_within_secs), heartbeat.as_secs());
        // Its session ends, revoked, within one heartbeat.
        let ended = tokio::time::timeout(DEADLINE, async {
            loop {
                match s.next_event().await {
                    Some(WorkerEvent::Ended(reason)) => return reason,
                    None => return None,
                    Some(_) => {}
                }
            }
        })
        .await
        .expect("the session ended");
        assert_eq!(ended, Some(StopReason::Revoked));
        assert!(start.elapsed() < heartbeat, "took {:?}", start.elapsed());
        assert_eq!(c.status(w).await, None, "not listed");
        assert_eq!(
            c.workers.pause(w.0).await.unwrap_err(),
            WorkersError::UnknownWorker
        );
        // Its saved row is gone, and it can't come back.
        let store = Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
        assert!(store.settings_with_prefix(PREFS_PREFIX).unwrap().is_empty());
        assert!(
            lodestar_cluster::connect(&c.addr(), &creds, Arc::new(SystemClock), DEADLINE)
                .await
                .is_err()
                || {
                    let link = lodestar_cluster::connect(
                        &c.addr(),
                        &creds,
                        Arc::new(SystemClock),
                        DEADLINE,
                    )
                    .await
                    .unwrap();
                    WorkerSession::start(
                        link,
                        Hello::new(w.0, Capabilities::default()),
                        Arc::new(SystemClock),
                        WorkerConfig::default(),
                    )
                    .await
                    .is_err()
                }
        );
        // The token was in no log line.
        let log = crate::test_log::text();
        assert!(log.contains("event=\"workers.token_created\""), "{log}");
        assert!(
            log.contains(&format!(
                "worker={} leases=2 event=\"workers.revoked\"",
                w.0
            )),
            "{log}"
        );
        assert!(
            !log.contains(&token) && !log.contains(&token[4..60]),
            "{log}"
        );
        c.stop().await;
    }

    #[tokio::test]
    async fn settings_and_pauses_survive_a_coordinator_restart() {
        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), true).await;
        let (creds, token) = c.join("w1").await;
        let w = creds.worker();
        let s = c.connect(&creds).await;
        c.wait_status(w, StatusDto::Online).await;
        let patch = WorkerPatch {
            budget: Some(lodestar_api::dto::workers::WorkerBudgetPatch {
                cpu_permille: 250,
                ram_mb: 512,
                ..Default::default()
            }),
            dht: Some(PinDto::Off),
            intensity: Some(WorkerIntensity::Low),
            pool_cap: Some(1234),
            display_name: None,
        };
        let after = c.workers.update(w.0, patch.clone()).await.unwrap();
        assert_eq!((after.pool_cap, after.dht), (1234, PinDto::Off));
        c.workers.pause(w.0).await.unwrap();
        // No response but the create carries the token.
        let listed = serde_json::to_string(&c.workers.list().await.unwrap()).unwrap();
        assert!(!listed.contains(&token), "{listed}");
        drop(s);
        c.stop().await;

        // Restarted: the row is read back and applied.
        let c = coordinator(dir.path(), true).await;
        let back = c.status(w).await.expect("known by its certificate");
        assert_eq!(back.status, StatusDto::Offline);
        assert_eq!(
            (back.pool_cap, back.dht, back.intensity, back.budget),
            (
                1234,
                PinDto::Off,
                WorkerIntensity::Low,
                WorkerBudget {
                    cpu_permille: 250,
                    down_kbps: 0,
                    ram_mb: 512,
                    up_kbps: 0,
                }
            )
        );
        let mut s = c.connect(&creds).await;
        // Paused before it could claim anything.
        assert!(!granted(&s.claim(claim(9)).await.unwrap()));
        let events = queued(&mut s).await;
        assert!(!events.contains(&WorkerEvent::Drain), "{events:?}");
        assert_eq!(c.wait_status(w, StatusDto::Paused).await.leases, 0);
        // The planner has its settings for when it joins.
        let server = c.cluster.handle().server().unwrap();
        c.workers.placement().sync(&server.snapshot(), &server);
        let a = c.workers.placement().assignment(w).expect("planned");
        assert_eq!((a.pool_cap, a.dht), (1234, None));
        assert_eq!(a.budget.ram_mb, 512);
        c.stop().await;
    }

    /// X-vpn-worker-status: a worker that says its crawl interface (its
    /// VPN) is down is listed with `vpn_down` until it says it's back, and
    /// not once it disconnects; it stays online throughout.
    #[tokio::test]
    async fn a_worker_s_vpn_down_shows_while_it_is_connected() {
        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), true).await;
        let (creds, _) = c.join("w1").await;
        let w = creds.worker();
        let s = c.connect(&creds).await;
        let online = c.wait_status(w, StatusDto::Online).await;
        assert!(!online.vpn_down);
        let said = |down: bool| {
            let (c, h) = (&c, s.handle());
            async move {
                assert!(h.crawl_interface(down).await.unwrap(), "sent");
                until("the list follows", || async move {
                    let st = c.status(w).await;
                    (st.as_ref().is_some_and(|st| st.vpn_down == down), st)
                })
                .await
                .unwrap()
            }
        };
        let down = said(true).await;
        assert_eq!(down.status, StatusDto::Online, "still connected");
        said(false).await;
        said(true).await;
        drop(s);
        let offline = c.wait_status(w, StatusDto::Offline).await;
        assert!(!offline.vpn_down, "cleared with the session");
        c.stop().await;
    }

    /// A display name has its own row: saved, shown beside the joined
    /// name, kept by a `PATCH` that leaves it out, removed by `null`, read
    /// back after a restart (a row that isn't a valid name is not shown),
    /// and deleted with the prefs row by a revoke.
    #[tokio::test]
    async fn a_display_name_is_saved_shown_cleared_and_revoked() {
        let dir = tempfile::tempdir().unwrap();
        let rows = |prefix: &str| {
            Store::open(dir.path().join("lodestar.db"), StoreConfig::default())
                .unwrap()
                .settings_with_prefix(prefix)
                .unwrap()
        };
        let c = coordinator(dir.path(), true).await;
        let (creds, _) = c.join("w1").await;
        let w = creds.worker();
        let s = c.connect(&creds).await;
        let online = c.wait_status(w, StatusDto::Online).await;
        assert!(online.connected_since.is_some());
        assert_eq!(online.display_name, None);
        let named = |name: Option<&str>| WorkerPatch {
            display_name: Some(name.map(str::to_string)),
            ..WorkerPatch::default()
        };
        let after = c
            .workers
            .update(w.0, named(Some("Garage NAS")))
            .await
            .unwrap();
        assert_eq!(after.display_name.as_deref(), Some("Garage NAS"));
        assert_eq!(after.name.as_deref(), Some("w1"), "the joined name stays");
        assert_eq!(after.id, w.0);
        let after = c.workers.update(w.0, WorkerPatch::default()).await.unwrap();
        assert_eq!(after.display_name.as_deref(), Some("Garage NAS"), "kept");
        assert_eq!(
            rows(LABEL_PREFIX),
            vec![(label_key(w), "Garage NAS".to_string())]
        );
        // The version the worker reports stays while it's offline, and
        // `connected_since` goes.
        let version = Some(TEST_VERSION.to_string());
        until("the worker's version", || {
            let (c, version) = (&c, &version);
            async move {
                let s = c.status(w).await;
                (s.as_ref().is_some_and(|s| &s.version == version), s)
            }
        })
        .await;
        drop(s);
        let offline = c.wait_status(w, StatusDto::Offline).await;
        assert_eq!(offline.connected_since, None);
        assert_eq!(offline.version, version);
        c.stop().await;

        let c = coordinator(dir.path(), true).await;
        let back = c.status(w).await.expect("known by its certificate");
        assert_eq!(back.display_name.as_deref(), Some("Garage NAS"));
        let after = c.workers.update(w.0, named(None)).await.unwrap();
        assert_eq!(after.display_name, None);
        assert!(rows(LABEL_PREFIX).is_empty());
        c.stop().await;

        // A row edited by hand into something that isn't a name.
        Store::open(dir.path().join("lodestar.db"), StoreConfig::default())
            .unwrap()
            .update_settings_text(&[(&label_key(w), "two\nlines")], &[])
            .unwrap();
        let c = coordinator(dir.path(), true).await;
        assert_eq!(c.status(w).await.unwrap().display_name, None);
        c.workers.update(w.0, named(Some("Attic"))).await.unwrap();
        assert_eq!(rows(PREFS_PREFIX).len(), 1);
        c.workers.revoke(w.0).await.unwrap();
        assert!(rows(PREFS_PREFIX).is_empty());
        assert!(rows(LABEL_PREFIX).is_empty());
        c.stop().await;
    }

    #[test]
    fn a_row_that_cannot_be_read_counts_as_paused_unless_it_says_otherwise() {
        assert!(Saved::maybe_paused("not json"));
        assert!(Saved::maybe_paused("{\"v\":9}"));
        assert!(Saved::maybe_paused("{\"v\":9,\"paused\":true}"));
        assert!(!Saved::maybe_paused("{\"v\":9,\"paused\":false}"));
    }

    #[tokio::test]
    async fn a_saved_row_that_cannot_be_read_keeps_its_worker_paused() {
        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), true).await;
        let (creds, _) = c.join("w1").await;
        let w = creds.worker();
        c.stop().await;
        let mut store =
            Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
        store
            .update_settings_text(&[(&prefs_key(w), "{\"v\":1")], &[])
            .unwrap();
        drop(store);

        let c = coordinator(dir.path(), true).await;
        let s = c.connect(&creds).await;
        assert!(!granted(&s.claim(claim(9)).await.unwrap()));
        c.wait_status(w, StatusDto::Paused).await;
        drop(s);
        // The row itself is left as it was.
        let row = |dir: &Path| {
            Store::open(dir.join("lodestar.db"), StoreConfig::default())
                .unwrap()
                .settings_with_prefix(PREFS_PREFIX)
                .unwrap()
        };
        assert_eq!(
            row(dir.path()),
            vec![(prefs_key(w), "{\"v\":1".to_string())]
        );
        // An admin's resume ends the pause.
        c.workers.resume(w.0).await.unwrap();
        let s = c.connect(&creds).await;
        assert!(granted(&s.claim(claim(8)).await.unwrap()));
        drop(s);
        c.stop().await;
    }

    #[tokio::test]
    async fn a_pause_held_unsaved_applies_to_every_session_until_saved() {
        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), true).await;
        let (creds, _) = c.join("w1").await;
        let w = creds.worker();
        lock(&c.workers.unsaved).insert(w);
        let s = c.connect(&creds).await;
        assert!(!granted(&s.claim(claim(9)).await.unwrap()));
        drop(s);
        // The server forgets it (a live unpause): the next session is
        // paused again.
        let server = c.cluster.handle().server().unwrap();
        server.unpause(w);
        let s = c.connect(&creds).await;
        assert!(!granted(&s.claim(claim(8)).await.unwrap()));
        drop(s);
        // Behind the follower on `edits`, so its round can't race this one.
        let certs = server.try_certificates().await;
        c.workers.save_unsaved_with(&server, certs).await;
        assert!(c.workers.saved(w).paused);
        assert!(lock(&c.workers.unsaved).is_empty());
        // An admin's resume ends it.
        c.workers.resume(w.0).await.unwrap();
        let s = c.connect(&creds).await;
        assert!(granted(&s.claim(claim(7)).await.unwrap()));
        drop(s);
        c.stop().await;
    }

    #[tokio::test]
    async fn a_failed_certificate_lookup_keeps_every_held_pause() {
        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), true).await;
        let (creds, _) = c.join("w1").await;
        let w = creds.worker();
        lock(&c.workers.unsaved).insert(w);
        let server = c.cluster.handle().server().unwrap();
        // The lookup failed: the round is skipped, nothing saved or dropped.
        c.workers.save_unsaved_with(&server, None).await;
        assert!(lock(&c.workers.unsaved).contains(&w));
        assert!(!c.workers.saved(w).paused);
        assert!(c.workers.is_paused(w));
        // An answer that lists it: saved, and no longer held unsaved.
        let certs = server.try_certificates().await;
        assert!(
            certs
                .as_ref()
                .is_some_and(|v| v.iter().any(|x| x.worker == w))
        );
        c.workers.save_unsaved_with(&server, certs).await;
        assert!(c.workers.saved(w).paused);
        assert!(lock(&c.workers.unsaved).is_empty());
        c.stop().await;
    }

    /// Writes an unreadable row for `w` and restarts, so its pause is held.
    async fn restarted_with_held_pause(dir: &Path, w: WorkerId) -> Coord {
        let mut store = Store::open(dir.join("lodestar.db"), StoreConfig::default()).unwrap();
        store
            .update_settings_text(&[(&prefs_key(w), "{\"v\":9,\"paused\":true}")], &[])
            .unwrap();
        drop(store);
        let c = coordinator(dir, true).await;
        assert!(lock(&c.workers.held).contains(&w));
        c
    }

    #[tokio::test]
    async fn a_held_pause_stands_through_the_source_alone() {
        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), true).await;
        let (creds, _) = c.join("w1").await;
        let w = creds.worker();
        c.stop().await;
        let c = restarted_with_held_pause(dir.path(), w).await;
        // The server forgets it: the source alone pauses the next session.
        c.cluster.handle().server().unwrap().unpause(w);
        let s = c.connect(&creds).await;
        assert!(!granted(&s.claim(claim(9)).await.unwrap()));
        drop(s);
        c.stop().await;
    }

    #[tokio::test]
    async fn a_settings_change_writes_a_held_pause_with_the_row() {
        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), true).await;
        let (creds, _) = c.join("w1").await;
        let w = creds.worker();
        c.stop().await;
        let c = restarted_with_held_pause(dir.path(), w).await;
        let patch = WorkerPatch {
            budget: None,
            dht: None,
            intensity: Some(WorkerIntensity::Low),
            pool_cap: None,
            display_name: None,
        };
        c.workers.update(w.0, patch).await.unwrap();
        assert!(c.workers.saved(w).paused);
        c.stop().await;
        // Restarted on the same database: still paused, from the row.
        let c = coordinator(dir.path(), true).await;
        assert!(c.workers.saved(w).paused);
        let s = c.connect(&creds).await;
        assert!(!granted(&s.claim(claim(9)).await.unwrap()));
        drop(s);
        c.stop().await;
    }

    #[tokio::test]
    async fn a_resume_of_a_held_pause_stands_on_the_next_server() {
        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), true).await;
        let (creds, _) = c.join("w1").await;
        let w = creds.worker();
        c.stop().await;
        let c = restarted_with_held_pause(dir.path(), w).await;
        c.workers.resume(w.0).await.unwrap();
        // The row says resumed, keeping its other fields.
        let store = Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
        let row = store.setting_text(&prefs_key(w)).unwrap().unwrap();
        drop(store);
        let v: serde_json::Value = serde_json::from_str(&row).unwrap();
        assert_eq!(
            (v["v"].as_u64(), v["paused"].as_bool()),
            (Some(9), Some(false))
        );
        c.stop().await;
        // A new server and `Workers`: the worker stays resumed.
        let c = coordinator(dir.path(), true).await;
        assert!(!lock(&c.workers.held).contains(&w));
        let s = c.connect(&creds).await;
        assert!(granted(&s.claim(claim(9)).await.unwrap()));
        drop(s);
        c.stop().await;
    }

    /// A revoke removes that worker's written floor reports and nothing
    /// else: another worker's report and a local or user row stay.
    #[tokio::test]
    async fn a_revoke_removes_only_that_workers_floor_reports() {
        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), true).await;
        let (creds, _) = c.join("w1").await;
        let w = creds.worker();
        let other = WorkerId(w.0 + 100);
        {
            let mut store =
                Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
            // Written now, so the hold's own expiry doesn't touch them.
            let at = unix_now();
            store.tombstone_from_worker(&[[1; 20]], w.0, at).unwrap();
            store
                .tombstone_from_worker(&[[2; 20]], other.0, at)
                .unwrap();
        }
        c.workers.revoke(w.0).await.unwrap();
        let store = Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
        assert_eq!(
            store.held_among(&[[1; 20], [2; 20]]).unwrap(),
            vec![false, true]
        );
        drop(store);
        c.stop().await;
    }

    #[tokio::test]
    async fn a_new_cluster_server_gets_saved_pauses_without_an_api_call() {
        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), true).await;
        let (creds, _) = c.join("w1").await;
        let w = creds.worker();
        c.workers.pause(w.0).await.unwrap();
        // Workers off, then on: a new cluster server with an empty fleet.
        let h = c.cluster.handle();
        let old = h.server().unwrap();
        h.set_allowed(false);
        until("off", || {
            let h = h.clone();
            async move { (h.server().is_none(), ()) }
        })
        .await;
        h.set_allowed(true);
        let new = until("on again", || {
            let h = h.clone();
            async move {
                let s = h.server();
                (s.is_some(), s)
            }
        })
        .await
        .unwrap();
        assert!(!Arc::ptr_eq(&old, &new));
        // No `Workers` call from here: only the follower can pause it.
        until("pause re-applied", || {
            let new = new.clone();
            async move {
                let paused = new
                    .snapshot()
                    .workers
                    .iter()
                    .any(|s| s.worker == w && s.paused);
                (paused, ())
            }
        })
        .await;
        let s = c.connect(&creds).await;
        assert!(!granted(&s.claim(claim(5)).await.unwrap()));
        drop(s);
        c.stop().await;
    }

    #[tokio::test]
    async fn a_bad_row_falls_back_to_the_defaults_with_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut store =
                Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
            let bad = Saved {
                pool_cap: 0,
                ..Saved::default()
            };
            store
                .update_settings_text(
                    &[
                        ("workers.prefs.7", &bad.text()),
                        ("workers.prefs.8", "not json"),
                        ("workers.prefs.x", "{}"),
                    ],
                    &[],
                )
                .unwrap();
        }
        let c = coordinator(dir.path(), false).await;
        assert!(lock(&c.workers.saved).is_empty());
        let log = crate::test_log::text();
        for w in [7, 8] {
            let line = format!("worker={w} event=\"workers.prefs_skipped\"");
            assert!(log.contains(&line), "{log}");
        }
        c.stop().await;
    }

    #[test]
    fn rows_round_trip() {
        let mut s = Saved::default();
        s.apply(&WorkerPatch {
            dht: Some(PinDto::Off),
            intensity: Some(WorkerIntensity::Aggressive),
            pool_cap: Some(7),
            ..WorkerPatch::default()
        });
        s.paused = true;
        assert_eq!(Saved::parse(&s.text()), Some(s));
        assert_eq!(s.pin(), DhtPin::Off);
        assert_eq!(s.settings().pool_cap, 7);
        assert_eq!(Saved::parse(r#"{"v":2}"#), None);
        // Speed limits an earlier build saved stay until the budget is saved.
        (s.up_kbps, s.down_kbps) = (1000, 4000);
        s.apply(&WorkerPatch {
            pool_cap: Some(8),
            ..WorkerPatch::default()
        });
        assert_eq!((s.up_kbps, s.down_kbps), (1000, 4000));
        s.apply(&WorkerPatch {
            budget: Some(lodestar_api::dto::workers::WorkerBudgetPatch {
                cpu_permille: 500,
                ram_mb: 0,
                ..Default::default()
            }),
            ..WorkerPatch::default()
        });
        assert_eq!((s.up_kbps, s.down_kbps, s.cpu_permille), (0, 0, 500));
    }

    fn denied(items: &[GrantItem]) -> bool {
        matches!(items, [GrantItem::Denied { .. }])
    }

    /// WK-13: a quarantine pauses the worker and takes its leases back,
    /// resume refuses it, and a release lifts only the quarantine's pause,
    /// never the admin's.
    #[tokio::test]
    async fn a_quarantine_pauses_and_a_release_keeps_an_admin_pause() {
        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), true).await;
        let (creds, _) = c.join("w1").await;
        let w = creds.worker();
        let s = c.connect(&creds).await;
        c.wait_status(w, StatusDto::Online).await;
        assert!(granted(&s.claim(claim(1)).await.unwrap()));

        let q = c.workers.quarantine(w.0).await.unwrap();
        assert_eq!(q.status, StatusDto::Quarantined);
        let since = q.quarantine.as_ref().unwrap();
        assert_eq!(since.reason, QuarantineReason::Admin);
        assert!(since.since.is_some_and(|t| t > 0));
        assert_eq!(q.leases, 0, "its leases were taken back");
        assert!(!q.paused, "the admin didn't pause it");
        assert!(denied(&s.claim(claim(2)).await.unwrap()));
        assert_eq!(
            c.workers.resume(w.0).await.unwrap_err(),
            WorkersError::Quarantined
        );
        // Again: nothing changes, nothing breaks.
        assert_eq!(
            c.workers.quarantine(w.0).await.unwrap().quarantine,
            q.quarantine
        );

        let r = c.workers.release(w.0).await.unwrap();
        assert_eq!((r.status, r.quarantine), (StatusDto::Online, None));
        assert!(granted(&s.claim(claim(3)).await.unwrap()));

        // Paused by the admin, then quarantined and released: still paused.
        c.workers.pause(w.0).await.unwrap();
        c.workers.quarantine(w.0).await.unwrap();
        let r = c.workers.release(w.0).await.unwrap();
        assert_eq!(r.status, StatusDto::Paused);
        assert!(r.paused);
        assert!(denied(&s.claim(claim(4)).await.unwrap()));
        assert_eq!(
            c.workers.resume(w.0).await.unwrap().status,
            StatusDto::Online
        );
        assert!(granted(&s.claim(claim(5)).await.unwrap()));
        assert_eq!(
            c.workers.quarantine(99).await.unwrap_err(),
            WorkersError::UnknownWorker
        );
        drop(s);
        c.stop().await;
    }

    /// The quarantine is saved: a restarted coordinator refuses the worker
    /// before it serves, until a release.
    #[tokio::test]
    async fn a_quarantine_outlives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), true).await;
        let (creds, _) = c.join("w1").await;
        let w = creds.worker();
        c.workers.quarantine(w.0).await.unwrap();
        c.stop().await;

        let c = coordinator(dir.path(), true).await;
        let s = c.connect(&creds).await;
        let q = c.wait_status(w, StatusDto::Quarantined).await;
        assert_eq!(q.quarantine.unwrap().reason, QuarantineReason::Admin);
        assert!(denied(&s.claim(claim(1)).await.unwrap()));
        c.workers.release(w.0).await.unwrap();
        assert!(granted(&s.claim(claim(2)).await.unwrap()));
        drop(s);
        c.stop().await;
    }

    /// Commits what a worker's late batch leaves: one torrent it's recorded
    /// for, and one of its Insights rows.
    fn late_commit(store: &mut Store, w: WorkerId) {
        use lodestar_store::{Counter, PreparedTorrent, WriteBatch};
        let name = "Late.Result";
        let mut raw = b"d6:lengthi5e4:name".to_vec();
        raw.extend(format!("{}:{name}", name.len()).bytes());
        raw.extend(b"12:piece lengthi16384e6:pieces20:");
        raw.extend([0u8; 20]);
        raw.push(b'e');
        let info = lodestar_metainfo::Info::parse(&raw).unwrap();
        let prepared = store.preparer().prepare(&info, None).unwrap();
        let now = unix_now();
        let source = store.register_source("dht", "1", now).unwrap();
        let torrent = PreparedTorrent {
            torrent: &prepared,
            discovered_at: now,
            metadata_at: now,
            extra_flags: lodestar_store::flags::REMOTE_UNVERIFIED,
            source,
            verified: true,
        };
        let counter = Counter {
            hour: now.div_euclid(3600),
            metric: lodestar_pipeline::metric::BY_WORKER,
            dim: w.0,
            key: 0,
            value: 1,
        };
        store
            .write(&WriteBatch {
                prepared: &[torrent],
                prepared_by: &[w.0],
                counters: &[counter],
                ..WriteBatch::default()
            })
            .unwrap();
        assert_eq!(store.worker_torrents(w.0).unwrap().torrents, 1);
    }

    /// The purge gate's binary half: a purge refuses the worker for good
    /// (saved before anything else), revokes it, and a restarted
    /// coordinator still refuses its late results, so a spooled batch
    /// replayed after the restart commits nothing. The pipeline's half,
    /// that the sink commits nothing for a worker its standing refuses,
    /// is `a_refused_workers_replay_is_refused_whatever_the_epoch`.
    #[tokio::test]
    async fn a_purge_revokes_and_its_refusal_outlives_a_restart() {
        use lodestar_pipeline::remote::Standing as _;

        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), true).await;
        let (creds, _) = c.join("w1").await;
        let w = creds.worker();
        let (other, _) = c.join("w2").await;
        let s = c.connect(&creds).await;
        c.wait_status(w, StatusDto::Online).await;
        assert!(granted(&s.claim(claim(1)).await.unwrap()));
        let patch = WorkerPatch {
            pool_cap: Some(9),
            ..WorkerPatch::default()
        };
        c.workers.update(w.0, patch).await.unwrap();
        assert_eq!(c.workers.saved(w).settings().pool_cap, 9, "a prefs row");
        c.workers.quarantine(w.0).await.unwrap();

        // Steps need a purge begun: no torrent goes from a worker unrefused.
        assert_eq!(
            c.workers.purge_step(other.worker().0).await.unwrap_err(),
            WorkersError::UnknownWorker
        );
        assert_eq!(
            c.workers
                .finish_purge(other.worker().0, 0)
                .await
                .unwrap_err(),
            WorkersError::UnknownWorker
        );
        let preview = c.workers.purge_preview(w.0, true).await.unwrap();
        assert_eq!(preview.name.as_deref(), Some("w1"));
        assert!(preview.revokes);
        assert_eq!(preview.stored.torrents, 0);
        assert_eq!(preview.unattributed.unwrap().torrents, 0);
        assert_eq!(
            c.workers.purge_preview(99, false).await.unwrap_err(),
            WorkersError::UnknownWorker
        );

        let begun = c.workers.begin_purge(w.0).await.unwrap();
        assert_eq!((begun.name.as_deref(), begun.torrents), (Some("w1"), 0));
        let standing = c.cluster.handle().standing().clone();
        assert!(standing.refuses_late(w) && standing.last_purge(w).is_some());
        let step = c.workers.purge_step(w.0).await.unwrap();
        assert_eq!((step.deleted, step.done), (0, true));
        // What it sent before can still land after the steps: a result
        // already past the writer's lease check, and its held counts.
        let mut store =
            Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
        late_commit(&mut store, w);
        drop(store);
        // The finish settles from the revoke, then sweeps and deletes them.
        let settle = Duration::from_millis(1500);
        c.workers.settle.store(
            settle.as_millis() as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
        let revoked = lock(&c.workers.revoked)[&w];
        assert_eq!(
            c.workers.finish_purge(w.0, 0).await.unwrap(),
            PurgeFinished {
                torrents: 1,
                insights_rows: 1
            }
        );
        assert!(revoked.elapsed() >= settle, "it settled");
        assert!(lock(&c.workers.revoked).get(&w).is_none());
        // Its settings row went as a revoke's does; its standing row stays.
        let store = Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
        assert_eq!(store.worker_torrents(w.0).unwrap().torrents, 0);
        let rollups: i64 = store
            .connection()
            .query_row(
                "SELECT count(*) FROM rollup_hour WHERE dim = ?1",
                [i64::from(w.0)],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rollups, 0, "its Insights rows went");
        assert!(
            store
                .settings_with_prefix(PREFS_PREFIX)
                .unwrap()
                .iter()
                .all(|(k, _)| *k != prefs_key(w))
        );
        let standing_rows = store
            .settings_with_prefix(super::super::quarantine::STANDING_PREFIX)
            .unwrap();
        assert_eq!(standing_rows.len(), 1, "{standing_rows:?}");
        drop(store);
        // Revoked: gone from the list, and it can't connect again.
        drop(s);
        let workers = &c.workers;
        until("gone from the list", || async move {
            let list = workers.list().await.unwrap();
            (list.workers.iter().all(|x| x.id != w.0), list)
        })
        .await;
        let again =
            lodestar_cluster::connect(&c.addr(), &creds, Arc::new(SystemClock), DEADLINE).await;
        assert!(again.is_err(), "a revoked worker can't reconnect");
        // A purge cut short can be finished: the standing still targets it.
        assert_eq!(c.workers.begin_purge(w.0).await.unwrap().torrents, 0);
        c.stop().await;

        let c = coordinator(dir.path(), true).await;
        let standing = c.cluster.handle().standing().clone();
        assert!(standing.refuses_late(w), "refused after the restart");
        assert!(standing.last_purge(w).is_some());
        assert!(!standing.refuses_late(other.worker()));
        assert_eq!(c.workers.purge_step(w.0).await.unwrap().deleted, 0);
        c.stop().await;
    }

    /// A purge's start runs to its end though the request is dropped
    /// (WK-13's review, F3): once the purge is saved, the worker is still
    /// revoked, not left connected.
    #[tokio::test]
    async fn a_dropped_purge_request_still_revokes_the_worker() {
        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), true).await;
        let (creds, _) = c.join("w1").await;
        let w = creds.worker();
        let s = c.connect(&creds).await;
        c.wait_status(w, StatusDto::Online).await;
        // Polled once (the task starts), then dropped.
        let request = c.workers.begin_purge(w.0);
        assert!(
            tokio::time::timeout(Duration::ZERO, request).await.is_err(),
            "it can't finish within one poll"
        );
        let workers = &c.workers;
        until("revoked and gone from the list", || async move {
            let list = workers.list().await.unwrap();
            let gone = list.workers.iter().all(|x| x.id != w.0);
            (gone && lock(&workers.revoked).contains_key(&w), list)
        })
        .await;
        assert!(c.workers.standing.get(w).purged_at.is_some());
        drop(s);
        let again =
            lodestar_cluster::connect(&c.addr(), &creds, Arc::new(SystemClock), DEADLINE).await;
        assert!(again.is_err(), "a revoked worker can't reconnect");
        c.stop().await;
    }

    /// A failed re-verification (WK-13b) quarantines its worker for that
    /// reason, takes its leases back, and is logged with the mismatch.
    #[tokio::test]
    async fn a_failed_reverification_quarantines_that_worker_only() {
        use lodestar_pipeline::reverify::{Mismatch, Verdicts};
        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), true).await;
        let (liar, _) = c.join("liar").await;
        let (honest, _) = c.join("honest").await;
        let (w, h) = (liar.worker(), honest.worker());
        let s = c.connect(&liar).await;
        let t = c.connect(&honest).await;
        c.wait_status(w, StatusDto::Online).await;
        c.wait_status(h, StatusDto::Online).await;
        assert!(granted(&s.claim(claim(1)).await.unwrap()));
        let verdicts = ReverifyVerdicts(Arc::downgrade(&c.workers));
        verdicts.failed(w, Mismatch::Name).await;
        let log = crate::test_log::text();
        let line = format!("worker={}", w.0);
        assert!(
            log.lines().any(|l| l.contains("workers.reverify_failed")
                && l.contains(&line)
                && l.contains("mismatch=")
                && l.contains("name")),
            "{log}"
        );
        let q = c.wait_status(w, StatusDto::Quarantined).await;
        assert_eq!(
            q.quarantine.unwrap().reason,
            QuarantineReason::ReverifyFailed
        );
        assert_eq!(q.leases, 0, "its leases were taken back");
        assert!(denied(&s.claim(claim(2)).await.unwrap()));
        assert_eq!(c.status(h).await.unwrap().status, StatusDto::Online);
        assert!(granted(&t.claim(claim(3)).await.unwrap()));
        // Saved: a restarted coordinator still refuses it, for that reason.
        drop((s, t));
        c.stop().await;
        let c = coordinator(dir.path(), true).await;
        let q = c.status(w).await.unwrap();
        assert_eq!(q.status, StatusDto::Quarantined);
        assert_eq!(
            q.quarantine.unwrap().reason,
            QuarantineReason::ReverifyFailed
        );
        c.stop().await;
    }

    /// Re-verification starts on the server serving when `Workers` opens
    /// (it opens after the cluster), and its sampler's key, made per open,
    /// is never saved: no settings row names it, so neither the settings
    /// API nor an export can return it (runner's condition 1).
    #[tokio::test]
    async fn reverification_starts_and_saves_no_key() {
        use lodestar_pipeline::{Pipeline, PipelineConfig};

        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
        let config = PipelineConfig {
            remote_workers: true,
            ..PipelineConfig::default()
        };
        let pipeline = Pipeline::start(config, store, vec![]).await.unwrap();
        let monitor = pipeline.monitor();
        let remote = monitor.remote().clone();
        assert!(!remote.reverifying());
        let c = coordinator_wired(
            dir.path(),
            true,
            monitor.lease_authority().clone(),
            Some(remote.clone()),
        )
        .await;
        let r = remote.clone();
        until("re-verifying", || {
            let r = r.clone();
            async move { (r.reverifying(), ()) }
        })
        .await;
        let store = Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
        let rows = store.settings_with_prefix_raw("").unwrap();
        assert!(!rows.is_empty(), "the cluster saved its own rows");
        for (key, _) in &rows {
            let key = key.to_ascii_lowercase();
            assert!(
                !["reverif", "sampl", "verif"]
                    .iter()
                    .any(|w| key.contains(w)),
                "{key}"
            );
        }
        drop(store);
        // Closing the port stops the checks, and a server opened with the
        // verdicts already set starts them again (#1243's follow-ups).
        let h = c.cluster.handle();
        h.set_allowed(false);
        let r = remote.clone();
        until("stopped with the port", || {
            let r = r.clone();
            async move { (!r.reverifying(), ()) }
        })
        .await;
        h.set_allowed(true);
        let r = remote.clone();
        until("re-verifying on the new server", || {
            let r = r.clone();
            async move { (r.reverifying(), ()) }
        })
        .await;
        c.stop().await;
        assert!(!remote.reverifying(), "no checks outlive the cluster");
        pipeline.shutdown().await.unwrap();
    }

    /// The intake `serve` attaches asks the cluster's own standing: a
    /// quarantined worker's counts are refused (they'd read in Insights
    /// again), and taken once it's released.
    #[tokio::test]
    async fn the_intake_refuses_a_quarantined_workers_counters() {
        use lodestar_cluster::proto::{Payload, ToCoordinator};
        use lodestar_pipeline::wire::CountersBatch;
        use lodestar_pipeline::{Pipeline, PipelineConfig, metric};
        use lodestar_store::Counter;

        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
        let config = PipelineConfig {
            remote_workers: true,
            flush_every: Duration::from_millis(100),
            batch_wait: Duration::from_millis(20),
            ..PipelineConfig::default()
        };
        let pipeline = Pipeline::start(config, store, vec![]).await.unwrap();
        let monitor = pipeline.monitor();
        let remote = monitor.remote().clone();
        let c = coordinator_wired(
            dir.path(),
            true,
            monitor.lease_authority().clone(),
            Some(remote.clone()),
        )
        .await;
        let (creds, _) = c.join("w1").await;
        let w = creds.worker();
        let s = c.connect(&creds).await;
        c.wait_status(w, StatusDto::Online).await;
        let counts = |batch: u64| {
            let counters = vec![Counter {
                hour: unix_now().div_euclid(3600),
                metric: metric::REDISCOVERED,
                dim: 3,
                key: 2,
                value: 40,
            }];
            let bytes = CountersBatch { batch, counters }.encode().unwrap();
            ToCoordinator::Counters(Payload { batch, bytes })
        };
        let stats = remote.stats.clone();
        let seen = || {
            (
                stats.counters.load(std::sync::atomic::Ordering::Acquire),
                stats
                    .counters_refused
                    .load(std::sync::atomic::Ordering::Acquire),
            )
        };

        c.workers.quarantine(w.0).await.unwrap();
        s.send(counts(1)).await.unwrap();
        until("refused", || async { (seen().1 >= 1, seen()) }).await;
        assert_eq!(seen(), (0, 1), "nothing taken");

        c.workers.release(w.0).await.unwrap();
        s.send(counts(2)).await.unwrap();
        until("taken", || async { (seen().0 >= 1, seen()) }).await;
        assert_eq!(seen(), (1, 1));
        drop(s);
        c.stop().await;
        drop(pipeline.shutdown().await.unwrap());
    }

    /// A release keeps a drain, and a row that doesn't read back shows as
    /// quarantined, `unreadable`, with no time.
    #[tokio::test]
    async fn a_release_keeps_a_drain_and_an_unreadable_row_is_quarantined() {
        let dir = tempfile::tempdir().unwrap();
        let c = coordinator(dir.path(), true).await;
        let (creds, _) = c.join("w1").await;
        let w = creds.worker();
        let s = c.connect(&creds).await;
        c.wait_status(w, StatusDto::Online).await;
        c.workers.drain(w.0).await.unwrap();
        c.workers.quarantine(w.0).await.unwrap();
        let r = c.workers.release(w.0).await.unwrap();
        assert_eq!(r.status, StatusDto::Draining);
        drop(s);
        c.stop().await;

        let mut store =
            Store::open(dir.path().join("lodestar.db"), StoreConfig::default()).unwrap();
        let key = format!("{}{}", super::super::quarantine::STANDING_PREFIX, w.0);
        store
            .set_settings_text(&[(key.as_str(), r#"{"v":9}"#)])
            .unwrap();
        drop(store);
        let c = coordinator(dir.path(), true).await;
        let q = c.status(w).await.unwrap();
        assert_eq!(q.status, StatusDto::Quarantined);
        assert_eq!(
            q.quarantine,
            Some(WorkerQuarantine {
                since: None,
                reason: QuarantineReason::Unreadable
            })
        );
        // The row may have held a purge: released, the worker stays
        // refused for good (paused, its results refused), across a restart.
        let r = c.workers.release(w.0).await.unwrap();
        assert_eq!(r.quarantine, None);
        assert!(c.workers.standing.get(w).purged_at.is_some());
        c.stop().await;
        let c = coordinator(dir.path(), true).await;
        let s = c.connect(&creds).await;
        c.wait_status(w, StatusDto::Paused).await;
        assert!(lodestar_pipeline::remote::Standing::refuses_late(
            &*c.workers.standing,
            w
        ));
        assert!(denied(&s.claim(claim(1)).await.unwrap()));
        drop(s);
        c.stop().await;
    }
}
