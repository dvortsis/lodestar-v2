//! The pipeline (architecture §5–§7, §18.4, §19): source plugins → intake
//! (the have-filter, then a lease from the coordinator) → the shared fetch
//! pool → prepare → the single writer.
//!
//! ```text
//!   worker side (WorkerId::LOCAL)                         │ coordinator
//!  plugins ──emit──▶ intake ──claim──────────────────────▶│ leases (harvested at grant)
//!     ▲               │  ◀──grant/held──────────────────── │
//!     │               └──new──▶ fetch pool ──▶ prepare ──Results──▶ writer ──▶ store
//!     └── peer asks ◀─────────────┘   └──lost──────────────▶│ leases (lost, once)
//!                     stored? (confirm, add source) ─────────────────▶ writer
//! ```
//!
//! The coordinator–worker boundary (§19.4) runs in-process with one
//! built-in worker, through the same leases and records remote workers
//! will use. Each stage is one task with bounded channels between them.
//! Live sources never wait (a full pipeline drops and counts), importers
//! do; the pool waits on prepare and prepare on the writer, which is the
//! backpressure that keeps memory flat.

pub mod adult_enrich;
mod books;
mod caught;
pub mod change_scan;
pub mod control;
mod coordinator;
pub mod core_rejudge;
mod dht;
mod egress;
pub mod enrich;
pub mod gate;
mod have;
pub mod health;
pub mod identify;
#[cfg(test)]
mod inject;
mod key_scan;
pub mod local_torrent;
pub mod log_events;
pub mod marginal;
pub mod parse;
mod presend;
pub mod readings;
pub mod remote;
pub mod requires;
pub mod reverify;
mod rollups;
mod setup_hold;
pub mod source_adult;
pub mod spool;
pub mod stages;
pub mod torrent_cache;
pub mod unverified;
pub mod verify_feed;
pub mod wire;
mod worker;
mod writer;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lodestar_cluster::{Claim, Claimed, LeaseAuthority, RestoredLease, WorkerId};
use lodestar_dht::node::NodeHandle;
use lodestar_filter::{
    Core, CoreRule, CsList, Engine, Handle, HeldSet, Lists, Origin, Sealer, Switches,
};
use lodestar_peer_wire::FetchOptions;
use lodestar_sources::pool::PeerWireFetcher;
use lodestar_sources::{
    Discovery, Emitter, Fetcher, Funnel, FunnelCounts, Kind, Loss, Manifest, PluginError,
    PoolConfig, PoolHandle, PoolStats, Priority, Shutdown, SourceCtx, SourcePlugin, Stage,
};
use lodestar_store::{
    Event, FilterState, HotColumns, QueuedKey, RuleSet, SourceId, SourceState, Store, StoreConfig,
    WriteBatch,
};
use lodestar_tracker_scrape::TrackerUrl;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{AbortHandle, JoinHandle};

use crate::coordinator::Coordinator;
use crate::health::{HealthConfig, HealthHandle};
use crate::stages::{Queues, WorkerStages};
use crate::worker::WorkerLeases;

pub use control::Control;
pub use coordinator::LeaseStats;
pub use dht::{DhtSource, register as register_dht, strategy};
pub use have::Have;
pub use have::{Bloom, FillGate, HaveObserver, new_key};
pub use rollups::{Rollups, metric};
pub use writer::{LIVE_FEEDS, Stopped, WriterStats, stop_save};

/// `events.kind` codes. Persisted: append only.
pub mod event {
    pub const START: u32 = 1;
    pub const STOP: u32 = 2;
    /// The crawler was paused (B14); Insights draws the gap.
    pub const PAUSE: u32 = 3;
    pub const RESUME: u32 = 4;
    /// The crawler's intensity changed; `detail` is the new one.
    pub const INTENSITY: u32 = 5;
}

const FIRST_RUN_SETTING: &str = "first_run_at";

/// The lease-token epoch the last start took, and the run that keeps the
/// saved queue's rows with the funnel's counts ([`books`]): the queue is as
/// the counts say only while the two are the same epoch. A build that
/// doesn't keep them so takes an epoch of its own at its start, before it
/// counts anything, and leaves the second alone.
pub use lodestar_store::{EPOCH_FLOOR_SETTING, QUEUE_COUNTED_SETTING};

/// This run's lease-token epoch: its start second, unless an earlier run
/// took that one or later ([`EPOCH_FLOOR_SETTING`]) or a saved holder's
/// token is from that one or later; then one past the latest of those.
/// Saved as the next start's floor, on disk even if the power is lost,
/// before any token is issued.
fn run_epoch(floor: Option<i64>, queue: &[QueuedKey], now: i64) -> u32 {
    let floor = floor.and_then(|f| u32::try_from(f).ok());
    let held = queue
        .iter()
        .filter_map(|q| q.held)
        .map(|h| (h.token >> 32) as u32)
        .max();
    let after = |e: Option<u32>| e.map_or(0, |e| e.saturating_add(1));
    (now.clamp(0, i64::from(u32::MAX)) as u32)
        .max(after(floor))
        .max(after(held))
}

/// Takes over the saved queue: the keys to lease again, and this run's
/// epoch.
///
/// First, a row whose key is stored is counted and removed
/// ([`Store::settle_fetch_queue`]), so it's neither fetched nor counted
/// again. Then, in one durable transaction, the other rows left out go, with
/// the counts of their ends, and the queue becomes this run's.
fn start_queue(
    store: &mut Store,
    finders: &std::collections::HashSet<SourceId>,
    states: &HashMap<SourceId, SourceState>,
    now: i64,
) -> Result<(Vec<QueuedKey>, u32), Error> {
    store.settle_fetch_queue(Stage::Stored as u8)?;
    let floor = store.setting_i64(EPOCH_FLOOR_SETTING)?;
    let mark = store.setting_i64(QUEUE_COUNTED_SETTING)?;
    let counted = floor.is_some() && mark == floor;
    if mark == Some(0) {
        lodestar_log::log_event!(log_events::QUEUE_CHANGES_DROPPED);
    }
    let mut left_out = Vec::new();
    let ends = FunnelCounts::default();
    let end = |q: &QueuedKey, stage, loss| {
        if counted {
            ends.record(q.cohort, q.source, stage, loss);
        }
    };
    let mut queue = store.load_fetch_queue()?;
    queue.retain(|q| {
        // Refetches are queued afresh from the store by the verify feeder,
        // which saves its walk below the keys it has in flight, so a saved
        // one whose import was removed while the server was stopped isn't
        // fetched into a new, crawled-looking row (and one saved before
        // they had their own cohort doesn't land in the funnel). None is
        // saved any more; one from an older queue is matched by strategy
        // code and owner ([`saved_refetch`]): `REFETCH_COHORT`, or, for
        // queues saved before it, a peer finder's key (refetches were
        // queued under one). A plugin's own strategy codes are its own, so
        // a non-finder's keys under 200 stay.
        let keep = if !in_funnel(q.cohort) || (!counted && saved_refetch(q, finders)) {
            false
        } else if !counted && matches!(store.find(&q.info_hash), Ok(Some(_))) {
            // Settled above in a queue that's counted.
            false
        } else {
            match states.get(&q.source) {
                // Its counts are gone, so its keys have no find to end.
                Some(SourceState::Purged) => false,
                // The writer would refuse what's fetched for it, and end it
                // so.
                Some(SourceState::Disabled) if counted => {
                    end(q, Stage::Lost, Some(Loss::Evicted));
                    false
                }
                _ => true,
            }
        };
        if !keep {
            left_out.push(q.info_hash);
        }
        keep
    });
    let epoch = run_epoch(floor, &queue, now);
    let ends = ends.drain();
    store.start_fetch_queue(
        &left_out,
        &ends,
        &rollups::funnel_events(&ends, now),
        &[
            (EPOCH_FLOOR_SETTING, i64::from(epoch)),
            (QUEUE_COUNTED_SETTING, i64::from(epoch)),
        ],
    )?;
    Ok((queue, epoch))
}
/// How long a plugin gets to stop before it's aborted, unless the config
/// says otherwise ([`PipelineConfig::plugin_stop_timeout`]).
pub const PLUGIN_STOP_TIMEOUT: Duration = Duration::from_secs(15);
/// A source's `last_error` once its task panicked: the panic's own message
/// is never shown, since it may hold anything.
pub const STOPPED_UNEXPECTEDLY: &str = "stopped unexpectedly";
/// A worker silent this long loses its leases (§19.3).
const LEASE_TTL_SECS: i64 = 600;
const HEARTBEAT_EVERY: Duration = Duration::from_secs(5);
/// Saved rows of ended leases updated per write.
const ENDED_ROWS: usize = 4_096;
/// How long updates of saved rows gather before a write: the least time
/// between two, unless the first was full.
const ENDED_GATHER: Duration = Duration::from_millis(100);

/// The cohort a queued refetch carries instead of an hour. A refetch
/// completes an import's record; it isn't a crawl discovery, so no funnel
/// hook counts it (no cohort row, no `FUNNEL_EVENTS`, no Fetch stage).
/// The pool reports progress by cohort alone, so the cohort is the flag
/// that reaches every hook. Far in the future, so it sorts after real
/// hours and `cohort * 3600` can't overflow.
pub(crate) const REFETCH_COHORT: i64 = i64::MAX / 3600;

/// Whether a key under `cohort` is the crawl's, and counted in the funnel.
pub(crate) fn in_funnel(cohort: i64) -> bool {
    cohort != REFETCH_COHORT
}

#[derive(Debug, Clone)]
pub struct PipelineConfig {
    /// Remote workers may join this run ("Allow workers"): the fetch queue
    /// it starts from is kept for a day, for late results (plan Q7).
    pub remote_workers: bool,
    pub pool: PoolConfig,
    pub fetch: FetchOptions,
    /// Per-plugin priority overrides, by manifest id (`config.toml`).
    /// One saved in the app (`PATCH /sources/{id}`) wins over these.
    pub priorities: HashMap<String, Priority>,
    /// The content filter (§20), shared with the API so rule changes
    /// apply live. The store's CS-1 entries and switches are added at
    /// start.
    pub filter: Arc<Handle>,
    /// Seals quarantined names (§20.3); without it none are kept.
    pub sealer: Option<Arc<Sealer>>,
    /// How long quarantine holds a torrent before purging it.
    pub quarantine: Duration,
    /// How long filter hits are kept (0–30 days, §20.11).
    pub filter_hits: Duration,
    /// Tombstoned and quarantined keys, shared with the API so a release
    /// takes effect at once. The store's are added at start.
    pub held: Arc<HeldSet>,
    /// Set by the API when stored torrents were marked for classifying
    /// again (a classification rule changed): background enrichment
    /// starts another pass.
    pub reenrich: Arc<AtomicBool>,
    /// The crawler warm-up window: torrents found this soon after the
    /// first run are flagged `BACKFILL` (§6).
    pub backfill: Duration,
    pub flush_every: Duration,
    pub save_queue_every: Duration,
    /// How often the verify feeder tops the pool up
    /// ([`verify_feed::TICK`]; tests shorten it).
    pub verify_tick: Duration,
    pub batch_max: usize,
    pub batch_wait: Duration,
    pub intake_capacity: usize,
    /// The writer keeps these up to date after each commit (§7).
    pub hot: Option<Arc<HotColumns>>,
    /// The scrape scheduler; `None` turns scraping off.
    pub health: Option<HealthSetup>,
    /// A search index will report its commits to the gate
    /// ([`gate::GateStats::searchable`]), so the writer hands new ids
    /// over from its first commit. Off with search off.
    pub gate_follows_index: bool,
    /// `sources.verify_unverified` (§18.4, plan SRC-2): fetch unverified
    /// items' metadata through the shared pool so they can be promoted.
    /// Off by default until the crawler acceptance soak closes.
    pub verify_unverified: bool,
    /// Builds each enabled plugin's HTTP client on its egress setting
    /// (§18.4, §18.7). `None` (tests): plugins get no egress at all
    /// ([`lodestar_sources::NoEgress`]), so nothing leaves the machine.
    pub egress: Option<lodestar_sources::EgressFactory>,
    /// The torrent-cache plugin's manifest id (SRC-13b): while it's
    /// registered and enabled, [`Pipeline::torrent_cache_feed`] takes its
    /// verified files to be judged and stored. `None`: no feed.
    pub torrent_cache: Option<&'static str>,
    /// The manifest ids of the adult-enrichment plugins the host runs
    /// (`adult_enrich::AdultEnrichSource`, ENR-1c): only these may attach
    /// an adult-enrichment section. `Kind::Enrichment` alone isn't enough:
    /// the torrent cache is that kind too. Empty: none may.
    pub adult_enrichers: Vec<&'static str>,
    /// The setup hold (LEGAL-2, [`setup_hold`]): reads `true` once the
    /// instance is set up. While it reads `false`, no plugin starts, the
    /// scrape scheduler waits and the pool starts paused. `None`: no hold.
    pub setup_done: Option<watch::Receiver<bool>>,
    /// X-vpn-bind: the guard of the network interface the crawl is limited
    /// to. While it's down, [`Control`] keeps the crawler paused (as the
    /// setup hold does) and the DHT plugin runs no node. The guard itself
    /// is the binary's, which also hands it to the DHT, fetch and scrape
    /// sockets. `None`: crawl by any route, as before.
    pub vpn: Option<Arc<lodestar_network_policy::iface::Guard>>,
    /// The companion manager's snapshots ([`requires`], CMP-10): a plugin
    /// that needs a companion runs only while it's there and healthy.
    /// `None`: no plugin is held for a companion, so the gate is off until
    /// the companion manager exists. CMP-5 must wire `Some`; with `Some`
    /// the gate fails closed.
    pub companions: Option<requires::Companions>,
    /// How long a plugin, or its egress monitor, gets to end after its
    /// stop before it's aborted ([`PLUGIN_STOP_TIMEOUT`]); at the
    /// pipeline's stop and a purge alike. Shorter in tests.
    pub plugin_stop_timeout: Duration,
    /// Run by each of the core re-judge's readers before it reads a chunk
    /// (X-rejudge-parallel): the binary has them wait while a search runs.
    /// `None`: they never wait.
    pub rejudge_yield: Option<core_rejudge::YieldHook>,
    /// Tests only: run on the have-filter's fill thread after its scan and
    /// before it's marked filled, so a test can hold the fill
    /// (X-healthz-cold-start).
    #[doc(hidden)]
    pub fill_gate: Option<FillGate>,
    /// Tests only: run on the fill thread before it counts the stored
    /// torrents, so a test can hold the count's null window
    /// (X-healthz-count-async).
    #[doc(hidden)]
    pub count_gate: Option<FillGate>,
}

/// How often a running plugin's non-direct route is probed, so a route
/// that goes down abandons the requests in flight (SRC-5's kill switch).
pub const EGRESS_PROBE_EVERY: Duration = Duration::from_secs(15);

/// What the scrape scheduler needs besides its settings.
#[derive(Debug, Clone)]
pub struct HealthSetup {
    pub config: HealthConfig,
    pub trackers: Vec<TrackerUrl>,
    /// The database, for the scheduler's own read-only connection.
    pub db: PathBuf,
    pub store: StoreConfig,
    /// The DHT plugin's node, for BEP 33 scrapes, while it runs.
    pub dht: Option<Arc<Mutex<Option<NodeHandle>>>>,
}

impl Default for PipelineConfig {
    fn default() -> Self {
        PipelineConfig {
            remote_workers: false,
            pool: PoolConfig::default(),
            fetch: FetchOptions::default(),
            priorities: HashMap::new(),
            filter: Arc::new(default_filter()),
            sealer: None,
            quarantine: Duration::from_secs(30 * 86_400),
            filter_hits: Duration::from_secs(30 * 86_400),
            held: Arc::new(HeldSet::default()),
            reenrich: Arc::new(AtomicBool::new(false)),
            backfill: Duration::from_secs(30 * 86_400),
            flush_every: Duration::from_secs(5),
            save_queue_every: Duration::from_secs(300),
            verify_tick: verify_feed::TICK,
            batch_max: 256,
            batch_wait: Duration::from_millis(250),
            intake_capacity: 16_384,
            hot: None,
            health: None,
            gate_follows_index: false,
            verify_unverified: false,
            egress: None,
            torrent_cache: None,
            adult_enrichers: Vec::new(),
            setup_done: None,
            vpn: None,
            companions: None,
            plugin_stop_timeout: PLUGIN_STOP_TIMEOUT,
            rejudge_yield: None,
            fill_gate: None,
            count_gate: None,
        }
    }
}

/// The shipped child-safety core with nothing added.
pub fn default_filter() -> Handle {
    let lists = Lists::shipped().expect("shipped term lists parse");
    Handle::new(Engine::new(Core::new(
        lists,
        CsList::default(),
        Switches::default(),
    )))
}

/// What the filter is built from in the store: CS-1 entries, CS-8
/// signatures and your switches ([`FilterState`]), packs and your rules,
/// your classification rules, and SP-4's signature rows (RP-5). The
/// floor's config files and the
/// subscribed lists are synced into the store and applied before this
/// (the binary does that, at the server's start and in `lodestar import`).
#[derive(Debug, Clone)]
pub struct StoreFilter {
    pub state: FilterState,
    pub rules: RuleSet,
    pub class_rules: Vec<(i64, String, bool)>,
    /// SP-4's signature rows, as stored: a row that isn't text is kept as
    /// its bytes, so it's reported as unreadable and spoils no other.
    pub spam_sigs: Vec<lodestar_store::RawSetting>,
}

impl StoreFilter {
    pub fn read(store: &Store) -> Result<StoreFilter, lodestar_store::Error> {
        Ok(StoreFilter {
            state: store.filter_state()?,
            rules: store.rule_set()?,
            class_rules: store.class_rules()?,
            spam_sigs: store.settings_with_prefix_raw(lodestar_filter::spam_sigs::PREFIX)?,
        })
    }
}

/// Loads the store's filter into `filter`, the one way both the server
/// and `lodestar import` build it: CS-1 entries, CS-8 signatures and your
/// switches into the core, then packs, your rules and your
/// classification rules into the engine. Returns the notes for rules
/// that no longer parse; they're skipped.
pub fn load_filter(filter: &Handle, from: &StoreFilter) -> Vec<String> {
    let state = &from.state;
    filter.update(|core| {
        for (hash, origin) in &state.cs_hashes {
            let origin = Origin::from_code(*origin).unwrap_or_else(|| {
                lodestar_log::log_event!(
                    log_events::CS_ORIGIN_UNKNOWN,
                    origin = u64::from(*origin)
                );
                Origin::Imported
            });
            core.cs.add_hash(*hash, origin);
        }
        for sig in &state.cs_sigs {
            core.cs.add_sig(*sig);
        }
        for (rule, on) in &state.switches {
            if let Some(r) = CoreRule::from_id(rule) {
                let _ = core.switches.set(r, *on);
            }
        }
    });
    filter.update_engine(|e| {
        e.core_epoch = state.core_epoch;
        let mut notes = e.load_rules(&from.rules);
        notes.extend(e.load_class_rules(&from.class_rules));
        notes.extend(e.load_spam_sigs(&from.spam_sigs));
        notes
    })
}

#[derive(Debug)]
pub enum Error {
    Store(lodestar_store::Error),
    Join(tokio::task::JoinError),
    /// Reading or writing the hot-column snapshot.
    Io(std::io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Store(e) => e.fmt(f),
            Error::Join(e) => write!(f, "pipeline task failed: {e}"),
            Error::Io(e) => write!(f, "hot columns: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<lodestar_store::Error> for Error {
    fn from(e: lodestar_store::Error) -> Self {
        Error::Store(e)
    }
}

/// Counters for the intake stage.
#[derive(Debug, Default)]
pub struct IntakeStats {
    pub received: AtomicU64,
    /// Already stored according to the have-filter (confirmed by the writer).
    pub known: AtomicU64,
    /// New keys leased to this worker and sent to the pool.
    pub to_pool: AtomicU64,
    /// Rediscoveries dropped because the writer was behind.
    pub dropped: AtomicU64,
    /// Keys refused before fetching: CS-1 hashes, tombstones, quarantine.
    pub refused: AtomicU64,
    /// Discoveries with claims sent to the writer to judge and store as
    /// unverified items (SRC-2), not to the pool.
    pub claims: AtomicU64,
}

/// One plugin of this build, running or not.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceStatus {
    pub id: SourceId,
    pub plugin: &'static str,
    pub name: &'static str,
    pub running: bool,
    /// Its stored state allowed it to run at this start (§18.1): a
    /// disabled, paused or purged source isn't started at all.
    pub enabled: bool,
    /// It was stopped on purpose since: turned off, purged, or without what
    /// it needs to be on. One turned on again waits for the next start.
    pub turned_off: bool,
    /// Keys the plugin dropped because the pipeline was full.
    pub dropped: u64,
    pub manifest: Manifest,
    /// The priority it started with.
    pub priority: Priority,
    /// Why it stopped, if it stopped with an error.
    pub last_error: Option<String>,
    /// Its politeness, config and placement (`SourcePlugin::policy`).
    pub policy: lodestar_sources::Policy,
    /// Its egress as it runs: `None` when it isn't running or has no
    /// egress configured.
    pub egress: Option<EgressLive>,
    /// Who resolves names for it on a SOCKS5 route left on `auto`
    /// ([`egress::auto_dns`]).
    pub auto_dns: lodestar_sources::SocksDns,
    /// Its settings can be written through the API
    /// (`SourcePlugin::config_editable`).
    pub config_editable: bool,
    /// What its own polls report (SRC-06): its limiter's worst state, the
    /// last answer, poll, parse and failure. Empty for a plugin that never
    /// started; kept as it was for one that stopped.
    pub plugin_health: lodestar_sources::PluginHealth,
}

impl SourceStatus {
    /// Whether Lodestar itself isn't healthy because of this source: it's
    /// the crawler (the DHT), it should be running, and it isn't. Any other
    /// source is an extra: a wrong key or address, or a service that's
    /// down, is that source's trouble, and its status says so.
    pub fn is_down(&self) -> bool {
        self.plugin == dht::MANIFEST.id && self.enabled && !self.turned_off && !self.running
    }
}

/// A running plugin's egress: its kill switch's view, the route it was
/// built with (`None` when it couldn't be: a proxy name that didn't
/// resolve, an unreadable setting), and the saved setting it was built
/// from.
#[derive(Debug, Clone, PartialEq)]
pub struct EgressLive {
    pub status: lodestar_sources::EgressStatus,
    pub route: Option<lodestar_sources::Egress>,
    pub setting: control::SavedEgress,
}

struct SourceEntry {
    id: SourceId,
    plugin: Arc<dyn SourcePlugin>,
    emitter: Emitter,
    running: Arc<AtomicBool>,
    enabled: bool,
    /// Set by [`Monitor::stop_source`].
    turned_off: AtomicBool,
    priority: Priority,
    error: Arc<Mutex<Option<String>>>,
    egress: Option<egress::Built>,
    /// Stops this plugin alone ([`Monitor::stop_source`]); `None` for one
    /// that never started. The pipeline's own shutdown sets it too.
    stop: Option<Arc<watch::Sender<bool>>>,
    /// The plugin's task, to abort one that ignores its stop.
    task: Option<tokio::task::AbortHandle>,
    /// Its kit's limiter and report, for its health (SRC-06); `None` for
    /// one that never started.
    probe: Option<lodestar_sources::Probe>,
}

/// A cheap, cloneable view of a running pipeline's counters, for metrics
/// and the status page.
#[derive(Clone)]
pub struct Monitor {
    pool: PoolHandle,
    intake: Arc<IntakeStats>,
    writer: Arc<WriterStats>,
    leases: Arc<LeaseStats>,
    authority: Arc<LeaseAuthority>,
    remote: Arc<remote::RemoteIntake>,
    have: Arc<Have>,
    sources: Arc<Vec<SourceEntry>>,
    /// The torrents stored at start, once the fill thread has counted
    /// them in the snapshot taken before the writer started; unset until
    /// then (X-healthz-count-async).
    stored_at_start: Arc<std::sync::OnceLock<u64>>,
    started_at: i64,
    health: Option<HealthHandle>,
    hot: Option<Arc<HotColumns>>,
    rollups: Arc<Rollups>,
    gate: Arc<gate::GateStats>,
    /// [`PipelineConfig::setup_done`], for [`Control`] to lift the hold.
    setup_done: Option<watch::Receiver<bool>>,
    /// [`PipelineConfig::vpn`], for [`Control`]'s VPN hold.
    vpn: Option<Arc<lodestar_network_policy::iface::Guard>>,
    /// [`PipelineConfig::companions`], for [`Monitor::companion_state`].
    companions: Option<requires::Companions>,
    /// [`PipelineConfig::reenrich`], for [`Control`]: a purge that removed
    /// claims starts another backfill pass (ENR-G).
    reenrich: Arc<AtomicBool>,
    /// [`PipelineConfig::plugin_stop_timeout`].
    stop_timeout: Duration,
    /// The verify feeder's counters (X-import-verify-refetch).
    verify: Arc<verify_feed::VerifyStats>,
    /// Asks the verify feeder for an opened torrent, while it runs
    /// (X-verify-opened-first).
    verify_opened: Option<verify_feed::Opened>,
    /// The stages every torrent goes through ([`Monitor::stopped_stages`]).
    stages: Arc<Stages>,
}

/// The stages every torrent goes through, watched while the pipeline runs.
#[derive(Debug)]
struct Stages {
    tasks: [(&'static str, AbortHandle); 4],
    /// The intake ran out of work and returned: both its emitters' channels
    /// closed, as they do when no source is on. That's no fault.
    intake_done: Arc<AtomicBool>,
    /// The pipeline is stopping them.
    stopping: AtomicBool,
}

impl Stages {
    /// Those that ended by themselves.
    fn stopped(&self) -> Vec<&'static str> {
        let ended: Vec<&'static str> = (self.tasks.iter())
            .filter(|(_, task)| task.is_finished())
            .map(|(name, _)| *name)
            .filter(|name| *name != "intake" || !self.intake_done.load(Ordering::Acquire))
            .collect();
        // Read after the tasks: a stop says so before it ends any of them.
        if self.stopping.load(Ordering::Acquire) {
            return Vec::new();
        }
        ended
    }
}

/// How often [`watch_stages`] looks.
const WATCH_STAGES_EVERY: Duration = Duration::from_secs(1);

/// Logs, once, each stage that ends while nothing is stopping it (a panic,
/// or a bug that ended its loop). It isn't started again: its channels and
/// what it held ended with it. Nor does the process end, so search and the
/// web UI stay up, and `/healthz` says what stopped.
async fn watch_stages(stages: Arc<Stages>) {
    let mut said: Vec<&'static str> = Vec::new();
    loop {
        for stage in stages.stopped() {
            if !said.contains(&stage) {
                said.push(stage);
                lodestar_log::log_event!(log_events::STAGE_STOPPED, stage = stage);
            }
        }
        tokio::time::sleep(WATCH_STAGES_EVERY).await;
    }
}

/// [`watch_stages`]' task, which ends with the pipeline.
struct StageWatch(JoinHandle<()>);

impl Drop for StageWatch {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl std::fmt::Debug for Monitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Monitor")
            .field("started_at", &self.started_at)
            .finish_non_exhaustive()
    }
}

impl Monitor {
    pub fn pool(&self) -> &PoolHandle {
        &self.pool
    }

    /// Stops source `id`'s plugin alone, for a purge (SRC-14b): signals
    /// its stop, waits up to the plugin stop timeout for it to end, then
    /// aborts it, and drops every key it queued in the pool (a key others
    /// found too keeps them). Returns the number of keys dropped. A
    /// source that isn't running only has its keys dropped. Its egress
    /// monitor ends with it.
    pub async fn stop_source(&self, id: SourceId) -> usize {
        if let Some(s) = self.sources.iter().find(|s| s.id == id) {
            // Before it stops, so it never reads as stopped by itself.
            s.turned_off.store(true, Ordering::Relaxed);
            if let Some(stop) = &s.stop {
                let _ = stop.send(true);
            }
            let running = Arc::clone(&s.running);
            let ended = tokio::time::timeout(self.stop_timeout, async {
                while running.load(Ordering::Relaxed) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await;
            if ended.is_err() {
                lodestar_log::log_event!(
                    log_events::SOURCE_STOP_TIMEOUT,
                    plugin = s.plugin.manifest().id
                );
                if let Some(task) = &s.task {
                    task.abort();
                }
                s.running.store(false, Ordering::Relaxed);
            }
        }
        self.pool.drop_source(id).await
    }

    /// The stages that ended by themselves (a bug): `intake`, `pool`,
    /// `prepare` or `writer`. An intake with no source left to read isn't
    /// one. Nothing new is stored then until a restart.
    /// Empty while they run, and once the pipeline is stopping.
    pub fn stopped_stages(&self) -> Vec<&'static str> {
        self.stages.stopped()
    }

    pub fn pool_stats(&self) -> &PoolStats {
        self.pool.stats()
    }

    pub fn intake_stats(&self) -> &IntakeStats {
        &self.intake
    }

    pub fn writer_stats(&self) -> &WriterStats {
        &self.writer
    }

    /// The verify feeder's counters (X-import-verify-refetch): zero while
    /// it doesn't run (no peer finder, or a store it can't reopen).
    pub fn verify_stats(&self) -> &verify_feed::VerifyStats {
        &self.verify
    }

    /// Asks the verify feeder for a torrent somebody has opened
    /// (X-verify-opened-first); `None` while it doesn't run.
    pub fn verify_opened(&self) -> Option<&verify_feed::Opened> {
        self.verify_opened.as_ref()
    }

    /// The crawler gate's counters (owner-decisions §2.25).
    pub fn gate(&self) -> &Arc<gate::GateStats> {
        &self.gate
    }

    /// The coordinator's in-flight leases.
    pub fn lease_stats(&self) -> &LeaseStats {
        &self.leases
    }

    /// The coordinator's one lease authority (§19.3), for the cluster
    /// server once remote workers are allowed (`ClusterServer::with_hooks`).
    /// The built-in worker uses it directly; nothing here opens a cluster
    /// CA or binds a port.
    pub fn lease_authority(&self) -> &Arc<LeaseAuthority> {
        &self.authority
    }

    /// The intake for remote workers' results, counters and hints (WK-9),
    /// for the cluster server once workers are allowed.
    pub fn remote(&self) -> &Arc<remote::RemoteIntake> {
        &self.remote
    }

    pub fn have(&self) -> &Have {
        &self.have
    }

    /// Torrents stored, without a table scan: the count at start plus
    /// what the writer has added since. `None` until the start-up count
    /// lands, seconds after a start (X-healthz-count-async), and for the
    /// rest of the run if the store couldn't be counted in the start's
    /// snapshot: never a partial or guessed number.
    pub fn torrents(&self) -> Option<u64> {
        let at_start = *self.stored_at_start.get()?;
        Some(at_start + self.writer.stored.load(Ordering::Relaxed))
    }

    /// Unix seconds.
    pub fn started_at(&self) -> i64 {
        self.started_at
    }

    /// The setup hold this pipeline started with ([`setup_hold`]).
    pub fn setup_done(&self) -> Option<&watch::Receiver<bool>> {
        self.setup_done.as_ref()
    }

    /// The crawl's interface guard (X-vpn-bind), when it has one.
    pub fn vpn(&self) -> Option<&Arc<lodestar_network_policy::iface::Guard>> {
        self.vpn.as_ref()
    }

    /// The scrape scheduler, when scraping is on.
    pub fn health(&self) -> Option<&HealthHandle> {
        self.health.as_ref()
    }

    pub fn hot(&self) -> Option<&Arc<HotColumns>> {
        self.hot.as_ref()
    }

    /// Counters the writer flushes into the Insights rollups; for stages
    /// outside the pipeline (the API's Serve counters).
    pub fn rollups(&self) -> &Arc<Rollups> {
        &self.rollups
    }

    pub fn sources(&self) -> Vec<SourceStatus> {
        self.sources
            .iter()
            .map(|s| SourceStatus {
                id: s.id,
                plugin: s.plugin.manifest().id,
                name: s.plugin.manifest().name,
                running: s.running.load(Ordering::Relaxed),
                enabled: s.enabled,
                turned_off: s.turned_off.load(Ordering::Relaxed),
                dropped: s.emitter.dropped(),
                manifest: s.plugin.manifest().clone(),
                priority: s.priority,
                last_error: s.error.lock().expect("source error lock").clone(),
                policy: *s.plugin.policy(),
                // A plugin that stopped has no live route.
                egress: s
                    .egress
                    .as_ref()
                    .filter(|_| s.running.load(Ordering::Relaxed))
                    .map(|b| EgressLive {
                        status: b.egress.status(),
                        route: b.route.clone(),
                        setting: b.setting.clone(),
                    }),
                auto_dns: egress::auto_dns(&*s.plugin),
                config_editable: s.plugin.config_editable(),
                plugin_health: s
                    .probe
                    .as_ref()
                    .map_or(lodestar_sources::PluginHealth::NONE, |p| p.health()),
            })
            .collect()
    }

    /// The settings source `id` was built with at this start, in its saved
    /// form (`SourcePlugin::config_json`); `None` when it has none.
    pub fn running_config(&self, id: SourceId) -> Option<String> {
        self.sources
            .iter()
            .find(|s| s.id == id)?
            .plugin
            .config_json()
    }

    /// Whether source `id` keeps the credentials it was built with until
    /// the next start (`SourcePlugin::pins_credentials`).
    pub fn pins_credentials(&self, id: SourceId) -> bool {
        self.sources
            .iter()
            .any(|s| s.id == id && s.plugin.pins_credentials())
    }

    /// The addresses source `id` would contact from the next start with
    /// `config` saved, for a plugin whose settings name them
    /// (`SourcePlugin::saved_addresses`).
    pub fn saved_addresses(&self, id: SourceId, config: Option<&str>) -> Option<Vec<String>> {
        self.sources
            .iter()
            .find(|s| s.id == id)?
            .plugin
            .saved_addresses(config)
    }

    /// Whether what source `id` sends to its own addresses can be read on
    /// the way, by a proxy say, with `config` saved: one of them isn't
    /// `https` (or `wss`), or can't be told. `false` while nothing is saved
    /// that names one.
    pub fn sends_in_clear(&self, id: SourceId, config: Option<&str>) -> bool {
        let Some(s) = self.sources.iter().find(|s| s.id == id) else {
            return true;
        };
        match s.plugin.saved_addresses(config) {
            Some(named) if named.is_empty() => config.is_some(),
            Some(named) => named.iter().any(|a| !a.starts_with("https://")),
            None if s.plugin.config_editable() => true,
            None => {
                let listed = s.plugin.manifest().endpoints;
                listed
                    .iter()
                    .any(|e| !matches!(e.protocol, "https" | "wss"))
            }
        }
    }

    /// Source `id`'s settings checked by its plugin
    /// (`SourcePlugin::check_config`): the form to save, or why not.
    /// `None` for a source this build doesn't have.
    pub fn check_config(
        &self,
        id: SourceId,
        json: &str,
    ) -> Option<Result<String, lodestar_sources::ConfigRefusal>> {
        let s = self.sources.iter().find(|s| s.id == id)?;
        Some(if s.plugin.config_editable() {
            s.plugin.check_config(json)
        } else {
            Err(lodestar_sources::ConfigRefusal(
                "this source has no settings to change",
            ))
        })
    }
}

pub struct Pipeline {
    monitor: Monitor,
    _stage_watch: StageWatch,
    tasks: Vec<JoinHandle<Result<(), PluginError>>>,
    /// The egress monitors (`egress::watch`).
    egress_tasks: Vec<JoinHandle<()>>,
    stop_plugins: watch::Sender<bool>,
    stop_intake: watch::Sender<bool>,
    stop_pool: watch::Sender<bool>,
    /// Tells the writer the stop has begun (PIPE-03): a batch waiting on a
    /// failing store gets one last try, and the writer reads again.
    stop_writer: watch::Sender<bool>,
    intake: JoinHandle<()>,
    pool_task: JoinHandle<Vec<QueuedKey>>,
    prepare: JoinHandle<()>,
    heartbeat: JoinHandle<()>,
    /// The verify feeder, while it runs; stopped with the heartbeat.
    verify_feed: Option<JoinHandle<()>>,
    saver: JoinHandle<()>,
    ender: JoinHandle<()>,
    finish: oneshot::Sender<Vec<QueuedKey>>,
    writer: JoinHandle<Stopped>,
    /// The scrape scheduler, stopped first.
    health: Option<(watch::Sender<bool>, JoinHandle<Store>)>,
    /// The torrent-cache feed and its judge task (SRC-13b).
    torrent_cache: Option<(torrent_cache::Feed, JoinHandle<()>)>,
    /// The uploads handle and its judge task (UP-0).
    uploads: (local_torrent::Uploads, JoinHandle<()>),
    /// The registered always-adult sources ([`Pipeline::adult_sources`]).
    adult: source_adult::AdultSources,
    /// The node's parse pool ([`Pipeline::parses`]).
    parses: parse::Parses,
}

impl std::fmt::Debug for Pipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pipeline")
            .field("sources", &self.tasks.len())
            .finish_non_exhaustive()
    }
}

impl Pipeline {
    /// Starts every stage and the given plugins, with the real peer-wire
    /// fetcher.
    pub async fn start(
        config: PipelineConfig,
        store: Store,
        plugins: Vec<Arc<dyn SourcePlugin>>,
    ) -> Result<Pipeline, Error> {
        let fetcher = Arc::new(PeerWireFetcher(config.fetch.clone()));
        Pipeline::start_with(config, store, plugins, fetcher).await
    }

    pub async fn start_with(
        config: PipelineConfig,
        store: Store,
        plugins: Vec<Arc<dyn SourcePlugin>>,
        fetcher: Arc<dyn Fetcher>,
    ) -> Result<Pipeline, Error> {
        let manifests: Vec<Registering> = plugins
            .iter()
            .map(|p| {
                let m = p.manifest();
                Registering {
                    manifest: m.clone(),
                    credentials: p.policy().credentials,
                    peer_finder: m.is(Kind::PeerFinder),
                }
            })
            .collect();
        let backfill = config.backfill.as_secs() as i64;
        let (
            store,
            registered,
            mut queue,
            (have, fill),
            backfill_until,
            store_filter,
            refetch_finder,
            epoch,
        ) = tokio::task::spawn_blocking(move || prepare(store, &manifests, backfill))
            .await
            .map_err(Error::Join)??;
        // For the verify feeder's own connection, before the writer takes
        // the store.
        let verify_reopen = store.reopen_args();
        // Uploads (UP-0) are stored under a built-in source, as imports
        // register theirs.
        let (store, upload_source) = tokio::task::spawn_blocking(move || {
            let mut store = store;
            let id = store.register_source(local_torrent::SOURCE, "1", unix_now());
            (store, id)
        })
        .await
        .map_err(Error::Join)?;
        let upload_source = upload_source?;
        // The plugins' state (SRC-01): kept in the store's `source_state`,
        // so what a plugin keeps "so a restart doesn't reset it" is kept.
        // One connection of their own beside the writer's, shared by every
        // plugin: each state call is one small transaction under the same
        // busy timeout as the writer's, so neither fails the other. A store
        // in memory (tests) has no file to open again: its plugins keep
        // their state in memory, as every plugin did before.
        let plugin_state = match store.reopen_args() {
            Some((path, cfg)) => {
                let conn = tokio::task::spawn_blocking(move || Store::open(&path, cfg))
                    .await
                    .map_err(Error::Join)??;
                Some(Arc::new(std::sync::Mutex::new(conn)))
            }
            None => None,
        };
        // The sources SP-3 counts, with a publisher or without (RP-4).
        let flood = writer::Flooding::for_sources(
            registered
                .iter()
                .zip(&plugins)
                .map(|((id, ..), p)| (*id, p.manifest())),
        );
        // The sources whose every find is classified adult (X-source-adult).
        let adult = source_adult::AdultSources::of(
            registered
                .iter()
                .zip(&plugins)
                .map(|((id, ..), p)| (*id, p.manifest())),
        );
        // The adult-enrichment sources (ENR-1b): only they may attach an
        // enrichment section to a claim.
        let enrichers = adult_enrich::EnrichSources::of(
            registered
                .iter()
                .zip(&plugins)
                .map(|((id, ..), p)| (*id, p.manifest())),
            &config.adult_enrichers,
        );
        let enricher_consent = adult_enrich::EnricherConsent::of(
            registered
                .iter()
                .zip(&plugins)
                .map(|((id, ..), p)| (*id, p.manifest(), p.policy().credentials)),
            enrichers,
        );
        // The torrents are counted on the fill thread
        // (`pipeline.torrents_counted`), so not here.
        lodestar_log::log_event!(log_events::STARTING, queued = queue.len());
        let stored_at_start = Arc::new(std::sync::OnceLock::new());
        if let Some(n) = fill.counted {
            let _ = stored_at_start.set(n);
        }
        let have = Arc::new(have);
        for note in load_filter(&config.filter, &store_filter) {
            let (what, rule, reason) = log_events::filter_note(&note);
            lodestar_log::log_event!(
                log_events::FILTER_RULE_SKIPPED,
                what = what,
                rule = rule,
                reason = reason
            );
        }
        let held = config.held.clone();
        for (h, _) in &store_filter.state.held {
            held.insert(*h);
        }
        let funnel = Arc::new(FunnelCounts::default());
        let rollups = Arc::new(Rollups::default());
        let started_at = unix_now();
        let gate = Arc::new(gate::GateStats::new(started_at));
        if config.gate_follows_index {
            gate.follow();
        }

        // The coordinator's lease table. Keys saved in the queue were
        // leased in the last run; they're leased again here, without
        // counting a new harvest.
        // Past every earlier run's epoch and every saved holder's token
        // (`run_epoch`), so no token is issued twice.
        let coordinator = Arc::new(Coordinator::with_rollups(
            epoch,
            LEASE_TTL_SECS,
            funnel.clone(),
            rollups.clone(),
        ));
        let private_sources = remote::private_sources(
            (registered.iter().zip(&plugins))
                .map(|((id, ..), p)| (*id, p.manifest().finds_private)),
        );
        coordinator.books.set_private_sources(private_sources);
        let leases = Arc::new(WorkerLeases::default());
        let mut prior = Vec::new();
        // A saved key held (tombstoned or quarantined) or blocked by the
        // filter's hash floor since it was saved is restored only to end
        // as blocked, as the intake ends one it refuses: never fetched,
        // and its funnel row is terminal (WK-9c).
        let engine = config.filter.current();
        let refuses = |key: &lodestar_metainfo::InfoHash| {
            held.contains(&key.0) || engine.blocked_hash(&[key.0]).is_some()
        };
        let mut refused = std::collections::HashSet::new();
        // A key a remote worker held goes back to it under its own token
        // (X-cluster-reconcile-keys): its reconcile finds the lease held,
        // and the built-in worker doesn't fetch the key too. Before any
        // other restore, so no token of this run can match one restored.
        // The cluster server vets each holder once it's built
        // (`LeaseAuthority::vet_restored`); one that never comes back
        // expires a lease TTL from now.
        let mut held_back = std::collections::HashSet::new();
        for q in queue
            .iter()
            .filter(|q| config.remote_workers && !refuses(&q.info_hash))
        {
            let Some(h) = q.held else { continue };
            let restored = RestoredLease {
                cohort: q.cohort,
                source: q.source,
                sources: 1u64 << q.source.get(),
                strategy: q.strategy,
                discovered_at: if in_funnel(q.cohort) {
                    q.cohort * 3600
                } else {
                    started_at.div_euclid(3600) * 3600
                },
            };
            if coordinator.authority().restore_held(
                WorkerId(h.worker),
                q.info_hash,
                lodestar_cluster::Token(h.token),
                restored,
                started_at,
            ) {
                prior.push((q.info_hash, restored));
                held_back.insert(q.info_hash);
            }
        }
        for q in queue.iter().filter(|q| !held_back.contains(&q.info_hash)) {
            // A refetch has no discovery hour: it was found at this start.
            let discovered_at = if in_funnel(q.cohort) {
                q.cohort * 3600
            } else {
                started_at.div_euclid(3600) * 3600
            };
            let restored = RestoredLease {
                cohort: q.cohort,
                source: q.source,
                sources: 1u64 << q.source.get(),
                strategy: q.strategy,
                discovered_at,
            };
            let token = coordinator.restore(WorkerId::LOCAL, q.info_hash, restored, started_at);
            if refuses(&q.info_hash) {
                coordinator.lost(&q.info_hash, token, Loss::Blocked);
                refused.insert(q.info_hash);
                continue;
            }
            if config.remote_workers {
                prior.push((q.info_hash, restored));
            }
            leases.insert(q.info_hash, token);
        }
        // The saved rows stay until the first save: those of the leases just
        // restored, and those that name a holder whose lease wasn't.
        let not_restored: Vec<_> = queue
            .iter()
            .filter(|q| !held_back.contains(&q.info_hash))
            .filter_map(|q| Some((q.info_hash, lodestar_cluster::Token(q.held?.token))))
            .collect();
        coordinator.authority().follow_saves(&not_restored);
        queue.retain(|q| !refused.contains(&q.info_hash) && !held_back.contains(&q.info_hash));
        let preparer = store.preparer();
        // One parse pool for every untrusted dict this node parses.
        let parses = parse::Parses::main(config.fetch.max_metadata);
        // The torrent-cache plugin's source, while it runs (SRC-13b).
        let cache_source = config.torrent_cache.and_then(|plugin| {
            registered
                .iter()
                .zip(&plugins)
                .find(|((_, state, ..), p)| {
                    p.manifest().id == plugin && *state == SourceState::Enabled
                })
                .map(|((id, ..), _)| *id)
        });
        let cache_preparer = cache_source.map(|_| store.preparer());
        let upload_preparer = store.preparer();

        let (stop_plugins, plugin_shutdown) = Shutdown::new();
        let (stop_intake, intake_shutdown) = Shutdown::new();
        // The fill runs beside everything below (X-healthz-cold-start):
        // `serve` answers `/healthz` once this returns, and the intake
        // waits for the fill before it admits a key. It stops trying again
        // once the intake is told to stop, or the pipeline is dropped.
        if let Some((open, pinned)) = fill.thread {
            let have = Arc::downgrade(&have);
            let gates = FillGates {
                count: config.count_gate.clone(),
                fill: config.fill_gate.clone(),
            };
            let counted = stored_at_start.clone();
            let stop = stop_intake.subscribe();
            tokio::task::spawn_blocking(move || {
                fill_have(
                    &have,
                    pinned,
                    &counted,
                    || Store::open_reader(&open.0, open.1.clone()),
                    count_logged,
                    &gates,
                    || *stop.borrow() || stop.has_changed().is_err(),
                    FILL_RETRY_FIRST,
                );
                let stopped = || *stop.borrow() || stop.has_changed().is_err();
                // Then the pair records nothing uses go, if that's due: its
                // reads are the fill's, so it follows it.
                if !stopped() {
                    check_pairs(&open, &stopped);
                }
            });
        }
        let (stop_pool, pool_shutdown) = Shutdown::new();
        let (emit_tx, emit_rx) = mpsc::channel(config.intake_capacity);
        let (pool_tx, pool_rx) = mpsc::channel(config.intake_capacity);
        let (touch_tx, touch_rx) = mpsc::channel(config.intake_capacity);
        let (retry_tx, retry_rx) = mpsc::channel(config.intake_capacity);
        let (claims_tx, claims_rx) = mpsc::channel(config.intake_capacity);
        let claims_budget = Arc::new(tokio::sync::Semaphore::new(
            unverified::CLAIMS_BUDGET_KIB as usize,
        ));
        // Discoveries with claims come from the emitters on a lane of their
        // own, already charged against the same budget.
        let (charged_tx, charged_rx) = mpsc::channel(config.intake_capacity);
        let lane = lodestar_sources::ClaimsLane {
            tx: charged_tx,
            budget: claims_budget.clone(),
            max_kib: unverified::CLAIMS_BUDGET_KIB,
            weigh: unverified::claims_kib,
        };
        // Small: each entry holds a whole prepared row. Capped by count and
        // by bytes ([`stages::RESULTS_BYTES`]), from the moment a result is
        // prepared until the writer has committed it.
        let (results_tx, results_rx) = stages::byte_queue(stages::RESULTS_BYTES, 64);
        let (queue_tx, queue_rx) = mpsc::channel(1);
        let (finish_tx, finish_rx) = oneshot::channel();

        // Plugins, with peer-request channels for the peer finders.
        let mut finders = Vec::new();
        // CR-HINT-FIRST: the sources whose hint marks the pool trusts.
        let mut hint_sources = Vec::new();
        let mut weights = HashMap::new();
        let mut sources = Vec::new();
        let mut tasks = Vec::new();
        // Each non-direct route's monitor; they end at the plugins'
        // shutdown.
        let mut egress_tasks = Vec::new();
        // Every enabled plugin's client, built at once: a proxy's name may
        // take a few seconds to resolve, or to fail to.
        let mut built = HashMap::new();
        if let Some(factory) = &config.egress {
            let mut set = tokio::task::JoinSet::new();
            for (plugin, (id, state, _, setting)) in plugins.iter().zip(&registered) {
                if *state != SourceState::Enabled {
                    continue;
                }
                let (factory, plugin, setting, id) =
                    (factory.clone(), plugin.clone(), setting.clone(), *id);
                set.spawn(async move { (id, egress::build(&factory, &*plugin, &setting).await) });
            }
            while let Some(done) = set.join_next().await {
                let (id, b) = done.map_err(Error::Join)?;
                built.insert(id, b);
            }
        }
        for (plugin, (id, state, saved, _)) in plugins.into_iter().zip(registered) {
            let m = plugin.manifest();
            let priority = saved
                .or_else(|| config.priorities.get(m.id).copied())
                .unwrap_or(m.default_priority);
            weights.insert(id, priority.weight());
            // Only an enabled source runs (§18.1); the rest are listed,
            // stopped, and a disabled peer finder isn't asked for peers.
            let enabled = state == SourceState::Enabled;
            let emitter = Emitter::new(id, emit_tx.clone()).with_claims(lane.clone());
            let error = Arc::default();
            if !enabled {
                lodestar_log::log_event!(
                    log_events::SOURCE_NOT_STARTED,
                    plugin = m.id,
                    state = log_events::state(state)
                );
                tasks.push(tokio::spawn(async { Ok(()) }));
                sources.push(SourceEntry {
                    id,
                    plugin,
                    emitter,
                    running: Arc::new(AtomicBool::new(false)),
                    enabled,
                    turned_off: AtomicBool::new(false),
                    priority,
                    error,
                    egress: None,
                    stop: None,
                    task: None,
                    probe: None,
                });
                continue;
            }
            // Its own stop, which the pipeline's plugin shutdown also
            // sets, so one plugin can be stopped alone (a purge).
            let (stop, own_shutdown) = Shutdown::new();
            let stop = Arc::new(stop);
            {
                let (stop, mut all) = (Arc::clone(&stop), plugin_shutdown.clone());
                // Ends with the pipeline's plugin shutdown; holds `stop`
                // so the plugin's receiver never sees it dropped early.
                egress_tasks.push(tokio::spawn(async move {
                    all.requested().await;
                    let _ = stop.send(true);
                }));
            }
            let egress = built.remove(&id);
            if let Some(b) = &egress {
                egress_tasks.extend(egress::watch(
                    m.id,
                    Arc::clone(&b.egress),
                    EGRESS_PROBE_EVERY,
                    own_shutdown.clone(),
                ));
            }
            let state: Arc<dyn lodestar_sources::PluginState> = match &plugin_state {
                Some(conn) => Arc::new(lodestar_sources::enrich::StoreState::new(
                    Arc::clone(conn),
                    id,
                )),
                None => Arc::new(lodestar_sources::MemoryState::new()),
            };
            let kit = match &egress {
                Some(b) => lodestar_sources::Kit::for_plugin(
                    &*plugin,
                    state,
                    Arc::clone(&b.egress) as Arc<dyn lodestar_sources::Fetch>,
                    &lodestar_sources::UserLimits::default(),
                ),
                // No egress: every request fails, but the state is kept.
                None => lodestar_sources::Kit {
                    state,
                    ..lodestar_sources::Kit::default()
                },
            }
            .with_parses(parses.clone());
            let probe = kit.probe();
            if trusted_for_hints(m.id) {
                hint_sources.push(id);
            }
            let peer_requests = m.is(Kind::PeerFinder).then(|| {
                let (tx, rx) = mpsc::channel(1024);
                finders.push(tx);
                rx
            });
            let peer_replies = m
                .is(Kind::PeerFinder)
                .then(|| Emitter::replies(id, pool_tx.clone()));
            let ctx = SourceCtx {
                source: id,
                emitter: emitter.clone(),
                peer_requests,
                peer_replies,
                shutdown: own_shutdown,
                kit,
            };
            let p = plugin.clone();
            let running = Arc::new(AtomicBool::new(true));
            let flag = running.clone();
            let last_error = Arc::clone(&error);
            let hold = config.setup_done.clone();
            let companions = config.companions.clone();
            let task = tokio::spawn(async move {
                // A run that panics, or a task aborted, reads as not
                // running too: the stop counts only a running plugin
                // toward an unclean stop. A panic also says why.
                let _not_running = NotRunning {
                    running: Arc::clone(&flag),
                    error: Arc::clone(&last_error),
                    plugin: p.manifest().id,
                };
                // Held until setup (LEGAL-2): a stop while waiting ends
                // the plugin without ever running it.
                if let Some(hold) = hold {
                    let mut stop = ctx.shutdown.clone();
                    tokio::select! {
                        biased;
                        () = stop.requested() => {
                            flag.store(false, Ordering::Relaxed);
                            return Ok(());
                        }
                        () = setup_hold::released(hold) => {}
                    }
                }
                let result =
                    requires::run(p.manifest().id, companions, ctx, &flag, |c| p.run(c)).await;
                // The reason first: a status never reads as stopped with
                // no reason while it has one.
                if let Err(e) = &result {
                    *last_error.lock().expect("source error lock") = Some(e.to_string());
                }
                flag.store(false, Ordering::Relaxed);
                if let Err(e) = &result {
                    lodestar_log::log_event!(
                        log_events::SOURCE_FAILED,
                        plugin = p.manifest().id,
                        error = lodestar_log::Error::new(e)
                    );
                }
                result
            });
            let abort = task.abort_handle();
            tasks.push(task);
            sources.push(SourceEntry {
                id,
                plugin,
                emitter,
                running,
                enabled,
                turned_off: AtomicBool::new(false),
                priority,
                error,
                egress,
                stop: Some(stop),
                task: Some(abort),
                probe: Some(probe),
            });
        }
        drop(emit_tx);
        drop(lane);
        egress::warn_proxy_env(&sources_egress_routes(&sources));

        // Held until setup, the pool starts paused; `Control` lifts it.
        let mut pool_config = config.pool.clone();
        pool_config.paused |= setup_hold::held(config.setup_done.as_ref());
        // X-vpn-bind: so is a pool whose interface is down at start.
        pool_config.paused |= config.vpn.as_ref().is_some_and(|g| !g.state().is_up());
        // The scrape scheduler starts as the pool does.
        let paused = pool_config.paused;
        if pool_config.hint_first {
            pool_config.hint_sources = hint_sources;
        }
        // The pool, the prepare stage and the worker's funnel, built as a
        // remote worker builds them (WK-7), on today's queues.
        let writer_stats = Arc::new(WriterStats::default());
        // Re-verification's own fetches (WK-13b): on this pool's
        // connections, with its fetcher and peer finders.
        let refetch = (config.remote_workers).then(|| (fetcher.clone(), finders.clone()));
        let stages = WorkerStages {
            parses: parses.clone(),
            oversize: Arc::default(),
            worker: WorkerId::LOCAL,
            pool: pool_config,
            fetcher,
            peer_finders: finders,
            weights,
            restore: queue,
            preparer,
            filter: config.filter.clone(),
            reports: coordinator.clone(),
            leases: leases.clone(),
            funnel: funnel.clone(),
            gate: gate.clone(),
            stats: writer_stats.clone(),
            adult,
            queues: Queues::local(),
        }
        .spawn(pool_rx, pool_shutdown, results_tx.clone());
        // Remote workers' results reach the same writer (WK-9).
        let remote = Arc::new(remote::RemoteIntake::new(remote::RemoteParts {
            authority: coordinator.authority().clone(),
            writer: results_tx,
            pool: pool_tx.clone(),
            leases: leases.clone(),
            refusals: Some(remote::Refusals {
                held: held.clone(),
                filter: config.filter.clone(),
            }),
            rollups: rollups.clone(),
            // Above every token restored to its holder (X-cluster-reconcile-
            // keys), so any earlier run's token is late unless held.
            epoch: coordinator.authority().epoch(),
            prior: remote::Prior::new(prior, started_at),
            private_sources,
        }));
        remote.wait_for_fill(&have);
        remote.set_books(coordinator.books.clone());
        let (pool, pool_task, prepare) = (stages.pool, stages.pool_task, stages.prepare);
        if let Some((fetcher, finders)) = refetch {
            let refetch = reverify::PoolRefetch {
                pool: pool.clone(),
                fetcher,
                finders,
                lookup_wait: reverify::LOOKUP_WAIT,
                dial_wait: reverify::DIAL_WAIT,
                peers: reverify::PEERS,
                dialing: Arc::new(tokio::sync::Semaphore::new(reverify::DIALING)),
            };
            remote.set_refetch(Arc::new(refetch), parses.clone());
        }
        // X-latency-searchable: the gate splits its latency by the local
        // pool's admission backlog regime.
        gate.watch_backlog(pool.stats().backlog_timeline.clone());

        let intake_stats = Arc::new(IntakeStats::default());
        let intake_done = Arc::new(AtomicBool::new(false));
        let done = intake_done.clone();
        let intake = intake(
            Intake {
                emitted: emit_rx,
                charged: charged_rx,
                retry: retry_rx,
                have: have.clone(),
                coordinator: coordinator.clone(),
                leases: leases.clone(),
                to_pool: pool_tx.clone(),
                remote: remote.clone(),
                touches: touch_tx,
                claims: claims_tx,
                claims_budget,
                rollups: rollups.clone(),
                stats: intake_stats.clone(),
                filter: config.filter.clone(),
                held: held.clone(),
                enrichers,
            },
            intake_shutdown,
        );
        let intake = tokio::spawn(async move {
            intake.await;
            done.store(true, Ordering::Release);
        });

        // The verify feeder (X-import-verify-refetch), on its own
        // connection, through the first enabled peer finder. A store that
        // can't be reopened (in memory) runs none.
        let verify_stats = Arc::new(verify_feed::VerifyStats::default());
        let (opened_tx, opened_rx) = verify_feed::opened();
        let (sightings, verify_feed) = match (refetch_finder, verify_reopen) {
            (Some(finder), Some((path, store_config))) => {
                let opened = tokio::task::spawn_blocking(move || Store::open(path, store_config))
                    .await
                    .map_err(Error::Join)?;
                match opened {
                    Ok(feed_store) => {
                        let (tx, rx) = verify_feed::sightings(verify_stats.clone());
                        let task = tokio::spawn(verify_feed::run(verify_feed::Feed {
                            store: feed_store,
                            coordinator: coordinator.clone(),
                            leases: leases.clone(),
                            to_pool: pool_tx.clone(),
                            finder,
                            held: held.clone(),
                            filter: config.filter.clone(),
                            opened: opened_rx,
                            sightings: rx,
                            stats: verify_stats.clone(),
                            window: verify_feed::window(&config.pool),
                            tick: config.verify_tick,
                            rest_secs: verify_feed::REST_SECS,
                            now: unix_now,
                        }));
                        (Some(tx), Some(task))
                    }
                    // The writer's own connection opened a moment ago; one
                    // that fails here leaves the imports as they are, and the
                    // next start tries again.
                    Err(_) => (None, None),
                }
            }
            _ => (None, None),
        };

        // The built-in worker's heartbeat, and the authority's expiry tick
        // (the built-in worker's own leases never expire).
        let heartbeat = {
            let (coordinator, remote) = (coordinator.clone(), remote.clone());
            tokio::spawn(async move {
                loop {
                    let now = unix_now();
                    coordinator.heartbeat(WorkerId::LOCAL, now);
                    // Remote workers' expired leases wait in the authority
                    // for the cluster server to grant them again, or go to
                    // the built-in worker while no server runs (WK-9b).
                    coordinator.expire(now);
                    remote.hand_parked(now);
                    tokio::time::sleep(HEARTBEAT_EVERY).await;
                }
            })
        };

        let saver = {
            let (pool, remote) = (pool.clone(), remote.clone());
            let (queue_tx, authority) = (queue_tx.clone(), coordinator.authority().clone());
            let every = config.save_queue_every;
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(every).await;
                    // Remote and waiting leases are saved with the pool's
                    // own (§19.3), so they survive a restart. Taken first:
                    // a key the heartbeat hands to the pool in between is
                    // then in both, and saved once (the first row wins),
                    // never in neither.
                    let rows = remote.begin_save();
                    let (saved, writer) = save_queue(rows, &pool, &queue_tx).await;
                    authority.end_save(saved);
                    if !writer {
                        break;
                    }
                }
            })
        };

        // Between saves: a saved row that names a lease that has ended is
        // updated before its key goes to another remote worker (§19.8,
        // `LeaseAuthority::follow_saves`). Only that key waits for the write.
        let ender = {
            let authority = coordinator.authority().clone();
            tokio::spawn(async move {
                loop {
                    let ended = authority.take_ended(ENDED_ROWS);
                    if ended.is_empty() {
                        authority.rows_to_update().await;
                        // What else ends meanwhile goes in the same write:
                        // each one is synced to the disk.
                        tokio::time::sleep(ENDED_GATHER).await;
                        continue;
                    }
                    let keys = ended.iter().map(|(k, _)| *k).collect();
                    let (done, updated) = oneshot::channel();
                    let sent = queue_tx
                        .send(writer::QueueWrite::Ended { keys, done })
                        .await;
                    let ok = sent.is_ok() && updated.await.unwrap_or(false);
                    authority.ended_saved(&ended, ok);
                    if sent.is_err() {
                        break;
                    }
                    if !ok {
                        // The store failed (logged by the writer).
                        tokio::time::sleep(HEARTBEAT_EVERY).await;
                    } else if ended.len() < ENDED_ROWS {
                        tokio::time::sleep(ENDED_GATHER).await;
                    }
                }
            })
        };

        // The scrape scheduler: its trackers registered while we still
        // hold the writer's store, and a read-only connection of its own.
        let (swarm_tx, swarm_rx) = mpsc::channel(16);
        let mut store = store;
        let (health, health_task) = match config.health.clone() {
            Some(h) => {
                let urls = h.trackers.clone();
                let (back, trackers) = tokio::task::spawn_blocking(move || {
                    let r = health::register_trackers(&mut store, &urls);
                    (store, r)
                })
                .await
                .map_err(Error::Join)?;
                store = back;
                let trackers = trackers?;
                let (db, cfg) = (h.db.clone(), h.store.clone());
                let reader = tokio::task::spawn_blocking(move || Store::open_reader(db, cfg))
                    .await
                    .map_err(Error::Join)??;
                let (stop, shutdown) = Shutdown::new();
                let (handle, task) = health::spawn(health::Setup {
                    cfg: h.config,
                    reader,
                    trackers,
                    dht: h.dht.unwrap_or_default(),
                    out: swarm_tx,
                    rollups: rollups.clone(),
                    shutdown,
                    paused,
                });
                (Some(handle), Some((stop, task)))
            }
            None => {
                drop(swarm_tx);
                (None, None)
            }
        };

        // Torrent-cache files: judged off the writer, then committed by it
        // through its lease-free entry (SRC-13b).
        let (cache_tx, cache_rx) = mpsc::channel(16);
        let torrent_cache = cache_source.zip(cache_preparer).map(|(source, preparer)| {
            let (feed, fetched) = torrent_cache::feed();
            let task = tokio::spawn(torrent_cache::judge_task(
                fetched,
                cache_tx.clone(),
                preparer,
                parses.clone(),
                config.filter.clone(),
                config.sealer.clone(),
                source,
                writer_stats.clone(),
            ));
            (feed, task)
        });
        // Uploads (UP-0): judged off the writer like a cache's files, then
        // committed through the same lease-free entry.
        let uploads = {
            let (handle, uploads) = local_torrent::channel();
            let task = tokio::spawn(local_torrent::task(
                uploads,
                cache_tx.clone(),
                upload_preparer,
                parses.clone(),
                config.filter.clone(),
                config.sealer.clone(),
                upload_source,
            ));
            (handle, task)
        };
        drop(cache_tx);
        let lease_stats = coordinator.stats.clone();
        let authority = coordinator.authority().clone();
        let rollups_handle = rollups.clone();
        let writer = writer::Writer {
            queue_failed: None,
            sightings: sightings.clone(),
            store: Some(store),
            adult,
            flood,
            enrichers,
            enricher_consent,
            backfill_after: 0,
            backfill_skipped: Default::default(),
            backfill_done: false,
            backfill_backoff: Default::default(),
            reenrich: config.reenrich.clone(),
            cfg: writer::WriterConfig {
                flush_every: config.flush_every,
                batch_max: config.batch_max,
                batch_wait: config.batch_wait,
                backfill_until,
                quarantine_secs: config.quarantine.as_secs() as i64,
                hits_secs: config.filter_hits.as_secs() as i64,
                rejudge_yield: config.rejudge_yield.clone(),
            },
            have: have.clone(),
            funnel,
            rollups,
            owed: Default::default(),
            flushed: None,
            filter: config.filter.clone(),
            sealer: config.sealer.clone(),
            parses: parses.clone(),
            held: held.clone(),
            last_purge: 0,
            coordinator,
            stats: writer_stats.clone(),
            gate: gate.clone(),
            hot: config.hot.clone(),
            health: health.clone(),
            candidates: Default::default(),
            core_rejudge: Default::default(),
            list_pending: Default::default(),
            change_scan: crate::change_scan::ChangeScan::new(),
            hold_retry: Default::default(),
            retained: None,
            ingest_backoff: Default::default(),
            upkeep: Default::default(),
            stopping: false,
            sweep: Default::default(),
            gate_claims: Default::default(),
            key_scan: Default::default(),
            claim_fill: Default::default(),
            verify: unverified::Verify {
                on: config.verify_unverified,
                ..Default::default()
            },
            #[cfg(test)]
            between: None,
            #[cfg(test)]
            before_leases: None,
            #[cfg(test)]
            marked: None,
            #[cfg(test)]
            crash_before_adult: false,
            #[cfg(test)]
            fail_writes: None,
        };
        drop(pool_tx);
        let (stop_writer, writer_stop) = Shutdown::new();
        let writer = tokio::spawn(writer.run(writer::WriterIo {
            results: results_rx,
            touches: touch_rx,
            queues: queue_rx,
            retry: retry_tx,
            finish: finish_rx,
            swarm: swarm_rx,
            claims: claims_rx,
            cache: cache_rx,
            stop: writer_stop,
        }));

        let stages = Arc::new(Stages {
            tasks: [
                ("intake", intake.abort_handle()),
                ("pool", pool_task.abort_handle()),
                ("prepare", prepare.abort_handle()),
                ("writer", writer.abort_handle()),
            ],
            intake_done,
            stopping: AtomicBool::new(false),
        });
        let stage_watch = StageWatch(tokio::spawn(watch_stages(stages.clone())));

        Ok(Pipeline {
            _stage_watch: stage_watch,
            monitor: Monitor {
                stages,
                pool,
                intake: intake_stats,
                writer: writer_stats,
                leases: lease_stats,
                authority,
                remote,
                have,
                sources: Arc::new(sources),
                stored_at_start,
                started_at,
                health,
                hot: config.hot.clone(),
                rollups: rollups_handle,
                gate,
                setup_done: config.setup_done.clone(),
                vpn: config.vpn.clone(),
                companions: config.companions.clone(),
                reenrich: config.reenrich.clone(),
                stop_timeout: config.plugin_stop_timeout,
                verify: verify_stats,
                verify_opened: verify_feed.is_some().then_some(opened_tx),
            },
            tasks,
            egress_tasks,
            stop_plugins,
            stop_intake,
            stop_pool,
            stop_writer,
            intake,
            pool_task,
            prepare,
            heartbeat,
            verify_feed,
            saver,
            ender,
            finish: finish_tx,
            writer,
            health: health_task,
            torrent_cache,
            uploads,
            adult,
            parses,
        })
    }

    /// Where the host hands the torrent-cache plugin's verified files
    /// (SRC-13b): `None` unless [`PipelineConfig::torrent_cache`] names a
    /// plugin that's registered and enabled at this start.
    pub fn torrent_cache_feed(&self) -> Option<torrent_cache::Feed> {
        self.torrent_cache.as_ref().map(|(feed, _)| feed.clone())
    }

    /// Where the host hands uploaded `.torrent` files (UP-0,
    /// [`local_torrent`]).
    pub fn uploads(&self) -> local_torrent::Uploads {
        self.uploads.0.clone()
    }

    pub fn monitor(&self) -> Monitor {
        self.monitor.clone()
    }

    /// How this node parses the dicts it fetches: its limits and its
    /// parse pool, shared by every stage that parses one.
    pub fn parses(&self) -> &parse::Parses {
        &self.parses
    }

    /// The registered sources whose every find is classified adult
    /// (X-source-adult), for the other places that classify a stored
    /// torrent: the API's corrections.
    pub fn adult_sources(&self) -> source_adult::AdultSources {
        self.adult
    }

    pub fn pool(&self) -> &PoolHandle {
        self.monitor.pool()
    }

    pub fn pool_stats(&self) -> &PoolStats {
        self.monitor.pool_stats()
    }

    pub fn intake_stats(&self) -> &IntakeStats {
        self.monitor.intake_stats()
    }

    pub fn writer_stats(&self) -> &WriterStats {
        self.monitor.writer_stats()
    }

    pub fn have(&self) -> &Have {
        self.monitor.have()
    }

    pub fn sources(&self) -> Vec<SourceStatus> {
        self.monitor.sources()
    }

    /// Stops the stages in order (plugins, intake, pool, prepare, writer), saving
    /// the DHT state and the fetch queue, and returns the store. The stop
    /// event is written last, and only when every save worked; when one
    /// failed it returns the store all the same, the failures logged, and
    /// the next start runs the repair.
    pub async fn shutdown(self) -> Result<Store, Error> {
        let Stopped {
            mut store,
            failed,
            queued,
        } = self.stop().await?;
        if !failed.is_empty() {
            return Ok(store);
        }
        tokio::task::spawn_blocking(move || {
            if let Err(e) = record_stop(&mut store, queued) {
                lodestar_log::log_event!(
                    log_events::STORE_WRITE_FAILED,
                    error = log_events::store_error(&e)
                );
            }
            store
        })
        .await
        .map_err(Error::Join)
    }

    /// Stops like [`Pipeline::shutdown`], but leaves the stop event to the
    /// caller, which writes it ([`record_stop`]) last, once its own saves
    /// have worked too, and only if nothing in [`Stopped::failed`] failed:
    /// a stop with a failed save is then unclean, and the next start runs
    /// the repair (X-stop-clean-on-save-fail).
    pub async fn stop(self) -> Result<Stopped, Error> {
        let wait = self.monitor.stop_timeout;
        self.stop_waiting(wait, false).await
    }

    /// Stops like [`Pipeline::stop`], but the plugins and egress monitors
    /// share one deadline, `wait` after they're all told to stop (never
    /// longer than [`PipelineConfig::plugin_stop_timeout`]); whatever is
    /// still running then is aborted. For a stop that Windows ends a few
    /// seconds after it begins (X-crfix-platform): plugins that ignore the
    /// stop can't use up the time the queue's and the writer's saves need,
    /// however many there are. An aborted plugin counts as for any stop
    /// that timed out ([`SourcePlugin::saved_at_stop`]).
    pub async fn stop_within(self, wait: Duration) -> Result<Stopped, Error> {
        self.stop_waiting(wait, true).await
    }

    /// The stop: each plugin and egress monitor gets `wait` of its own, or,
    /// `shared`, all of them one deadline `wait` from when they're told.
    async fn stop_waiting(mut self, wait: Duration, shared: bool) -> Result<Stopped, Error> {
        self.monitor.stages.stopping.store(true, Ordering::Release);
        let mut failed = Vec::new();
        // The writer first: a batch it holds back while the store fails
        // gets one last try, and it reads again, so nothing upstream stays
        // blocked on a full channel (the scheduler's rounds included).
        let _ = self.stop_writer.send(true);
        // The scheduler first: its last rounds reach the writer, which
        // commits them on its way out.
        if let Some((stop, task)) = self.health {
            let _ = stop.send(true);
            task.await.map_err(Error::Join)?;
        }
        // A plugin that wasn't running when the stop was sent (one whose
        // run ended with an error hours ago, one a purge stopped, one
        // waiting for a companion it requires) has nothing left to save
        // at the stop: only one that was running counts toward an
        // unclean stop.
        let running: Vec<bool> = (self.monitor.sources.iter())
            .map(|s| s.running.load(Ordering::Relaxed))
            .collect();
        let _ = self.stop_plugins.send(true);
        // The cluster port stopped first; the writer's input closes once
        // the prepare stage's does.
        self.monitor.remote.close();
        // And the heartbeat, which hands parked keys to the pool, stops
        // here (the built-in worker's leases never expire): every key is
        // then in the pool's queue or in the remote rows below, once.
        self.heartbeat.abort();
        let _ = (&mut self.heartbeat).await;
        // The verify feeder too: it puts keys in the pool.
        if let Some(feed) = self.verify_feed.as_mut() {
            feed.abort();
            let _ = feed.await;
        }
        let stop_timeout = wait.min(self.monitor.stop_timeout);
        let deadline = shared.then(|| tokio::time::Instant::now() + stop_timeout);
        // The shared deadline, or each task's own from when it's waited
        // for. A finished task is still seen once the deadline has passed:
        // `timeout_at` polls it before checking the time.
        let until = || deadline.unwrap_or_else(|| tokio::time::Instant::now() + stop_timeout);
        let sources = self.monitor.sources.iter().zip(self.tasks).zip(running);
        for ((s, mut task), was_running) in sources {
            let id = s.plugin.manifest().id;
            // A plugin that ignores shutdown mustn't hold up the rest.
            // A plugin that didn't stop cleanly may not have saved its
            // state (the DHT's, for one).
            match tokio::time::timeout_at(until(), &mut task).await {
                Ok(Ok(Err(e))) => {
                    if was_running {
                        failed.push(id);
                    }
                    lodestar_log::log_event!(
                        log_events::SOURCE_STOP_FAILED,
                        plugin = id,
                        error = lodestar_log::Error::new(&e)
                    );
                }
                Ok(Ok(Ok(()))) => {}
                // A panic, logged once, when it happened (`NotRunning`); a
                // purge's abort isn't a failure worth a line.
                Ok(Err(_)) => {
                    if was_running {
                        failed.push(id);
                    }
                }
                // Aborted. A plugin whose saves at the stop have all
                // landed loses nothing to the abort, so the stop stays
                // clean; one still saving (the DHT's state, say) may lose
                // it, so it doesn't. Read while the task may still run:
                // the DHT's only turns `true` once a stop is under way, so
                // reading early can only count a saved stop as unclean.
                Err(_) => {
                    let saved = s.plugin.saved_at_stop();
                    if !saved {
                        failed.push(id);
                    }
                    lodestar_log::log_event!(
                        log_events::SOURCE_STOP_TIMEOUT,
                        plugin = id,
                        saved = saved
                    );
                    task.abort();
                }
            }
        }
        // The plugins have stopped: nothing more comes from a cache. What
        // it handed over and wasn't judged is looked up again next round.
        if let Some((_, task)) = self.torrent_cache {
            task.abort();
        }
        // Nor from an upload: one not yet judged answers `Closed`.
        self.uploads.1.abort();
        // The egress monitors end at the same signal.
        for mut task in self.egress_tasks {
            if tokio::time::timeout_at(until(), &mut task).await.is_err() {
                task.abort();
            }
        }
        let _ = self.stop_intake.send(true);
        self.intake.await.map_err(Error::Join)?;
        let _ = self.stop_pool.send(true);
        let mut queue = self.pool_task.await.map_err(Error::Join)?;
        // Before the writer's last save. The heartbeat (which hands parked
        // keys to the pool) stopped above, and the intake let go of the
        // pool, so a key is either in the pool's queue or here, once.
        queue.extend(self.monitor.remote.begin_save());
        // Prepare finishes what the pool fetched, then closes the writer's
        // input.
        self.prepare.await.map_err(Error::Join)?;
        self.saver.abort();
        self.ender.abort();
        let _ = self.finish.send(queue);
        let mut stopped = self.writer.await.map_err(Error::Join)?;
        failed.append(&mut stopped.failed);
        stopped.failed = failed;
        Ok(stopped)
    }
}

/// Clears a plugin's running flag when its task ends, however it ends
/// (a panic or an abort included). A panic also sets the source's error
/// to [`STOPPED_UNEXPECTEDLY`], so its status says why it isn't running,
/// and is logged here, once (`pipeline.source_failed`, kind `panic`).
/// An abort (a purge, or a stop that timed out) isn't an error.
struct NotRunning {
    running: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
    plugin: &'static str,
}

impl Drop for NotRunning {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.running.store(false, Ordering::Relaxed);
            return;
        }
        // Nothing here may panic again: that would abort the process. A
        // lock the panic poisoned still holds a usable slot. The reason
        // first, as for an error.
        let mut error = self
            .error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *error = Some(STOPPED_UNEXPECTEDLY.to_owned());
        drop(error);
        self.running.store(false, Ordering::Relaxed);
        lodestar_log::log_event!(
            log_events::SOURCE_FAILED,
            plugin = self.plugin,
            error = lodestar_log::Error::kind("panic")
        );
    }
}

/// Records a clean stop (blocking): the stop event, which the next start
/// reads ([`Store::stopped_uncleanly`]). The last write of a stop, made
/// only once every save before it has worked; a store whose newest
/// start/stop event is a start ran no repair-free stop. A stop event an
/// older build's writer wrote reads the same.
pub fn record_stop(store: &mut Store, queued: usize) -> Result<(), lodestar_store::Error> {
    store
        .write(&WriteBatch {
            events: &[Event {
                at: unix_now(),
                kind: event::STOP,
                detail: format!("{queued} keys queued"),
            }],
            ..WriteBatch::default()
        })
        .map(drop)
}

/// One periodic save: `rows` (remote and waiting leases) and the pool's own
/// queue. Whether it was saved, and whether the writer still runs. Without
/// the pool, which ended in a panic, there's nothing to say about its keys:
/// the saved rows stay as they are, since a save of the rest could remove
/// them.
async fn save_queue(
    mut rows: Vec<QueuedKey>,
    pool: &PoolHandle,
    queue_tx: &mpsc::Sender<writer::QueueWrite>,
) -> (bool, bool) {
    let Some(queued) = pool.snapshot().await else {
        return (false, !queue_tx.is_closed());
    };
    rows.extend(queued);
    let (done, saved) = oneshot::channel();
    let sent = queue_tx.send(writer::QueueWrite::Save { rows, done }).await;
    (sent.is_ok() && saved.await.unwrap_or(false), sent.is_ok())
}

/// A refetch saved in the fetch queue: strategy code 200 under
/// `REFETCH_COHORT`, or from a peer finder (queues saved before the cohort).
fn saved_refetch(q: &QueuedKey, finders: &std::collections::HashSet<SourceId>) -> bool {
    q.strategy == strategy::REFETCH && (q.cohort == REFETCH_COHORT || finders.contains(&q.source))
}

/// The plugins that run and connect directly, for the proxy warning.
fn sources_egress_routes(sources: &[SourceEntry]) -> Vec<&'static str> {
    sources
        .iter()
        .filter(|s| {
            s.egress
                .as_ref()
                .is_some_and(|b| b.route == Some(lodestar_sources::Egress::Direct))
        })
        .map(|s| s.plugin.manifest().id)
        .collect()
}

/// What [`prepare`] needs of a plugin's manifest.
struct Registering {
    manifest: lodestar_sources::Manifest,
    /// Its declared credentials (`Policy::credentials`), which an Account
    /// source's condition is judged against ([`consent::need_with`]).
    ///
    /// [`consent::need_with`]: lodestar_sources::consent::need_with
    credentials: &'static [lodestar_sources::consent::CredentialSpec],
    peer_finder: bool,
}

/// How a plugin seen for the first time is registered: only a plugin on
/// by default (the Mainline DHT, §18.1) whose class needs nothing more
/// than a toggle starts enabled; the rest wait for the user, and their
/// consent (§18.7).
fn first_state(r: &Registering) -> SourceState {
    let m = &r.manifest;
    if m.enabled_by_default
        && lodestar_sources::consent::need_with(m, r.credentials, None, &[]).is_none()
    {
        SourceState::Enabled
    } else {
        SourceState::Disabled
    }
}

/// Registers the plugins, loads the queue, builds the have-filter and
/// records the start (blocking).
#[allow(clippy::type_complexity)]
fn prepare(
    mut store: Store,
    manifests: &[Registering],
    backfill: i64,
) -> Result<
    (
        Store,
        Vec<(
            SourceId,
            SourceState,
            Option<Priority>,
            control::SavedEgress,
        )>,
        Vec<QueuedKey>,
        (Have, Fill),
        i64,
        StoreFilter,
        Option<SourceId>,
        u32,
    ),
    Error,
> {
    let now = unix_now();
    // One write per plugin: a new one is registered in its first state,
    // so a crash can't leave a consent-gated plugin enabled.
    let ids = manifests
        .iter()
        .map(|r| {
            let m = &r.manifest;
            store.register_source_as(m.id, m.version, first_state(r), now)
        })
        .collect::<Result<Vec<_>, _>>()?;
    // Every start checks each enabled source's class condition again
    // (§18.7, §18.9): one whose consent text or endpoints changed since
    // it was acknowledged, whose credentials are gone, or that was
    // enabled some other way, is switched off before it can run.
    control::switch_off_unapproved(
        &mut store,
        manifests
            .iter()
            .map(|r| (&r.manifest, r.credentials))
            .zip(&ids),
    )?;
    let states: HashMap<SourceId, SourceState> = store
        .sources()?
        .into_iter()
        .map(|r| (r.id, r.state))
        .collect();
    let state = |id: &SourceId| state_of(&states, id);
    let first_run = match store.setting_i64(FIRST_RUN_SETTING)? {
        Some(t) => t,
        None => {
            store.set_setting_i64(FIRST_RUN_SETTING, now)?;
            now
        }
    };
    let finders: std::collections::HashSet<SourceId> = manifests
        .iter()
        .zip(&ids)
        .filter(|(m, _)| m.peer_finder)
        .map(|(_, id)| *id)
        .collect();
    let (queue, epoch) = start_queue(&mut store, &finders, &states, now)?;
    // Every start: whatever is stored under a held hash (the floor, a
    // tombstone, quarantine) is deleted before anything is queued from the
    // store, and before the API serves anything (it starts after the
    // pipeline).
    store.sweep_held_stored()?;
    // And every torrent stored above `filter.lists.through` (one this
    // build's writes didn't store) is put aside until today's filter
    // judges it, before the API serves anything.
    store.put_aside_unjudged()?;
    // Imports whose metadata isn't verified (a partial file list among
    // them) get their info dicts fetched by the verify feeder, if there's a
    // peer finder to find them peers (X-import-verify-refetch). Public ones
    // only: the store's wanted predicate never gives a key with a
    // `flags::PRIVACY` bit (§18.7, BEP 27), so `private_source: false` is
    // true of every key it queues.
    let refetch_finder = manifests
        .iter()
        .zip(&ids)
        .find(|(m, id)| m.peer_finder && state(id) == SourceState::Enabled)
        .map(|(_, id)| *id);
    // The have-filter is filled off the start (X-healthz-cold-start), and
    // the torrents are counted there too (X-healthz-count-async), both in
    // a read snapshot pinned here: after the held sweep, before the writer
    // exists, so the count plus what the writer stores from now on is
    // exact. The filter is sized once the count is in. A store that can't
    // be reopened (in memory, in tests), or whose snapshot can't be
    // pinned, is counted here, as before; only the former is filled here.
    let have = match store.reopen_args() {
        Some(open) => match pin_snapshot(&open) {
            Ok(pinned) => (
                Have::unsized_filling(),
                Fill {
                    counted: None,
                    thread: Some((open, Some(pinned))),
                },
            ),
            Err(e) => {
                lodestar_log::log_event!(
                    log_events::HAVE_FILL_FAILED,
                    stage = "pin",
                    error = log_events::store_error(&e),
                    attempts = 0u64
                );
                let stored = count_logged(&store)?;
                (
                    Have::filling(have::capacity_for(stored)),
                    Fill {
                        counted: Some(stored),
                        thread: Some((open, None)),
                    },
                )
            }
        },
        None => {
            let stored = count_logged(&store)?;
            let have = Have::new(have::capacity_for(stored));
            store.for_each_swarm_hash(|h| have.insert(&h))?;
            (
                have,
                Fill {
                    counted: Some(stored),
                    thread: None,
                },
            )
        }
    };
    store.write(&WriteBatch {
        events: &[Event {
            at: now,
            kind: event::START,
            detail: format!("v{}", env!("CARGO_PKG_VERSION")),
        }],
        ..WriteBatch::default()
    })?;
    // RP-0: pack versions are seeded once, before the filter is first read.
    let packs = lodestar_filter::packs::manifest::Manifest::builtin();
    lodestar_filter::packs::upgrade::ensure_seeded(&mut store, &packs, now)?;
    let mut filter = StoreFilter::read(&store)?;
    // A hash paired with a held one is refused as the held one is
    // (the pair records): intake never fetches it.
    filter.state.held.extend(
        store
            .held_partners()?
            .into_iter()
            .map(|h| (h, lodestar_store::Held::Tombstone)),
    );
    let mut sources = Vec::with_capacity(ids.len());
    for (m, id) in manifests.iter().zip(&ids) {
        sources.push((
            *id,
            state(id),
            control::saved_priority(&store, m.manifest.id)?,
            control::saved_settings(&store, m.manifest.id, true)?.egress,
        ));
    }
    Ok((
        store,
        sources,
        queue,
        have,
        first_run + backfill,
        filter,
        refetch_finder,
        epoch,
    ))
}

/// How the have-filter is filled and the torrents counted after
/// [`prepare`].
struct Fill {
    /// The count, when `prepare` took it: an in-memory store (filled
    /// there too), or one whose snapshot couldn't be pinned.
    counted: Option<u64>,
    /// For the fill thread: the store to reopen and, when the count is
    /// still to take, the reader whose read transaction began before the
    /// writer started ([`pin_snapshot`]), so counting in it is exact.
    /// `None` when `prepare` filled the filter.
    thread: Option<((PathBuf, StoreConfig), Option<Store>)>,
}

/// Opens a reader on the store and begins a read transaction on it, with
/// a read so the snapshot is taken now rather than at its first query.
/// Until the transaction ends (the reader is dropped), a WAL checkpoint
/// can't pass it, so the fill keeps it only for the count and the scan.
fn pin_snapshot(open: &(PathBuf, StoreConfig)) -> Result<Store, lodestar_store::Error> {
    let reader = Store::open_reader(&open.0, open.1.clone())?;
    let conn = reader.connection();
    conn.execute_batch("BEGIN DEFERRED")?;
    conn.query_row("SELECT EXISTS(SELECT 1 FROM torrents)", [], |_| Ok(()))?;
    Ok(reader)
}

/// Counts the stored torrents and logs `pipeline.torrents_counted`.
fn count_logged(store: &Store) -> Result<u64, lodestar_store::Error> {
    let began = std::time::Instant::now();
    let stored = store.count()?;
    lodestar_log::log_event!(
        log_events::TORRENTS_COUNTED,
        stored = stored,
        ms = began.elapsed().as_millis() as u64
    );
    Ok(stored)
}

/// Goes over the store's pair records when that's due
/// ([`Store::sweep_pairs`]), on a connection of its own (blocking).
fn check_pairs(open: &(PathBuf, StoreConfig), stopped: &dyn Fn() -> bool) {
    use lodestar_store::pair_use::PairSweep;
    let began = std::time::Instant::now();
    let swept = Store::open(&open.0, open.1.clone()).and_then(|mut s| s.sweep_pairs(stopped));
    let (outcome, rows) = match swept {
        Ok(PairSweep::NotDue) => return,
        Ok(PairSweep::Done(rows)) => ("done", rows),
        Ok(PairSweep::Stopped) => ("stopped", 0),
        Ok(PairSweep::Unreadable) | Err(_) => ("unreadable", 0),
    };
    lodestar_log::log_event!(
        log_events::PAIR_RECORDS_CHECKED,
        outcome = outcome,
        dropped = rows / 2,
        ms = began.elapsed().as_millis() as u64
    );
}

/// The first wait before a failed fill is tried again; it doubles.
const FILL_RETRY_FIRST: Duration = Duration::from_secs(1);
/// The longest wait between two tries of a fill whose store read failed.
const FILL_RETRY_MAX: Duration = Duration::from_secs(60);
/// How often a fill waiting to try again checks that the pipeline is up.
const FILL_RETRY_CHECK: Duration = Duration::from_secs(1);

/// The fill's test gates ([`PipelineConfig::count_gate`] and
/// [`PipelineConfig::fill_gate`]).
#[derive(Default)]
struct FillGates {
    count: Option<FillGate>,
    fill: Option<FillGate>,
}

/// Counts the stored torrents and fills a [`Have::filling`] filter from
/// the store (blocking), then marks it filled.
///
/// **The count** (X-healthz-count-async) is taken first, in `pinned`'s
/// snapshot, which began before the writer started: published to
/// `counted` as soon as it's in, since it's final then. A failed count
/// (or one whose snapshot SQLite has ended) isn't tried again: no later
/// snapshot can be squared with what the writer has stored since, and
/// retrying in the held one would hold the WAL and crawling behind it. So
/// the count is left unset for the run, the snapshot is let go, and the
/// filter is sized from [`Store::torrent_bound`] instead. `counted`
/// already set (the count was taken in `prepare`) skips it. `count` is
/// [`count_logged`]; tests fail it.
///
/// **The fill** is one statement, so one read snapshot: `pinned`'s while
/// it holds, else a reader from `open`. A hash committed after it began
/// is missing from it, but the writer inserts every hash it commits, so
/// none is lost. An unsized filter is first [`Have::size`]d with an empty
/// filter of the count's size; the scan then fills it in place. The snapshot
/// is let go (`pinned` dropped, ending its transaction) as soon as the
/// scan ends, the scan fails, or the fill stops, so it never holds the WAL
/// past the fill.
///
/// A failed try is tried again, after `first_wait` and then twice as long
/// each time up to a minute, until `stopped` says the pipeline is stopping
/// or the filter is gone; the filter is never marked filled until a scan
/// has finished. Returns the tries made.
// Each argument is a seam a unit test replaces (the store, the count, the
// gates, the stop, the wait); bundling them would only hide that.
#[allow(clippy::too_many_arguments)]
fn fill_have(
    have: &std::sync::Weak<Have>,
    mut pinned: Option<Store>,
    counted: &std::sync::OnceLock<u64>,
    open: impl Fn() -> Result<Store, lodestar_store::Error>,
    count: impl Fn(&Store) -> Result<u64, lodestar_store::Error>,
    gates: &FillGates,
    stopped: impl Fn() -> bool,
    first_wait: Duration,
) -> u64 {
    let mut wait = first_wait;
    let mut attempts = 0;
    loop {
        // Gone when the pipeline has stopped: nothing reads it any more.
        // Returning drops `pinned`, which ends its transaction.
        let Some(filter) = have.upgrade() else {
            return attempts;
        };
        if stopped() {
            return attempts;
        }
        attempts += 1;
        match fill_once(
            &filter,
            &mut pinned,
            counted,
            &open,
            &count,
            gates,
            &stopped,
        ) {
            Ok(true) => {
                if let Some(gate) = &gates.fill {
                    gate.wait();
                }
                filter.mark_filled();
                return attempts;
            }
            // Stopped after the count: the snapshot is already let go.
            Ok(false) => return attempts,
            Err(e) => lodestar_log::log_event!(
                log_events::HAVE_FILL_FAILED,
                stage = "scan",
                error = log_events::store_error(&e),
                attempts = attempts
            ),
        }
        drop(filter);
        // In short steps, so a stopped pipeline doesn't wait it out.
        let until = std::time::Instant::now() + wait;
        while let Some(left) = until.checked_duration_since(std::time::Instant::now()) {
            if have.strong_count() == 0 || stopped() {
                return attempts;
            }
            std::thread::sleep(left.min(FILL_RETRY_CHECK));
        }
        wait = (wait * 2).min(FILL_RETRY_MAX);
    }
}

/// One try of [`fill_have`]: the count if it's still to take, then the
/// scan. Leaves `pinned` set only while its snapshot can still count.
fn fill_once(
    filter: &Have,
    pinned: &mut Option<Store>,
    counted: &std::sync::OnceLock<u64>,
    open: &impl Fn() -> Result<Store, lodestar_store::Error>,
    count: &impl Fn(&Store) -> Result<u64, lodestar_store::Error>,
    gates: &FillGates,
    stopped: &impl Fn() -> bool,
) -> Result<bool, lodestar_store::Error> {
    if counted.get().is_none()
        && let Some(snapshot) = pinned.as_ref()
    {
        if let Some(gate) = &gates.count {
            gate.wait();
        }
        // Only inside the snapshot pinned before the writer started: a
        // count outside it (the transaction ended under it) could hold
        // torrents the writer has counted too.
        let result = if snapshot.connection().is_autocommit() {
            Err(lodestar_store::Error::Corrupt("the start's snapshot ended"))
        } else {
            count(snapshot)
        };
        match result {
            Ok(n) => {
                let _ = counted.set(n);
            }
            Err(e) => {
                // Never tried again and never gating the fill: a count
                // that keeps failing would hold the snapshot, and with it
                // the WAL and crawling, for the run. The count stays
                // unknown; the snapshot is let go and the scan goes on
                // from a reader of its own, sized from the id bound.
                lodestar_log::log_event!(
                    log_events::HAVE_FILL_FAILED,
                    stage = "count",
                    error = log_events::store_error(&e),
                    attempts = 0u64
                );
                *pinned = None;
            }
        }
        // A stop during the count (seconds on a large store) doesn't go
        // on into the scan with the WAL still pinned: the writer's
        // stop-time checkpoint would wait out its busy timeout behind it.
        if stopped() {
            *pinned = None;
            return Ok(false);
        }
    }
    // The pinned snapshot if it's still held, else a reader of its own.
    // Either way it's let go when this returns.
    let reader = match pinned.take() {
        Some(r) => r,
        None => open()?,
    };
    // Sized as soon as the size is known, before the scan, so the pending
    // list holds only what the writer stored during the count; the scan
    // then fills it in place, beside the writer's own inserts.
    if !filter.is_sized() {
        let capacity = match counted.get() {
            Some(n) => have::capacity_for(*n),
            // The count was lost with its snapshot: the scan-free bound.
            None => have::capacity_for(reader.torrent_bound()?),
        };
        filter.size(have::Bloom::new(capacity));
    }
    filter.fill(|insert| reader.for_each_swarm_hash(insert))?;
    Ok(true)
}

struct Intake {
    emitted: mpsc::Receiver<Discovery>,
    /// Discoveries with claims, each already holding its share of
    /// `claims_budget` (the emitters charge it).
    charged: mpsc::Receiver<lodestar_sources::Charged>,
    /// Have-filter false positives from the writer, to claim.
    retry: mpsc::Receiver<Discovery>,
    have: Arc<Have>,
    coordinator: Arc<Coordinator>,
    leases: Arc<WorkerLeases>,
    to_pool: mpsc::Sender<Discovery>,
    /// Peer hints for keys a remote worker holds (WK-9).
    remote: Arc<remote::RemoteIntake>,
    touches: mpsc::Sender<Discovery>,
    /// Discoveries with claims, to the writer (SRC-2), each holding its
    /// share of `claims_budget`.
    claims: mpsc::Sender<unverified::Claimed>,
    claims_budget: Arc<tokio::sync::Semaphore>,
    rollups: Arc<Rollups>,
    stats: Arc<IntakeStats>,
    filter: Arc<Handle>,
    held: Arc<HeldSet>,
    /// The adult-enrichment sources: their matches aren't harvested keys.
    enrichers: adult_enrich::EnrichSources,
}

/// What the intake took next.
enum Next {
    Emitted(Option<Discovery>),
    Charged(Option<lodestar_sources::Charged>),
    Retried(Discovery),
    Closed,
}

/// Whether the intake may claim `d`'s key for the pool: never for a
/// usenet find, whose key is only a writer-map key (UN-1).
fn claimable(d: &Discovery) -> bool {
    !d.found.is_usenet()
}

/// The worker's intake: known keys go to the writer as rediscoveries; new
/// ones are claimed from the coordinator (§19.3) and go to the pool.
///
/// The built-in worker claims key by key: the lease table is a function
/// call away, so batching (≤ 512 or 250 ms) is a concern of the wire
/// protocol, not of this boundary.
async fn intake(mut io: Intake, mut shutdown: Shutdown) {
    // Until the have-filter is filled, a "no" from it isn't true
    // (X-healthz-cold-start): nothing is admitted before then. Sources
    // wait on the bounded channels meanwhile, as they do for a busy pool.
    tokio::select! {
        biased;
        _ = shutdown.requested() => return,
        _ = io.have.filled() => {}
    }
    let (mut emitted_open, mut charged_open) = (true, true);
    loop {
        // Shutdown first; then emitted, charged and retried discoveries in
        // random order when more than one waits, so none holds back
        // another.
        let next = tokio::select! {
            biased;
            _ = shutdown.requested() => break,
            n = async {
                tokio::select! {
                    d = io.emitted.recv(), if emitted_open => Next::Emitted(d),
                    c = io.charged.recv(), if charged_open => Next::Charged(c),
                    Some(d) = io.retry.recv() => Next::Retried(d),
                    else => Next::Closed,
                }
            } => n,
        };
        let (mut d, retried, mut charged) = match next {
            Next::Emitted(Some(d)) => (d, false, None),
            Next::Charged(Some((d, permit))) => (d, false, Some(permit)),
            Next::Retried(d) => (d, true, None),
            // Ends once both emitters' channels have closed.
            Next::Emitted(None) => {
                emitted_open = false;
                if charged_open { continue } else { break }
            }
            Next::Charged(None) => {
                charged_open = false;
                if emitted_open { continue } else { break }
            }
            Next::Closed => break,
        };
        if !retried {
            io.stats.received.fetch_add(1, Ordering::Relaxed);
            // An enrichment match (ENR-1b) or identification (ENR-10) is
            // an answer about a stored torrent, not a key the source
            // harvested.
            // Nor is a usenet result (UN-1): it has no swarm hash, and it's
            // sent again on every poll.
            if !adult_enrich::is_match(&d, io.enrichers)
                && !unverified::is_identification(&d, io.enrichers)
                && !d.found.is_usenet()
            {
                io.rollups.add(
                    d.at,
                    metric::HARVESTED,
                    d.source,
                    i64::from(d.found.strategy),
                    1,
                );
            }
            // A key with claims is judged and stored by the writer, as an
            // unverified item or as claims on the torrent that holds it
            // (SRC-2), never fetched from here: verification fetches go
            // through the writer's cursor, behind its switch. A held key
            // is refused first, as below, and the store refuses it too.
            // A usenet result (UN-1) has no swarm hash: it's judged and
            // stored by the writer as a usenet item, never claimed, fetched,
            // looked up or checked as a hash. Without claims there's
            // nothing to store.
            let usenet = d.found.is_usenet();
            if usenet && d.found.claims.is_none() {
                io.stats.refused.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            if d.found.claims.is_some() {
                let key = d.found.key.0;
                let held = !usenet
                    && (io.held.contains(&key)
                        || io.filter.current().blocked_hash(&[key]).is_some());
                if held {
                    io.stats.refused.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                io.stats.claims.fetch_add(1, Ordering::Relaxed);
                // Waiting for room backs up into the emitters, as for the
                // pool. Charged by its emitter, or here for one that came
                // another way: with no budget free, that one is dropped and
                // counted.
                let permit = match charged.take() {
                    Some(p) => p,
                    None => {
                        let kib = unverified::claims_kib(&d);
                        match io.claims_budget.clone().try_acquire_many_owned(kib) {
                            Ok(p) => p,
                            Err(_) => {
                                io.stats.dropped.fetch_add(1, Ordering::Relaxed);
                                io.rollups.add(d.at, metric::DROPPED, d.source, 0, 1);
                                continue;
                            }
                        }
                    }
                };
                tokio::select! {
                    biased;
                    _ = shutdown.requested() => break,
                    sent = io.claims.send((d, permit)) => if sent.is_err() { break },
                }
                continue;
            }
            if io.have.contains(&d.found.key) {
                io.stats.known.fetch_add(1, Ordering::Relaxed);
                if io.touches.try_send(d.clone()).is_err() {
                    io.stats.dropped.fetch_add(1, Ordering::Relaxed);
                    io.rollups.add(d.at, metric::DROPPED, d.source, 0, 1);
                }
                continue;
            }
        }
        // Defensive (X-un1-nits): a usenet find has no swarm hash, so
        // whatever path brought it here (a retry, say), its key is never
        // claimed, leased or looked up as one.
        if !claimable(&d) {
            io.stats.refused.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        let claim = Claim {
            key: d.found.key,
            source: d.source,
            strategy: d.found.strategy,
            at: d.at,
        };
        let private = d.found.private_source;
        // Known-bad keys are claimed (so the harvest is counted once) and
        // lost straight away, never fetched (§20.3, §20.5.2).
        let key = d.found.key.0;
        let refuse = io.held.contains(&key) || io.filter.current().blocked_hash(&[key]).is_some();
        match io.coordinator.claim_found(claim, private, unix_now()) {
            Claimed::Granted(token) if refuse => {
                io.stats.refused.fetch_add(1, Ordering::Relaxed);
                io.coordinator.lost(&d.found.key, token, Loss::Blocked);
                continue;
            }
            Claimed::Granted(token) => {
                io.leases.insert(d.found.key, token);
                io.stats.to_pool.fetch_add(1, Ordering::Relaxed);
            }
            // Leased already, to this worker or a remote one: its source is
            // on the lease, and its peers go to this worker's pool as a
            // reply, so the pool merges them but never admits the key
            // again once it has left (relaying them to a remote holder is
            // the intake's, WK-9).
            Claimed::Held { holder, token } => {
                // A private find's peers stay with this worker (§18.7).
                if holder != WorkerId::LOCAL && !d.found.private_source {
                    io.remote.relay_local(d.found.key, token, &d.found.peers);
                }
                d.reply = true;
            }
        }
        // Waiting here backs up into the emitters: live sources drop and
        // count, importers wait.
        tokio::select! {
            biased;
            _ = shutdown.requested() => break,
            sent = io.to_pool.send(d) => if sent.is_err() { break },
        }
    }
}

pub(crate) fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// `settings` key holding the stamp of the hot-column snapshot that's
/// current, or 0 while the columns are live and the snapshot is stale.
/// Absent reads as 0.
const HOT_STAMP: &str = "hot_stamp";

/// Marks the hot-column snapshot stale, so the next [`open_hot`] rebuilds
/// from SQLite. Anything but the running pipeline that changes the rows
/// the columns are built from (`swarm`, `torrents`; [`Store::load_hot`])
/// calls this before its first such write, so a crash part-way through
/// still forces the rebuild (X-import-hot-stamp). `conn` may be a store's
/// connection or a raw copy of one.
pub fn invalidate_hot(conn: &lodestar_store::rusqlite::Connection) -> Result<(), Error> {
    conn.execute("DELETE FROM settings WHERE key = ?1", [HOT_STAMP])
        .map_err(|e| Error::Store(e.into()))?;
    Ok(())
}

/// Loads the hot columns (blocking): the snapshot in `dir` when it's the
/// one the last clean shutdown recorded, else a rebuild from SQLite. The
/// recorded stamp is cleared either way, so a crash from here on forces a
/// rebuild. Returns whether the snapshot was used.
pub fn open_hot(store: &mut Store, dir: &Path) -> Result<(HotColumns, bool), Error> {
    let stamp = store.setting_i64(HOT_STAMP)?.unwrap_or(0);
    let snapshot = match stamp {
        0 => None,
        // Unreadable is treated like corrupt: rebuilt, never fatal.
        s => HotColumns::load(dir, s as u64).unwrap_or_else(|e| {
            lodestar_log::log_event!(
                crate::log_events::HOT_SNAPSHOT_UNREADABLE,
                error = lodestar_log::Error::io(&e)
            );
            None
        }),
    };
    store.set_setting_i64(HOT_STAMP, 0)?;
    match snapshot {
        Some(hot) => Ok((hot, true)),
        None => {
            let hot = HotColumns::new();
            store.load_hot(&hot)?;
            Ok((hot, false))
        }
    }
}

/// Snapshots the hot columns into `dir` and records the stamp (blocking).
/// Call after the pipeline has stopped, so nothing changes them meanwhile.
pub fn save_hot(store: &mut Store, hot: &HotColumns, dir: &Path) -> Result<(), Error> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |d| d.as_nanos() as u64)
        ^ u64::from(std::process::id()).rotate_left(32);
    let stamp = (stamp & (i64::MAX as u64)).max(1);
    hot.save(dir, stamp).map_err(Error::Io)?;
    store.set_setting_i64(HOT_STAMP, stamp as i64)?;
    Ok(())
}

/// CR-HINT-FIRST: whether plugin `id`'s hint marks earn T1 priority in
/// the pool: the DHT plugin's alone, matched by its id. Trusting another
/// plugin is a deliberate edit here, with its own review.
fn trusted_for_hints(id: &str) -> bool {
    id == dht::MANIFEST.id
}

/// A source's state at a start, as the store has it. A source with no
/// state row is off: nothing records it as turned on, so it never runs.
fn state_of(states: &HashMap<SourceId, SourceState>, id: &SourceId) -> SourceState {
    states.get(id).copied().unwrap_or(SourceState::Disabled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lodestar_metainfo::InfoHash;

    #[test]
    fn start_state_lookup() {
        let on = SourceId::new(1).unwrap();
        let off = SourceId::new(2).unwrap();
        let missing = SourceId::new(3).unwrap();
        let states = HashMap::from([(on, SourceState::Enabled), (off, SourceState::Disabled)]);
        assert_eq!(state_of(&states, &on), SourceState::Enabled);
        assert_eq!(state_of(&states, &off), SourceState::Disabled);
        assert_eq!(state_of(&states, &missing), SourceState::Disabled);
    }

    /// A pool that has ended says nothing about its keys, so no save is
    /// sent that would remove their rows. One that runs is saved, with an
    /// empty queue too.
    #[tokio::test]
    async fn no_queue_is_saved_once_its_pool_has_ended() {
        let row = |n: u8| QueuedKey {
            info_hash: InfoHash([n; 20]),
            source: SourceId::new(1).unwrap(),
            cohort: 0,
            strategy: 0,
            priority: 0,
            attempts: 0,
            private_source: false,
            held: None,
        };
        let (_stop, shutdown) = Shutdown::new();
        let (_disc, discoveries) = mpsc::channel(1);
        let (out, _fetched) = mpsc::channel(1);
        let fetcher = PeerWireFetcher(FetchOptions::default());
        let (pool, task) = lodestar_sources::pool::spawn(
            PoolConfig::default(),
            Arc::new(fetcher),
            lodestar_sources::pool::PoolIo {
                discoveries,
                peer_finders: Vec::new(),
                out,
                funnel: Arc::new(FunnelCounts::default()),
                shutdown,
            },
            HashMap::new(),
            Vec::new(),
        );
        let (queue_tx, mut writes) = mpsc::channel(1);
        let write = tokio::spawn(async move {
            let Some(writer::QueueWrite::Save { rows, done }) = writes.recv().await else {
                panic!("a save")
            };
            done.send(true).unwrap();
            (rows, writes)
        });
        assert_eq!(
            save_queue(vec![row(1)], &pool, &queue_tx).await,
            (true, true)
        );
        let (rows, mut writes) = write.await.unwrap();
        assert_eq!(rows, [row(1)]);

        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(
            save_queue(vec![row(1)], &pool, &queue_tx).await,
            (false, true)
        );
        assert!(writes.try_recv().is_err(), "nothing sent");
        drop(writes);
        assert_eq!(
            save_queue(vec![row(1)], &pool, &queue_tx).await,
            (false, false)
        );
    }

    /// A store with one torrent, and the path to open it again.
    fn one_torrent_store(dir: &Path) -> PathBuf {
        let db = dir.join("t.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        add_torrent(&mut store, "one");
        db
    }

    /// Stores a torrent named `name`, as the writer would; its hash.
    fn add_torrent(store: &mut Store, name: &str) -> InfoHash {
        let mut d = std::collections::BTreeMap::new();
        use lodestar_bencode::OwnedValue;
        d.insert(b"length".to_vec(), OwnedValue::Int(1));
        d.insert(b"name".to_vec(), OwnedValue::from(name));
        d.insert(b"piece length".to_vec(), OwnedValue::Int(1 << 14));
        d.insert(b"pieces".to_vec(), OwnedValue::Bytes(vec![1; 20]));
        let raw = lodestar_bencode::to_vec(&OwnedValue::Dict(d));
        let info = lodestar_metainfo::Info::parse(&raw).unwrap();
        let src = store.register_source("t", "1", 0).unwrap();
        store
            .insert(&[lodestar_store::NewTorrent {
                info: &info,
                raw_info: None,
                discovered_at: 1,
                metadata_at: 1,
                extra_flags: 0,
                source: src,
            }])
            .unwrap();
        info.v1.unwrap()
    }

    /// A stage that ends by itself is named within a second or so, and none
    /// is once the pipeline is stopping.
    #[tokio::test]
    async fn a_stage_that_ends_is_named() {
        let store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let pipeline = Pipeline::start(PipelineConfig::default(), store, Vec::new())
            .await
            .unwrap();
        let monitor = pipeline.monitor();
        // Without a source the intake has nothing to wait for: it returns,
        // and isn't named.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !monitor.stages.tasks[0].1.is_finished() {
            assert!(tokio::time::Instant::now() < deadline, "still reading");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(monitor.stopped_stages(), Vec::<&str>::new());
        // One that didn't return is.
        monitor.stages.intake_done.store(false, Ordering::Release);
        assert_eq!(monitor.stopped_stages(), ["intake"]);
        monitor.stages.intake_done.store(true, Ordering::Release);
        let (name, writer) = &monitor.stages.tasks[3];
        assert_eq!(*name, "writer");
        writer.abort();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !monitor.stopped_stages().contains(&"writer") {
            assert!(tokio::time::Instant::now() < deadline, "never named");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        monitor.stages.stopping.store(true, Ordering::Release);
        assert_eq!(monitor.stopped_stages(), Vec::<&str>::new());
    }

    /// An orderly stop ends every stage, and names none.
    #[tokio::test]
    async fn a_stop_names_no_stage() {
        let store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let pipeline = Pipeline::start(PipelineConfig::default(), store, Vec::new())
            .await
            .unwrap();
        let monitor = pipeline.monitor();
        pipeline.stop().await.unwrap();
        for (name, task) in &monitor.stages.tasks {
            assert!(task.is_finished(), "{name}");
        }
        assert_eq!(monitor.stopped_stages(), Vec::<&str>::new());
    }

    fn reopen(db: &Path) -> impl Fn() -> Result<Store, lodestar_store::Error> + '_ {
        move || Store::open_reader(db, StoreConfig::default())
    }

    fn pinned(db: &Path) -> Store {
        pin_snapshot(&(db.to_path_buf(), StoreConfig::default())).unwrap()
    }

    /// `(log, checkpointed)` frames of a passive checkpoint on `store`'s
    /// connection: equal once no reader holds an older snapshot.
    fn checkpoint(store: &Store) -> (i64, i64) {
        store
            .connection()
            .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| {
                Ok((r.get(1)?, r.get(2)?))
            })
            .unwrap()
    }

    /// The count is taken in the snapshot pinned before the writer
    /// started: a torrent the writer stores after it isn't counted (the
    /// writer's own counter adds it), and is in the filter all the same,
    /// through the writer's insert during the fill.
    #[test]
    fn the_count_is_the_pinned_snapshots_and_the_filter_misses_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let db = one_torrent_store(dir.path());
        let snapshot = pinned(&db);
        let have = Arc::new(Have::unsized_filling());
        // The writer, after the pin: stores one and inserts it.
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        let later = add_torrent(&mut writer, "later");
        have.insert(&later);
        let counted = std::sync::OnceLock::new();
        let attempts = fill_have(
            &Arc::downgrade(&have),
            Some(snapshot),
            &counted,
            reopen(&db),
            count_logged,
            &FillGates::default(),
            || false,
            Duration::from_millis(1),
        );
        assert_eq!(attempts, 1);
        assert_eq!(counted.get(), Some(&1), "the writer's commit isn't counted");
        assert_eq!(writer.count().unwrap(), 2);
        assert!(have.is_filled() && have.is_sized());
        assert_eq!(have.capacity(), have::capacity_for(1));
        assert!(
            have.contains(&later),
            "the writer's insert survived the swap"
        );
        let mut first = None;
        writer
            .for_each_swarm_hash(|h| {
                if h != later {
                    first = Some(h);
                }
            })
            .unwrap();
        assert!(have.contains(&first.unwrap()), "the scanned hash");
    }

    /// The pinned snapshot holds the WAL back only while the fill runs:
    /// it's let go when the fill finishes, and when it stops before.
    #[test]
    fn the_pinned_snapshot_is_let_go_when_the_fill_ends_or_stops() {
        for stop in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let db = one_torrent_store(dir.path());
            let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
            let snapshot = pinned(&db);
            add_torrent(&mut writer, "after the pin");
            let (log, done) = checkpoint(&writer);
            assert!(
                done < log,
                "pinned: the checkpoint can't pass it ({done}/{log})"
            );
            let have = Arc::new(Have::unsized_filling());
            let counted = std::sync::OnceLock::new();
            let attempts = fill_have(
                &Arc::downgrade(&have),
                Some(snapshot),
                &counted,
                reopen(&db),
                count_logged,
                &FillGates::default(),
                || stop,
                Duration::from_millis(1),
            );
            let (log, done) = checkpoint(&writer);
            assert_eq!(done, log, "stop {stop}: the snapshot was let go");
            if stop {
                assert_eq!(attempts, 0);
                assert!(counted.get().is_none() && !have.is_filled() && !have.is_sized());
            } else {
                assert_eq!(counted.get(), Some(&1));
                assert!(have.is_filled());
            }
        }
    }

    /// A count that fails isn't tried again and doesn't hold the fill:
    /// it stays unset, the snapshot is let go at once (a checkpoint
    /// passes it), and the filter is filled in the same try, sized from
    /// the id bound. The same when SQLite has ended the snapshot's
    /// transaction: nothing is counted outside it.
    #[test]
    fn a_failed_count_stays_unset_and_never_holds_the_fill() {
        for ended in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let db = one_torrent_store(dir.path());
            let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
            let snapshot = pinned(&db);
            if ended {
                snapshot.connection().execute_batch("ROLLBACK").unwrap();
            }
            add_torrent(&mut writer, "after the pin");
            let have = Arc::new(Have::unsized_filling());
            let counted = std::sync::OnceLock::new();
            let counts = std::sync::atomic::AtomicU64::new(0);
            let attempts = fill_have(
                &Arc::downgrade(&have),
                Some(snapshot),
                &counted,
                reopen(&db),
                |s: &Store| {
                    counts.fetch_add(1, Ordering::SeqCst);
                    if ended {
                        // Out of the snapshot this would count the
                        // writer's torrent too: it must not be asked.
                        s.count()
                    } else {
                        Err(lodestar_store::Error::Corrupt("test: the count fails"))
                    }
                },
                &FillGates::default(),
                || false,
                Duration::from_millis(1),
            );
            assert_eq!(attempts, 1, "ended {ended}: filled in the same try");
            assert_eq!(
                counts.load(Ordering::SeqCst),
                u64::from(!ended),
                "ended {ended}: counted once, or not at all out of the snapshot"
            );
            assert!(
                counted.get().is_none(),
                "ended {ended}: the count stays unknown"
            );
            assert!(have.is_filled() && have.is_sized());
            let bound = writer.torrent_bound().unwrap();
            assert!(have.capacity() >= have::capacity_for(1));
            assert!(have.capacity() <= have::capacity_for(bound));
            let (log, done) = checkpoint(&writer);
            assert_eq!(done, log, "ended {ended}: the snapshot was let go");
        }
    }

    /// A stop that comes during the count ends the fill there: no scan
    /// runs, and the snapshot is let go at once, so the writer's
    /// stop-time checkpoint isn't held behind it.
    #[test]
    fn a_stop_during_the_count_lets_the_snapshot_go_without_a_scan() {
        let dir = tempfile::tempdir().unwrap();
        let db = one_torrent_store(dir.path());
        let mut writer = Store::open(&db, StoreConfig::default()).unwrap();
        let snapshot = pinned(&db);
        add_torrent(&mut writer, "after the pin");
        let have = Arc::new(Have::unsized_filling());
        let counted = std::sync::OnceLock::new();
        let stop = Arc::new(AtomicBool::new(false));
        // The stop arrives while the count is held at its gate.
        let gates = FillGates {
            count: Some(FillGate::new({
                let stop = stop.clone();
                move || stop.store(true, Ordering::SeqCst)
            })),
            fill: None,
        };
        let opened = std::sync::atomic::AtomicU64::new(0);
        let attempts = fill_have(
            &Arc::downgrade(&have),
            Some(snapshot),
            &counted,
            || {
                opened.fetch_add(1, Ordering::SeqCst);
                Store::open_reader(&db, StoreConfig::default())
            },
            count_logged,
            &gates,
            || stop.load(Ordering::SeqCst),
            Duration::from_millis(1),
        );
        assert_eq!(attempts, 1);
        assert_eq!(counted.get(), Some(&1), "the count itself finished");
        assert_eq!(
            opened.load(Ordering::SeqCst),
            0,
            "no reader opened for a scan"
        );
        assert!(!have.is_sized() && !have.is_filled(), "no scan ran");
        let (log, done) = checkpoint(&writer);
        assert_eq!(done, log, "the snapshot was let go");
    }

    /// A count lost with its snapshot stays unset; the filter is sized
    /// from the id bound instead, and filled.
    #[test]
    fn a_lost_count_stays_unset_and_the_filter_is_sized_from_the_bound() {
        let dir = tempfile::tempdir().unwrap();
        let db = one_torrent_store(dir.path());
        let have = Arc::new(Have::unsized_filling());
        let counted = std::sync::OnceLock::new();
        fill_have(
            &Arc::downgrade(&have),
            None,
            &counted,
            reopen(&db),
            count_logged,
            &FillGates::default(),
            || false,
            Duration::from_millis(1),
        );
        assert!(counted.get().is_none());
        let bound = Store::open_reader(&db, StoreConfig::default())
            .unwrap()
            .torrent_bound()
            .unwrap();
        assert!(have.is_filled() && have.is_sized());
        assert_eq!(have.capacity(), have::capacity_for(bound));
        assert_eq!(have.len(), 1);
    }

    #[test]
    fn a_failed_fill_is_tried_again_and_marked_only_once_it_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let db = one_torrent_store(dir.path());
        let have = Arc::new(Have::filling(16));
        let tries = std::sync::atomic::AtomicU64::new(0);
        let attempts = fill_have(
            &Arc::downgrade(&have),
            None,
            &std::sync::OnceLock::from(1),
            || {
                // The first open fails as a missing file would.
                if tries.fetch_add(1, Ordering::SeqCst) == 0 {
                    Store::open_reader(dir.path().join("missing.db"), StoreConfig::default())
                } else {
                    assert!(!have.is_filled(), "marked before a scan finished");
                    Store::open_reader(&db, StoreConfig::default())
                }
            },
            count_logged,
            &FillGates::default(),
            || false,
            Duration::from_millis(1),
        );
        assert_eq!(attempts, 2);
        assert!(have.is_filled());
        assert_eq!(have.len(), 1);
    }

    #[test]
    fn a_fill_that_keeps_failing_stops_with_the_pipeline() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.db");
        let have = Arc::new(Have::filling(16));
        let (stop, rx) = watch::channel(false);
        let (tried_tx, tried) = std::sync::mpsc::channel();
        let (done_tx, done) = std::sync::mpsc::channel();
        let fill = std::thread::spawn({
            let have = Arc::downgrade(&have);
            move || {
                let n = fill_have(
                    &have,
                    None,
                    &std::sync::OnceLock::from(0),
                    || {
                        let _ = tried_tx.send(());
                        Store::open_reader(&missing, StoreConfig::default())
                    },
                    count_logged,
                    &FillGates::default(),
                    || *rx.borrow() || rx.has_changed().is_err(),
                    // A long wait: only the stop can end it in time.
                    Duration::from_secs(3600),
                );
                done_tx.send(n).unwrap();
            }
        });
        // The first try fails, and the fill goes into its hour's wait.
        tried
            .recv_timeout(Duration::from_secs(10))
            .expect("a first try within 10 s");
        // Still holding the filter (as a kept `Monitor` would), the
        // pipeline stops: the waiting fill ends well within the deadline.
        let _ = stop.send(true);
        let attempts = done
            .recv_timeout(Duration::from_secs(10))
            .expect("the fill stopped within 10 s, in its wait");
        fill.join().unwrap();
        assert_eq!(attempts, 1);
        assert!(!have.is_filled());
    }

    #[test]
    fn only_the_dht_plugin_is_trusted_for_hints() {
        assert!(trusted_for_hints(dht::MANIFEST.id));
        for other in ["tracker-scrape", "arr", "stashdb", "local", "DHT", ""] {
            assert!(!trusted_for_hints(other), "{other}");
        }
    }

    #[test]
    fn a_usenet_find_is_never_claimable() {
        let d = |found| Discovery {
            source: SourceId::new(1).unwrap(),
            found,
            at: 0,
            reply: false,
        };
        let usenet = lodestar_sources::Found::usenet("7", "g", 0).unwrap();
        assert!(!claimable(&d(usenet)));
        let bt = lodestar_sources::Found::key(InfoHash([1; 20]), 0);
        assert!(claimable(&d(bt)));
    }

    #[test]
    fn a_saved_refetch_is_matched_by_code_and_owner() {
        let (finder, feed) = (SourceId::new(1).unwrap(), SourceId::new(2).unwrap());
        let finders = std::collections::HashSet::from([finder]);
        let key = |source, cohort, strategy| QueuedKey {
            info_hash: InfoHash([1; 20]),
            source,
            cohort,
            strategy,
            priority: 0,
            attempts: 0,
            private_source: false,
            held: None,
        };
        // This build's refetch, whoever's peers it took.
        assert!(saved_refetch(
            &key(finder, REFETCH_COHORT, strategy::REFETCH),
            &finders
        ));
        assert!(saved_refetch(
            &key(feed, REFETCH_COHORT, strategy::REFETCH),
            &finders
        ));
        // One saved before `REFETCH_COHORT`, under an hour.
        assert!(saved_refetch(
            &key(finder, 400_000, strategy::REFETCH),
            &finders
        ));
        // Another plugin's strategy 200, and a finder's own crawl.
        assert!(!saved_refetch(
            &key(feed, 400_000, strategy::REFETCH),
            &finders
        ));
        assert!(!saved_refetch(
            &key(finder, 400_000, strategy::SAMPLE),
            &finders
        ));
        assert!(!saved_refetch(
            &key(finder, REFETCH_COHORT, strategy::SAMPLE),
            &finders
        ));
    }
}
