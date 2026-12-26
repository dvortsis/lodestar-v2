//! X-notify-dispatch: notifications are delivered. Alerts (the
//! percolator's matches) and update events go to every channel routed for
//! them in Settings → Notifications, through `notify::deliver`.
//!
//! - **Where events come in.** Alerts are read from the store's `alerts`
//!   table, after a cursor the dispatcher keeps; the percolator only wakes
//!   it ([`tokio::sync::Notify`]), so it never waits on a send and no
//!   alert is lost to a full queue. Update events come through a bounded
//!   inbox ([`Inbox::offer`], `try_send`): a full one counts the event and
//!   drops it, never blocking the update engine.
//! - **De-duplication** (`lodestar_store::notify_log`): each event and
//!   channel is claimed once, before its first send. A claimed event is
//!   never sent again across restarts; a crash between a send and its
//!   record sends it once more at the next start, never more.
//! - **What leaves the machine (§18.7).** A notification's items are built
//!   from the store when it's sent, with search's own visibility checks
//!   (`lodestar_api::alerts::notification_items`): a torrent no longer
//!   served, hidden by a rule, or Adult while Adult is off is left out,
//!   and a private-source one is kept local (the senders send only the
//!   count). A delivery sent again after a crash builds its items again
//!   the same way, so nothing hidden since leaks.
//! - **Channels:** ntfy, Discord, email and, once signed, webhooks
//!   (X-notify-dispatch-b).
//! - **The digest** (§10.9.7, X-notify-dispatch-c) goes out at
//!   `digest_hour`:00 local time (daily, or on `digest_day`), to
//!   `digest_channels`. Only the latest period that fell due is sent, once
//!   (`digest:<period>:<due>`); one missed while stopped is caught up at
//!   the start. It's rendered when sent, from Insights' rollups, so it
//!   counts private-source results and never names one (§18.7).
//! - **Channels run apart:** each channel sends its own deliveries, and
//!   update events are claimed on their own task, so a channel that's
//!   down delays only its own messages.
//! - **Shutdown:** the dispatcher stops taking work, and a send under way
//!   gets [`DispatchConfig::stop_deadline`] to finish; one that doesn't is
//!   dropped and stays pending for the next start, which sends it once
//!   more. The services' stop bounds its wait too (`NOTIFY_STOP_WAIT`).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use jiff::tz::TimeZone;
use lodestar_api::AdultVisibility;
use lodestar_api::dto::events::{UpdatesEvent, UpdatesState};
use lodestar_api::insights::HealthNow;
use lodestar_integrations::IntegrationMetrics;
use lodestar_integrations::notify::{
    DeliveryOutcome, Notification, NotificationKind, Notifier, RetryPolicy, deliver,
};
use lodestar_store::Store;
use lodestar_store::notify_log::{
    AlertToNotify, DeliveryState, MAX_ROWS, PendingDelivery, RETENTION_SECS,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;

use crate::settings::insights::{self as insights_settings, DigestChannel, Insights, Weekday};
use crate::settings::notifications::{Channel, Notifications};
use crate::settings::updates::Updates;

/// A digest that couldn't be rendered this long after it fell due is
/// given up: it's out of date by then.
const DIGEST_GIVE_UP_SECS: i64 = 6 * 3600;

/// The update events kept waiting at most; more are counted and dropped.
pub const INBOX: usize = 64;
/// Alert batches claimed per wake at most, so the stop is looked at between
/// them.
const CLAIM_BATCHES: usize = 8;
/// Deliveries cut off by a stop or crash sent once more per start at most;
/// any more wait for a later start.
const RESEND_MAX: usize = 1024;
/// Passes in a row a delivery's build may fail (the store unreadable for
/// it) before it's given up.
const BUILD_TRIES: u32 = 3;

/// How the dispatcher runs.
#[derive(Debug, Clone)]
pub struct DispatchConfig {
    /// Alerts read per batch.
    pub batch: usize,
    /// How often the alerts table is read without a wake.
    pub poll: Duration,
    /// How often old delivery rows are pruned.
    pub prune_every: Duration,
    /// How long a send under way may run on after a stop.
    pub stop_deadline: Duration,
    /// A delivery left pending longer than this is given up at the next
    /// start rather than sent late.
    pub stale_after_secs: i64,
    /// How often health is read.
    pub health_tick: Duration,
    /// The longest a health reading may take; a slower one counts as
    /// none, so a store held by a stalled writer never holds up the
    /// claims.
    pub health_timeout: Duration,
    /// After a start or a pause, how long a writer that hasn't flushed
    /// isn't a stall.
    pub health_grace_secs: i64,
    /// How often the digest's schedule is checked.
    pub digest_tick: Duration,
    /// The longest a digest may take to read and render; a slower one is
    /// tried again after [`DispatchConfig::digest_retry`].
    pub digest_timeout: Duration,
    /// How long after a failed render the digest is tried again.
    pub digest_retry: Duration,
    /// The zone the digest's hour is in: the host's, as the install
    /// window's (`update::window::local_zone`).
    pub zone: TimeZone,
    pub retry: RetryPolicy,
}

impl Default for DispatchConfig {
    fn default() -> Self {
        DispatchConfig {
            batch: 256,
            poll: Duration::from_secs(60),
            prune_every: Duration::from_secs(3600),
            stop_deadline: Duration::from_secs(3),
            stale_after_secs: 86_400,
            health_tick: Duration::from_secs(60),
            health_timeout: Duration::from_secs(10),
            health_grace_secs: HEALTH_RESUME_GRACE_SECS,
            digest_tick: Duration::from_secs(60),
            digest_timeout: Duration::from_secs(10),
            digest_retry: Duration::from_secs(60),
            zone: crate::update::window::local_zone().0,
            retry: RetryPolicy::default(),
        }
    }
}

/// What the dispatcher counts, for `/metrics` (`docs/metrics.md`,
/// "Notification delivery"). Each send also goes to the Serve stage's
/// [`IntegrationMetrics`].
#[derive(Debug, Default)]
pub struct DispatchStats {
    /// Sends a channel accepted, by [`CHANNELS`] position.
    pub delivered: [AtomicU64; 4],
    /// Sends that failed after their retries, by [`CHANNELS`] position.
    pub failed: [AtomicU64; 4],
    /// Attempts beyond each send's first, delivered or not.
    pub retries: AtomicU64,
    /// Update events dropped because the inbox was full.
    pub dropped: AtomicU64,
    /// Deliveries with nothing left to send when built (every item had
    /// stopped being shown), or whose channel left the route.
    pub empty: AtomicU64,
    /// Deliveries given up: left pending too long or sent again once
    /// already (at a start), or unreadable BUILD_TRIES times in a row.
    pub stale: AtomicU64,
    /// Deliveries whose channel was no longer set up when sent.
    pub unset: AtomicU64,
}

/// Where update events come in.
#[derive(Debug, Clone)]
pub struct Inbox {
    tx: mpsc::Sender<UpdateNote>,
    stats: Arc<DispatchStats>,
}

impl Inbox {
    /// Queues `event` if it's one a notification is sent for; never
    /// waits. A full inbox counts it and drops it.
    pub fn offer(&self, event: &UpdatesEvent) {
        let Some(note) = UpdateNote::of(event) else {
            return;
        };
        if self.tx.try_send(note).is_err() {
            self.stats.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// An update event worth a notification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct UpdateNote {
    what: UpdateWhat,
    version: String,
    /// With `failed`: how it ended, when that isn't an install that failed. A field beside
    /// `what`, not a kind of its own: an older version, which may send what a
    /// newer one queued before a rollback, ignores the field and would drop a
    /// kind it doesn't know.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    end: Option<EndNote>,
}

/// How an install or a rollback ended on Windows, other than an install that
/// failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum EndNote {
    /// The rollback didn't happen, and nothing was changed.
    RollbackNotDone,
    /// Windows finishes the rollback at its next start.
    RollbackPending,
    /// The rollback is done, as asked.
    RollbackDone,
    /// The update is installed; Windows has to restart to finish it.
    InstallRestart,
}

impl EndNote {
    /// What `e` says of a rollback, `running` being this build's version.
    /// One that didn't happen names the version that runs, as an install
    /// never does on Windows; on Linux a queue can still hold the running
    /// version, refused with its own codes ([`INSTALL_CODES`]).
    fn of(e: &UpdatesEvent, running: &str) -> Option<EndNote> {
        let code = e.error.as_deref();
        match e.state {
            UpdatesState::RolledBack if code == Some("manual") => Some(EndNote::RollbackDone),
            UpdatesState::Failed if code == Some("install_restart") => {
                Some(EndNote::InstallRestart)
            }
            UpdatesState::Failed
                if e.version.as_deref() == Some(running)
                    && !code.is_some_and(|c| INSTALL_CODES.contains(&c)) =>
            {
                Some(if code == Some("rollback_pending") {
                    EndNote::RollbackPending
                } else {
                    EndNote::RollbackNotDone
                })
            }
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            EndNote::RollbackNotDone => "rollback_not_done",
            EndNote::RollbackPending => "rollback_pending",
            EndNote::RollbackDone => "rollback_done",
            EndNote::InstallRestart => "install_restart",
        }
    }
}

/// Why an install of the version that runs is refused (the Updates screen
/// tells the two apart the same way).
const INSTALL_CODES: [&str; 3] = ["not_candidate", "unknown_version", "version_skipped"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum UpdateWhat {
    /// A release is ready to install ("Notify me: before").
    Available,
    /// It was installed ("after").
    Installed,
    /// Installing it failed or was rolled back ("on failure").
    Failed,
}

impl UpdateNote {
    /// The event's notification, for the states one is sent for and only
    /// with a release named: a failed check (no release) sends nothing.
    fn of(e: &UpdatesEvent) -> Option<UpdateNote> {
        let what = match e.state {
            UpdatesState::Available => UpdateWhat::Available,
            UpdatesState::Done => UpdateWhat::Installed,
            UpdatesState::Failed | UpdatesState::RolledBack => UpdateWhat::Failed,
            _ => return None,
        };
        let version = e.version.clone()?;
        // A version is a short semver; anything else isn't one to send.
        if version.is_empty() || version.len() > 64 || version.chars().any(char::is_control) {
            return None;
        }
        Some(UpdateNote {
            what,
            version,
            end: EndNote::of(e, env!("LODESTAR_BUILD_VERSION")),
        })
    }

    fn wanted(&self, u: &Updates) -> bool {
        match self.what {
            UpdateWhat::Available => u.notify_before,
            UpdateWhat::Installed => u.notify_after,
            UpdateWhat::Failed => u.notify_failure,
        }
    }

    /// Which one it is of its kind. Once for an install of a version, however
    /// often it's tried. A Roll back is asked for each time, and its publisher
    /// tells each end once.
    fn once(&self, now: i64) -> String {
        match self.end {
            Some(_) => format!("{}:{now}", self.version),
            None => self.version.clone(),
        }
    }

    /// What it's told once for: a rollback's ends each have their own, so an
    /// install of that version that failed before doesn't silence them.
    fn kind(&self) -> &'static str {
        self.end.map_or(self.what.as_str(), EndNote::as_str)
    }
}

impl UpdateWhat {
    fn as_str(self) -> &'static str {
        match self {
            UpdateWhat::Available => "available",
            UpdateWhat::Installed => "installed",
            UpdateWhat::Failed => "failed",
        }
    }
}

/// What a delivery row keeps to build its notification again: ids and
/// kinds, never a name or a hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Payload {
    Alert {
        saved_search_id: i64,
        torrent_ids: Vec<i64>,
    },
    Update(UpdateNote),
    Health(HealthNote),
    /// The digest that fell due at `due` (Unix seconds); rendered when
    /// it's sent.
    Digest {
        period: Period,
        due: i64,
    },
}

/// The health reasons that notify (§10.9.2). `paused` never does: the
/// user chose it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthReason {
    /// No writer flush for over two minutes while running.
    WriterStalled,
    /// The search index more than 30 s behind.
    IndexLag,
}

impl HealthReason {
    const ALL: [HealthReason; 2] = [HealthReason::WriterStalled, HealthReason::IndexLag];

    fn as_str(self) -> &'static str {
        match self {
            HealthReason::WriterStalled => "writer_stalled",
            HealthReason::IndexLag => "index_lag",
        }
    }
}

/// A health transition to send: a reason entered, or recovered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthNote {
    reason: HealthReason,
    /// When it was entered (Unix seconds): the transition's identity.
    entered_at: i64,
    recovered: bool,
}

impl HealthNote {
    fn key(&self) -> String {
        let end = if self.recovered { ":recovered" } else { "" };
        format!("health:{}:{}{end}", self.reason.as_str(), self.entered_at)
    }
}

/// Ticks in a row a reason must hold before it counts as entered.
const HEALTH_ENTER_TICKS: u32 = 2;
/// How long a reason must stay clear to count as recovered.
const HEALTH_RECOVER_SECS: i64 = 300;
/// The least time between two notifications that a reason was entered.
const HEALTH_GAP_SECS: i64 = 1800;
/// After a pause, how long a writer that hasn't flushed yet isn't a stall.
const HEALTH_RESUME_GRACE_SECS: i64 = 180;
/// Health notes kept to claim again when the store refused them.
const UNCLAIMED_MAX: usize = 16;

#[derive(Debug, Default, Clone, Copy)]
struct Tracker {
    /// Ticks in a row it has held.
    streak: u32,
    /// Since when it counts as entered.
    entered_at: Option<i64>,
    /// Whether that entry was sent (one inside the gap isn't, nor is its
    /// recovery).
    announced: bool,
    /// Since when it has been clear, while entered.
    clear_since: Option<i64>,
    /// When an entry was last sent.
    last_sent: Option<i64>,
}

/// Turns health readings into transitions to send, damped (X-notify-
/// dispatch-b): a reason counts as entered after [`HEALTH_ENTER_TICKS`]
/// readings in a row and as recovered after [`HEALTH_RECOVER_SECS`]
/// clear; an entry is sent at most once per [`HEALTH_GAP_SECS`], and a
/// recovery only after a sent entry. Paused, or no reading, changes
/// nothing.
#[derive(Debug)]
pub struct HealthWatch {
    trackers: [Tracker; 2],
    /// The last paused reading, or the start.
    paused_at: Option<i64>,
    /// How long after it a writer that hasn't flushed isn't a stall.
    grace: i64,
}

impl Default for HealthWatch {
    fn default() -> HealthWatch {
        HealthWatch {
            trackers: Default::default(),
            paused_at: None,
            grace: HEALTH_RESUME_GRACE_SECS,
        }
    }
}

impl HealthWatch {
    /// A watch from a start at `now`: the writer gets `grace` seconds, as
    /// after a resume.
    pub fn starting(now: i64, grace: i64) -> HealthWatch {
        HealthWatch {
            paused_at: Some(now),
            grace,
            ..HealthWatch::default()
        }
    }

    pub fn observe(&mut self, health: Option<&HealthNow>, now: i64) -> Vec<HealthNote> {
        let Some(health) = health else {
            return Vec::new();
        };
        if health.paused {
            // The user's choice: no transition, and none carried across it.
            for t in &mut self.trackers {
                t.streak = 0;
                t.clear_since = None;
            }
            self.paused_at = Some(now);
            return Vec::new();
        }
        // Just after a pause the writer may not have flushed yet: that
        // isn't a stall.
        let resuming = self.paused_at.is_some_and(|at| now - at < self.grace);
        let mut out = Vec::new();
        for (t, reason) in self.trackers.iter_mut().zip(HealthReason::ALL) {
            let active = match reason {
                HealthReason::WriterStalled => health.writer_stalled && !resuming,
                HealthReason::IndexLag => health.index_lag,
            };
            if active {
                t.clear_since = None;
                t.streak = t.streak.saturating_add(1);
                if t.entered_at.is_none() && t.streak >= HEALTH_ENTER_TICKS {
                    t.entered_at = Some(now);
                }
                // Sent at entry, or, when an earlier one was sent inside the
                // gap, once the gap has passed and it still holds.
                if let Some(entered_at) = t.entered_at
                    && !t.announced
                    && t.last_sent.is_none_or(|at| now - at >= HEALTH_GAP_SECS)
                {
                    t.announced = true;
                    t.last_sent = Some(now);
                    out.push(HealthNote {
                        reason,
                        entered_at,
                        recovered: false,
                    });
                }
                continue;
            }
            t.streak = 0;
            let Some(entered_at) = t.entered_at else {
                continue;
            };
            let since = *t.clear_since.get_or_insert(now);
            if now - since >= HEALTH_RECOVER_SECS {
                if t.announced {
                    out.push(HealthNote {
                        reason,
                        entered_at,
                        recovered: true,
                    });
                }
                t.entered_at = None;
                t.announced = false;
                t.clear_since = None;
            }
        }
        out
    }
}

/// Where the dispatcher reads health on its tick: the overview's rule
/// (`lodestar_api::insights::health_now`). `None` while it can't tell.
pub trait HealthSource: Send + Sync {
    fn health(&self) -> lodestar_integrations::BoxFuture<'_, Option<HealthNow>>;
}

/// Health as the overview reads it, from the API's state.
pub struct ApiHealth(pub lodestar_api::ApiState);

impl HealthSource for ApiHealth {
    fn health(&self) -> lodestar_integrations::BoxFuture<'_, Option<HealthNow>> {
        Box::pin(lodestar_api::insights::health_now(&self.0))
    }
}

/// A digest's period (§10.9.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Period {
    Daily,
    Weekly,
}

impl Period {
    fn as_str(self) -> &'static str {
        match self {
            Period::Daily => "daily",
            Period::Weekly => "weekly",
        }
    }
}

impl From<Period> for lodestar_api::DigestPeriod {
    fn from(p: Period) -> Self {
        match p {
            Period::Daily => lodestar_api::DigestPeriod::Daily,
            Period::Weekly => lodestar_api::DigestPeriod::Weekly,
        }
    }
}

/// When the digest goes out: `hour`:00 local time, every day or on `day`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DigestSchedule {
    pub period: Period,
    pub hour: u8,
    pub day: Weekday,
}

impl DigestSchedule {
    /// The schedule Settings sets; none while the digest is off.
    pub fn of(i: &Insights) -> Option<DigestSchedule> {
        let period = match i.digest {
            insights_settings::Digest::Off => return None,
            insights_settings::Digest::Daily => Period::Daily,
            insights_settings::Digest::Weekly => Period::Weekly,
        };
        Some(DigestSchedule {
            period,
            hour: i.digest_hour.min(23),
            day: i.digest_day,
        })
    }

    /// The last moment at or before `now` that the digest fell due: the
    /// local date's `hour`:00, on `day` when weekly. An hour a DST gap
    /// skips is the transition itself (the first moment the clock reads
    /// past it); an hour that repeats is its first pass (jiff's
    /// `compatible`, as the install window). Two dates back for daily and
    /// eight for weekly always find one, a skipped hour included.
    pub fn latest_due(&self, now: i64, tz: &TimeZone) -> Option<i64> {
        let mut date = jiff::Timestamp::from_second(now)
            .ok()?
            .to_zoned(tz.clone())
            .date();
        let (dates, day) = match self.period {
            Period::Daily => (2, None),
            Period::Weekly => (8, Some(civil_weekday(self.day))),
        };
        for _ in 0..dates {
            if day.is_none_or(|d| date.weekday() == d)
                && let Ok(at) = tz
                    .to_ambiguous_zoned(date.at(self.hour as i8, 0, 0, 0))
                    .compatible()
            {
                let t = at.timestamp().as_second();
                if t <= now {
                    return Some(t);
                }
            }
            date = date.yesterday().ok()?;
        }
        None
    }
}

fn civil_weekday(d: Weekday) -> jiff::civil::Weekday {
    use jiff::civil::Weekday as W;
    match d {
        Weekday::Mon => W::Monday,
        Weekday::Tue => W::Tuesday,
        Weekday::Wed => W::Wednesday,
        Weekday::Thu => W::Thursday,
        Weekday::Fri => W::Friday,
        Weekday::Sat => W::Saturday,
        Weekday::Sun => W::Sunday,
    }
}

/// Which digest to claim, tick by tick: only the latest that fell due,
/// once. A schedule changed while running (turned on, a new hour) counts
/// from the change, so turning it on at 10:00 doesn't send 03:00's. At a
/// start there's nothing to count from: the latest missed period is sent
/// once (the store's key keeps it once across restarts).
#[derive(Debug, Default)]
pub struct DigestClock {
    /// The schedule seen last; none before the first tick.
    seen: Option<Option<DigestSchedule>>,
    /// Due times at or before this fell due under an older schedule.
    floor: Option<i64>,
    /// The latest due time claimed.
    claimed: Option<i64>,
}

impl DigestClock {
    /// The period to claim at `now`, if one is due and not claimed yet.
    pub fn due(
        &mut self,
        schedule: Option<DigestSchedule>,
        now: i64,
        tz: &TimeZone,
    ) -> Option<(Period, i64)> {
        let due = schedule.and_then(|s| s.latest_due(now, tz));
        // The clock went back past what was counted (it was ahead, and was
        // put right): count from now instead, so nothing at or before now
        // is sent and nothing later is held back.
        if self.claimed.is_some_and(|c| c > now) || self.floor.is_some_and(|f| f > now) {
            self.claimed = None;
            self.floor = due;
        }
        if self.seen.is_some_and(|seen| seen != schedule) {
            self.floor = due;
            self.claimed = None;
        }
        self.seen = Some(schedule);
        let (schedule, due) = (schedule?, due?);
        // Never one at or before the last claimed: a clock set back doesn't
        // reach an older period.
        if self.floor.is_some_and(|f| due <= f) || self.claimed.is_some_and(|c| due <= c) {
            return None;
        }
        Some((schedule.period, due))
    }

    /// `due` was claimed: neither it nor an older one again while running.
    pub fn claimed(&mut self, due: i64) {
        self.claimed = self.claimed.max(Some(due));
    }
}

/// The channels the digest goes to: `digest_channels` that are
/// notification channels (the RSS feed isn't one yet), none while it's
/// off.
fn digest_route(i: &Insights, settings: &Notifications) -> Vec<Channel> {
    if i.digest == insights_settings::Digest::Off {
        return Vec::new();
    }
    let channels: Vec<Channel> = i
        .digest_channels
        .iter()
        .filter_map(|c| match c {
            DigestChannel::Email => Some(Channel::Email),
            DigestChannel::Ntfy => Some(Channel::Ntfy),
            DigestChannel::Discord => Some(Channel::Discord),
            DigestChannel::Rss => None,
        })
        .collect();
    routed(&channels, settings)
}

/// Where the digest is read and rendered when one is sent.
pub trait DigestSource: Send + Sync {
    fn digest(
        &self,
        period: Period,
    ) -> lodestar_integrations::BoxFuture<'_, Option<lodestar_api::Digest>>;
}

/// The digest of the running API: Insights' rollups, rendered
/// (`lodestar_api::digest`).
pub struct ApiDigest(pub lodestar_api::ApiState);

impl DigestSource for ApiDigest {
    fn digest(
        &self,
        period: Period,
    ) -> lodestar_integrations::BoxFuture<'_, Option<lodestar_api::Digest>> {
        Box::pin(async move { lodestar_api::digest(&self.0, period.into()).await.ok() })
    }
}

/// The code a channel has in the delivery table (the saved search's
/// channel bits).
fn code(c: Channel) -> u8 {
    match c {
        Channel::Webhook => 1,
        Channel::Ntfy => 2,
        Channel::Discord => 4,
        Channel::Email => 8,
    }
}

/// Every channel, in the order [`DispatchStats`] counts them.
pub const CHANNELS: [Channel; 4] = [
    Channel::Webhook,
    Channel::Ntfy,
    Channel::Discord,
    Channel::Email,
];

fn channel_of(code: u8) -> Option<Channel> {
    CHANNELS.into_iter().find(|&c| self::code(c) == code)
}

/// The channels `route` sends to now: a webhook only once it has a
/// signing secret (X-notify-dispatch-b), so nothing goes out unsigned.
fn routed(route: &[Channel], settings: &Notifications) -> Vec<Channel> {
    let signed = !settings.webhook_secret.is_empty();
    let mut out: Vec<Channel> = route
        .iter()
        .copied()
        .filter(|c| *c != Channel::Webhook || signed)
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// Builds each channel's sender from Settings; tests give their own.
pub trait Senders: Send + Sync {
    fn sender(&self, settings: &Notifications, channel: Channel) -> Option<Box<dyn Notifier>>;
}

/// The senders Settings describes.
#[derive(Debug, Default)]
pub struct FromSettings;

impl Senders for FromSettings {
    fn sender(&self, settings: &Notifications, channel: Channel) -> Option<Box<dyn Notifier>> {
        // Never an unsigned webhook (X-notify-dispatch-b); Send test builds
        // its own sender.
        if channel == Channel::Webhook && settings.webhook_secret.is_empty() {
            return None;
        }
        // A value a sender refuses was refused at save; one that slipped
        // through (an older store) skips the channel.
        settings.build_sender(channel).ok().flatten()
    }
}

/// Everything the dispatcher works with.
pub struct Dispatcher {
    store: Arc<Mutex<Store>>,
    notifications: watch::Receiver<Notifications>,
    updates: watch::Receiver<Updates>,
    adult: AdultVisibility,
    senders: Arc<dyn Senders>,
    pub metrics: Arc<IntegrationMetrics>,
    pub stats: Arc<DispatchStats>,
    config: DispatchConfig,
    /// Builds that failed in a row, by delivery: one that keeps failing is
    /// given up rather than tried on every pass.
    build_errors: Mutex<std::collections::HashMap<(String, u8), u32>>,
    /// Where health is read on its tick; none, no health notifications.
    health: Option<Arc<dyn HealthSource>>,
    /// Where the digest is rendered, and its settings; none, no digest.
    digest: Option<(Arc<dyn DigestSource>, watch::Receiver<Insights>)>,
    /// The digest last rendered, shared by its channels.
    rendered: Arc<tokio::sync::Mutex<BTreeMap<String, RenderedDigest>>>,
}

/// One digest key's render, shared by its channels, so each gets the
/// same numbers and a slow Insights is waited on once. A failed render is
/// tried again after [`DispatchConfig::digest_retry`], whichever channel
/// asks.
#[derive(Debug, Default)]
struct RenderedDigest {
    digest: Option<lodestar_api::Digest>,
    failed_at: Option<tokio::time::Instant>,
    /// The render under way, and its "done" flag to wait on. Insights
    /// reads in a blocking task, which a timed-out wait doesn't stop, so
    /// none is started beside it: a hung Insights holds one task, never a
    /// pile of them. The task writes its result here itself.
    running: Option<(JoinHandle<()>, watch::Receiver<bool>)>,
}

/// Digest keys whose render state is kept; past this, those with no
/// render under way are dropped (only the latest period is ever sent).
const RENDERS_KEPT: usize = 4;

/// What a delivery turned out to send.
enum Built {
    Ready(Notification),
    /// Nothing left to send (see [`build`]).
    Empty,
    /// The store couldn't be read: tried again, up to [`BUILD_TRIES`].
    Unreadable,
    /// Not yet (a digest that couldn't be rendered): a later pass tries it.
    Later,
    /// Given up (a digest still not rendered long after it fell due).
    GiveUp,
}

/// The dispatcher's handles: its wake for the percolator and its inbox
/// for the update engine.
#[derive(Debug, Clone)]
pub struct Wiring {
    pub wake: Arc<Notify>,
    pub inbox: Inbox,
}

impl Dispatcher {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        store: Store,
        notifications: watch::Receiver<Notifications>,
        updates: watch::Receiver<Updates>,
        adult: AdultVisibility,
        senders: Arc<dyn Senders>,
        config: DispatchConfig,
    ) -> Dispatcher {
        Dispatcher {
            store: Arc::new(Mutex::new(store)),
            notifications,
            updates,
            adult,
            senders,
            metrics: Arc::new(IntegrationMetrics::default()),
            stats: Arc::new(DispatchStats::default()),
            config,
            build_errors: Mutex::default(),
            health: None,
            digest: None,
            rendered: Arc::default(),
        }
    }

    /// Reads health from `source` every [`DispatchConfig::health_tick`],
    /// for `route_health`.
    pub fn with_health(mut self, source: Arc<dyn HealthSource>) -> Dispatcher {
        self.health = Some(source);
        self
    }

    /// Sends the digest Insights' settings schedule, rendered by `source`,
    /// checked every [`DispatchConfig::digest_tick`].
    pub fn with_digest(
        mut self,
        source: Arc<dyn DigestSource>,
        insights: watch::Receiver<Insights>,
    ) -> Dispatcher {
        self.digest = Some((source, insights));
        self
    }

    /// Starts the dispatcher; it stops when `stopped` turns true.
    pub fn spawn(self, stopped: watch::Receiver<bool>) -> (Wiring, JoinHandle<()>) {
        let (tx, rx) = mpsc::channel(INBOX);
        let wake = Arc::new(Notify::new());
        let wiring = Wiring {
            wake: wake.clone(),
            inbox: Inbox {
                tx,
                stats: self.stats.clone(),
            },
        };
        let me = Arc::new(self);
        let task = tokio::spawn(async move {
            if *stopped.borrow() {
                return;
            }
            let mut resend: BTreeMap<u8, Vec<PendingDelivery>> = BTreeMap::new();
            for p in me.recover().await {
                resend.entry(p.channel).or_default().push(p);
            }
            // A worker per channel, each with its own wake: a channel that
            // hangs holds up only its own messages, never the claims or
            // another channel's sends.
            let mut workers = tokio::task::JoinSet::new();
            let mut wakes = Vec::new();
            for channel in CHANNELS {
                let channel = code(channel);
                let own = Arc::new(Notify::new());
                wakes.push(own.clone());
                let rows = resend.remove(&channel).unwrap_or_default();
                workers.spawn(me.clone().work(channel, rows, own, stopped.clone()));
            }
            // Update events on their own task too: a slow send never leaves
            // the inbox full, and the inbox closing never stops alerts.
            let notes = tokio::spawn(me.clone().take_notes(rx, wake.clone(), stopped.clone()));
            me.run(&wake, &wakes, &stopped).await;
            let _ = notes.await;
            while workers.join_next().await.is_some() {}
        });
        (wiring, task)
    }

    /// Claims new alerts and prunes, and wakes every channel's worker after
    /// each claim. Never sends, so a send never holds it up.
    async fn run(&self, wake: &Notify, workers: &[Arc<Notify>], stopped: &watch::Receiver<bool>) {
        let mut stop = stopped.clone();
        let mut next_prune = tokio::time::Instant::now();
        let mut next_health = tokio::time::Instant::now() + self.config.health_tick;
        // A start is treated as a resume: the writer may not have flushed yet.
        let mut watch = HealthWatch::starting(crate::unix_now(), self.config.health_grace_secs);
        // Notes the store refused, tried again each tick.
        let mut unclaimed: Vec<HealthNote> = Vec::new();
        // At once at a start, so a missed digest is caught up.
        let mut next_digest = tokio::time::Instant::now();
        let mut clock = DigestClock::default();
        loop {
            if *stop.borrow() {
                return;
            }
            if tokio::time::Instant::now() >= next_prune {
                next_prune = tokio::time::Instant::now() + self.config.prune_every;
                self.prune().await;
            }
            if tokio::time::Instant::now() >= next_health {
                next_health = tokio::time::Instant::now() + self.config.health_tick;
                if let Some(source) = &self.health {
                    let health = tokio::time::timeout(self.config.health_timeout, source.health())
                        .await
                        .ok()
                        .flatten();
                    let mut notes = std::mem::take(&mut unclaimed);
                    notes.extend(watch.observe(health.as_ref(), crate::unix_now()));
                    for note in notes {
                        if !self.claim_health(note).await && unclaimed.len() < UNCLAIMED_MAX {
                            unclaimed.push(note);
                        }
                    }
                }
            }
            if tokio::time::Instant::now() >= next_digest {
                next_digest = tokio::time::Instant::now() + self.config.digest_tick;
                self.claim_digest(&mut clock).await;
            }
            let more = self.claim_alerts().await;
            for w in workers {
                w.notify_one();
            }
            if more {
                // A backlog: the next batches after a look at the stop.
                tokio::task::yield_now().await;
                continue;
            }
            tokio::select! {
                biased;
                _ = stop.wait_for(|s| *s) => return,
                () = wake.notified() => {}
                () = tokio::time::sleep(self.config.poll) => {}
                () = tokio::time::sleep_until(next_prune) => {}
                () = tokio::time::sleep_until(next_health) => {}
                () = tokio::time::sleep_until(next_digest) => {}
            }
        }
    }

    /// One channel's worker: sends the rows the start's recovery gave it,
    /// then whatever is claimed for its channel, each time it's woken or
    /// the poll comes round. Ends at a stop (a send under way gets the
    /// stop deadline).
    async fn work(
        self: Arc<Self>,
        channel: u8,
        resend: Vec<PendingDelivery>,
        wake: Arc<Notify>,
        mut stopped: watch::Receiver<bool>,
    ) {
        for p in resend {
            if !self.send_one(p, &stopped).await {
                return;
            }
        }
        loop {
            if !self.send_channel(channel, &stopped).await {
                return;
            }
            tokio::select! {
                biased;
                _ = stopped.wait_for(|s| *s) => return,
                () = wake.notified() => {}
                () = tokio::time::sleep(self.config.poll) => {}
            }
        }
    }

    /// Claims each update event that comes in, then wakes the claimer (which
    /// wakes the workers). Ends at a stop, or when the inbox closes (alerts
    /// go on).
    async fn take_notes(
        self: Arc<Self>,
        mut rx: mpsc::Receiver<UpdateNote>,
        wake: Arc<Notify>,
        mut stopped: watch::Receiver<bool>,
    ) {
        loop {
            let note = tokio::select! {
                biased;
                _ = stopped.wait_for(|s| *s) => return,
                note = rx.recv() => note,
            };
            let Some(note) = note else { return };
            self.claim_update(note).await;
            wake.notify_one();
        }
    }

    async fn blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Store) -> T + Send + 'static,
    ) -> Option<T> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || {
            let mut store = store.lock().unwrap_or_else(PoisonError::into_inner);
            f(&mut store)
        })
        .await
        .ok()
    }

    /// At start: deliveries a stop or crash left pending after their send
    /// began ([`Store::notify_recover`]). One begun once is returned, to
    /// send once more; one begun twice, or too old, is given up. A running
    /// dispatcher sends only deliveries never begun
    /// ([`Store::notify_unbegun`]), so a send whose record couldn't be
    /// written waits for the next start, never repeats.
    async fn recover(&self) -> Vec<PendingDelivery> {
        let stale_before = crate::unix_now() - self.config.stale_after_secs;
        let Some(Ok((stale, resend))) = self
            .blocking(move |store| {
                store.notify_recover(stale_before, RESEND_MAX, crate::unix_now())
            })
            .await
        else {
            return Vec::new();
        };
        self.stats.stale.fetch_add(stale as u64, Ordering::Relaxed);
        resend
    }

    async fn prune(&self) {
        let before = crate::unix_now() - RETENTION_SECS;
        self.blocking(move |store| {
            let _ = store.notify_prune(before, MAX_ROWS);
        })
        .await;
    }

    /// Claims a delivery per routed channel for each saved search's new
    /// alerts and moves the cursor past them, a batch per transaction
    /// ([`Store::notify_claim_alerts`]), [`CLAIM_BATCHES`] batches at most
    /// per call so a stop is never kept waiting on a backlog. True when
    /// there may be more.
    async fn claim_alerts(&self) -> bool {
        let route = {
            let n = self.notifications.borrow();
            routed(&n.route_alerts, &n)
        };
        let batch = self.config.batch;
        self.blocking(move |store| {
            let claims = |alerts: &[AlertToNotify]| {
                let mut by_search: BTreeMap<i64, (i64, Vec<i64>)> = BTreeMap::new();
                for a in alerts {
                    let e = by_search.entry(a.saved_search_id).or_default();
                    e.0 = e.0.max(a.id);
                    e.1.push(a.torrent_id);
                }
                let mut out = Vec::new();
                for (search, (last, torrent_ids)) in by_search {
                    let key = format!("alert:{search}:{last}");
                    let payload = Payload::Alert {
                        saved_search_id: search,
                        torrent_ids,
                    };
                    let Ok(bytes) = serde_json::to_vec(&payload) else {
                        continue;
                    };
                    for &channel in &route {
                        out.push((key.clone(), code(channel), bytes.clone()));
                    }
                }
                out
            };
            for _ in 0..CLAIM_BATCHES {
                if !matches!(
                    store.notify_claim_alerts(batch, crate::unix_now(), claims),
                    Ok(true)
                ) {
                    return false;
                }
            }
            true
        })
        .await
        .unwrap_or(false)
    }

    /// Claims a health note on each routed channel. False when the store
    /// refused, so it's tried again next tick (the keys are idempotent). A
    /// recovery is claimed only where its outage was: no "saving again"
    /// with nothing before it.
    async fn claim_health(&self, note: HealthNote) -> bool {
        let route = {
            let n = self.notifications.borrow();
            routed(&n.route_health, &n)
        };
        let key = note.key();
        let entry = HealthNote {
            recovered: false,
            ..note
        }
        .key();
        let Ok(bytes) = serde_json::to_vec(&Payload::Health(note)) else {
            return true;
        };
        self.blocking(move |store| {
            let now = crate::unix_now();
            for &channel in &route {
                if note.recovered {
                    match store.notify_state(&entry, code(channel)) {
                        Ok(Some(_)) => {}
                        Ok(None) => continue,
                        Err(_) => return false,
                    }
                }
                if store
                    .notify_claim(&key, code(channel), &bytes, now)
                    .is_err()
                {
                    return false;
                }
            }
            true
        })
        .await
        .unwrap_or(false)
    }

    /// Claims the digest that fell due, once, on each channel it goes to
    /// (`digest:<period>:<due>`). One the store refused is tried again
    /// next tick (the key is idempotent).
    async fn claim_digest(&self, clock: &mut DigestClock) {
        let Some((_, insights)) = &self.digest else {
            return;
        };
        let (schedule, route) = {
            let i = insights.borrow();
            let n = self.notifications.borrow();
            (DigestSchedule::of(&i), digest_route(&i, &n))
        };
        let Some((period, due)) = clock.due(schedule, crate::unix_now(), &self.config.zone) else {
            return;
        };
        let key = format!("digest:{}:{due}", period.as_str());
        let Ok(bytes) = serde_json::to_vec(&Payload::Digest { period, due }) else {
            return;
        };
        let claimed = self
            .blocking(move |store| {
                let now = crate::unix_now();
                route
                    .iter()
                    .all(|&c| store.notify_claim(&key, code(c), &bytes, now).is_ok())
            })
            .await
            .unwrap_or(false);
        if claimed {
            clock.claimed(due);
        }
    }

    async fn claim_update(&self, note: UpdateNote) {
        if !note.wanted(&self.updates.borrow()) {
            return;
        }
        let route = {
            let n = self.notifications.borrow();
            routed(&n.route_updates, &n)
        };
        let once = note.once(crate::unix_now());
        let kind = note.kind();
        let key = format!("update:{kind}:{once}");
        let Ok(bytes) = serde_json::to_vec(&Payload::Update(note)) else {
            return;
        };
        let claims: Vec<(String, u8, Vec<u8>)> = route
            .iter()
            .map(|&c| (key.clone(), code(c), bytes.clone()))
            .collect();
        self.blocking(move |store| {
            let _ = store.notify_claim_update(kind, &once, &claims, crate::unix_now());
        })
        .await;
    }

    /// Sends every delivery of `channel` never begun. False when a stop
    /// cut a send short.
    async fn send_channel(&self, channel: u8, stopped: &watch::Receiver<bool>) -> bool {
        // Each row once per pass: one whose record couldn't be written
        // (a busy store) waits for the next pass instead of going round.
        let mut seen = std::collections::HashSet::new();
        loop {
            if *stopped.borrow() {
                return false;
            }
            let Some(Ok(pending)) = self
                .blocking(move |store| store.notify_unbegun(Some(channel), 32))
                .await
            else {
                return true;
            };
            let fresh: Vec<PendingDelivery> = pending
                .into_iter()
                .filter(|p| seen.insert(p.key.clone()))
                .collect();
            if fresh.is_empty() {
                return true;
            }
            for p in fresh {
                if !self.send_one(p, stopped).await {
                    return false;
                }
            }
        }
    }

    /// Builds and sends one delivery and records how it ended. False when
    /// a stop cut it short (it stays pending).
    /// Whether `p`'s channel is on its route now (alerts, updates, health
    /// or, from `digest`, the digest).
    fn still_routed(p: &PendingDelivery, settings: &Notifications, digest: &[Channel]) -> bool {
        let Ok(payload) = serde_json::from_slice::<Payload>(&p.payload) else {
            // Built empty further on.
            return true;
        };
        let route = match payload {
            Payload::Alert { .. } => &settings.route_alerts,
            Payload::Update(_) => &settings.route_updates,
            Payload::Health(_) => &settings.route_health,
            Payload::Digest { .. } => return digest.iter().any(|&c| code(c) == p.channel),
        };
        routed(route, settings)
            .into_iter()
            .any(|c| code(c) == p.channel)
    }

    /// Counts a failed build of `(key, channel)`; true once it has failed
    /// [`BUILD_TRIES`] times in a row, to give it up.
    fn build_failed(&self, key: &str, channel: u8) -> bool {
        let mut errors = self
            .build_errors
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let n = errors.entry((key.to_owned(), channel)).or_default();
        *n += 1;
        if *n >= BUILD_TRIES {
            errors.remove(&(key.to_owned(), channel));
            return true;
        }
        false
    }

    fn build_ok(&self, key: &str, channel: u8) {
        let mut errors = self
            .build_errors
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !errors.is_empty() {
            errors.remove(&(key.to_owned(), channel));
        }
    }

    /// Starts rendering `key`'s digest on its own task, which writes the
    /// result (or the failure's time) into [`Dispatcher::rendered`] and
    /// then raises its flag.
    fn start_render(
        &self,
        source: Arc<dyn DigestSource>,
        period: Period,
        key: String,
    ) -> (JoinHandle<()>, watch::Receiver<bool>) {
        let (raise, done) = watch::channel(false);
        let renders = self.rendered.clone();
        let task = tokio::spawn(async move {
            let rendered = source.digest(period).await;
            if let Some(cache) = renders.lock().await.get_mut(&key) {
                cache.running = None;
                match rendered {
                    Some(d) => cache.digest = Some(d),
                    None => cache.failed_at = Some(tokio::time::Instant::now()),
                }
            }
            let _ = raise.send(true);
        });
        (task, done)
    }

    /// What `p` sends: a digest rendered from Insights' rollups (it names
    /// no torrent, §18.7), anything else built from the store.
    async fn notification(&self, p: PendingDelivery, adult: bool) -> Built {
        if let Ok(Payload::Digest { period, due }) = serde_json::from_slice::<Payload>(&p.payload) {
            let Some((source, _)) = &self.digest else {
                return Built::Empty;
            };
            let key = p.key.clone();
            // What to wait on, decided under the lock; the wait is outside
            // it, so no channel holds up another.
            let waiter = {
                let mut renders = self.rendered.lock().await;
                if renders.len() >= RENDERS_KEPT && !renders.contains_key(&key) {
                    renders
                        .retain(|_, r| r.running.as_ref().is_some_and(|(h, _)| !h.is_finished()));
                }
                let cache = renders.entry(key.clone()).or_default();
                // Ended without writing its result: it panicked.
                if cache.running.as_ref().is_some_and(|(h, _)| h.is_finished()) {
                    cache.running = None;
                    cache.failed_at = Some(tokio::time::Instant::now());
                }
                let due = cache.digest.is_none()
                    && cache
                        .failed_at
                        .is_none_or(|t| t.elapsed() >= self.config.digest_retry);
                if due && cache.running.is_none() {
                    cache.running = Some(self.start_render(source.clone(), period, key.clone()));
                }
                due.then(|| cache.running.as_ref().map(|(_, done)| done.clone()))
                    .flatten()
            };
            if let Some(mut done) = waiter
                && tokio::time::timeout(self.config.digest_timeout, done.wait_for(|d| *d))
                    .await
                    .is_err()
            {
                // Still running past its wait: spaced like a failure, so
                // later passes look at it without waiting again.
                if let Some(cache) = self.rendered.lock().await.get_mut(&key)
                    && cache.digest.is_none()
                {
                    cache.failed_at = Some(tokio::time::Instant::now());
                }
            }
            let renders = self.rendered.lock().await;
            let cache = renders.get(&key);
            let Some(d) = cache.and_then(|c| c.digest.as_ref()) else {
                return if crate::unix_now() - due > DIGEST_GIVE_UP_SECS {
                    Built::GiveUp
                } else {
                    Built::Later
                };
            };
            let id = delivery_id(&p.key, p.channel);
            let mut n = Notification::with_id(
                &id,
                NotificationKind::Digest,
                d.subject.clone(),
                d.text.clone(),
            );
            n.html = Some(d.mail_html.clone());
            return Built::Ready(n);
        }
        match self.blocking(move |store| build(store, &p, adult)).await {
            Some(Ok(Some(n))) => Built::Ready(n),
            Some(Ok(None)) => Built::Empty,
            Some(Err(_)) | None => Built::Unreadable,
        }
    }

    async fn send_one(&self, p: PendingDelivery, stopped: &watch::Receiver<bool>) -> bool {
        let (key, channel) = (p.key.clone(), p.channel);
        let mark = |state: DeliveryState| {
            let key = key.clone();
            self.blocking(move |store| {
                let _ = store.notify_mark(&key, channel, state, crate::unix_now());
            })
        };
        // A stop starts no new send: this row waits for the next start.
        if *stopped.borrow() {
            return false;
        }
        // Sent once already and sent again once since: never a third time.
        if p.attempts >= 2 {
            self.stats.stale.fetch_add(1, Ordering::Relaxed);
            mark(DeliveryState::Failed).await;
            return true;
        }
        // One snapshot of the settings for the route check and the sender,
        // so a save between them (a new webhook address clears its secret)
        // can't build an unsigned sender past a signed check.
        let settings = self.notifications.borrow().clone();
        let digest = self
            .digest
            .as_ref()
            .map(|(_, i)| digest_route(&i.borrow(), &settings))
            .unwrap_or_default();
        // Routed when claimed, but its channel may have been taken off the
        // route since: then it isn't sent.
        if !Dispatcher::still_routed(&p, &settings, &digest) {
            self.stats.empty.fetch_add(1, Ordering::Relaxed);
            mark(DeliveryState::Empty).await;
            return true;
        }
        let Some(sender) = channel_of(channel).and_then(|c| self.senders.sender(&settings, c))
        else {
            self.stats.unset.fetch_add(1, Ordering::Relaxed);
            mark(DeliveryState::Failed).await;
            return true;
        };
        let adult = self.adult.shown();
        // A stop while it's built (a slow digest render) ends the wait.
        let built = {
            let mut stop = stopped.clone();
            tokio::select! {
                biased;
                _ = stop.wait_for(|s| *s) => return false,
                built = self.notification(p, adult) => built,
            }
        };
        let notification = match built {
            Built::Ready(notification) => notification,
            Built::Empty => {
                self.stats.empty.fetch_add(1, Ordering::Relaxed);
                mark(DeliveryState::Empty).await;
                return true;
            }
            // The store couldn't be read: it stays pending for a later
            // pass, and is given up after BUILD_TRIES such passes in a row.
            Built::Unreadable => {
                if self.build_failed(&key, channel) {
                    self.stats.stale.fetch_add(1, Ordering::Relaxed);
                    mark(DeliveryState::Failed).await;
                }
                return true;
            }
            Built::Later => return true,
            Built::GiveUp => {
                self.stats.stale.fetch_add(1, Ordering::Relaxed);
                mark(DeliveryState::Failed).await;
                return true;
            }
        };
        self.build_ok(&key, channel);
        // A stop while it was built starts no send.
        if *stopped.borrow() {
            return false;
        }
        // Counted as begun before it starts: a crash from here on sends it
        // once more at most.
        let begun = {
            let key = key.clone();
            self.blocking(move |store| store.notify_begin(&key, channel))
                .await
        };
        if !matches!(begun, Some(Ok(_))) {
            return true;
        }
        let mut stop = stopped.clone();
        let deadline = self.config.stop_deadline;
        let outcome = tokio::select! {
            outcome = deliver(sender.as_ref(), &notification, &self.config.retry) => outcome,
            () = async {
                let _ = stop.wait_for(|s| *s).await;
                tokio::time::sleep(deadline).await;
            } => return false,
        };
        self.metrics.record_delivery(&outcome);
        self.stats.record(channel, &outcome);
        mark(if outcome.result.is_ok() {
            DeliveryState::Sent
        } else {
            DeliveryState::Failed
        })
        .await;
        true
    }
}

/// The notification a delivery row sends, built from the store now (the
/// served, hidden and Adult checks, and §18.7's private mapping).
/// `Ok(None)` when nothing is left to send: every item stopped being
/// shown, the saved search is gone or no longer notifies, or the payload
/// doesn't read. `Err` when the store couldn't be read.
fn build(
    store: &mut Store,
    p: &PendingDelivery,
    adult: bool,
) -> lodestar_store::Result<Option<Notification>> {
    let Ok(payload) = serde_json::from_slice::<Payload>(&p.payload) else {
        return Ok(None);
    };
    let id = delivery_id(&p.key, p.channel);
    match payload {
        Payload::Alert {
            saved_search_id,
            torrent_ids,
        } => {
            let Some(search) = store.saved_search(saved_search_id)? else {
                return Ok(None);
            };
            if !search.alert || search.paused {
                return Ok(None);
            }
            let Ok(items) = lodestar_api::alerts::notification_items(store, &torrent_ids, adult)
            else {
                return Err(lodestar_store::Error::Corrupt("notification items"));
            };
            if items.is_empty() {
                return Ok(None);
            }
            let n = items.len();
            let shared = items.iter().filter(|i| !i.private_source).count();
            let plural = if n == 1 { "" } else { "s" };
            let title = format!("{}: {n} new result{plural}", search.name);
            let body = if shared == 0 {
                format!(
                    "{n} new result{plural} from private sources, kept on this computer. \
                     Open Lodestar to see {}.",
                    if n == 1 { "it" } else { "them" }
                )
            } else {
                format!(
                    "{n} new result{plural} for the alert \u{201c}{}\u{201d}.",
                    search.name
                )
            };
            let mut notification = Notification::with_id(&id, NotificationKind::Alert, title, body);
            notification.items = items;
            Ok(Some(notification))
        }
        Payload::Update(note) => {
            let v = &note.version;
            let (title, body) = match note.what {
                UpdateWhat::Failed if note.end.is_some() => match note.end {
                    Some(EndNote::RollbackPending) => (
                        "Restart Windows to finish the rollback".to_owned(),
                        "Lodestar's rollback finishes at the next start of Windows. Until then \
                         Lodestar may not run."
                            .to_owned(),
                    ),
                    Some(EndNote::InstallRestart) => (
                        "Restart Windows to finish the update".to_owned(),
                        format!("Lodestar {v} is installed. Restart Windows to finish it."),
                    ),
                    Some(EndNote::RollbackDone) => (
                        format!("Lodestar rolled back from {v}"),
                        "The rollback you asked for is done.".to_owned(),
                    ),
                    _ => (
                        "Lodestar didn't roll back".to_owned(),
                        format!(
                            "The rollback didn't happen, and nothing was changed. Lodestar stays on \
                             {v}. See Settings \u{2192} Updates."
                        ),
                    ),
                },
                UpdateWhat::Available => (
                    format!("Lodestar {v} is available"),
                    "A new version is ready to install. See Settings \u{2192} Updates.".to_owned(),
                ),
                UpdateWhat::Installed => (
                    format!("Lodestar updated to {v}"),
                    "The update finished and Lodestar is running the new version.".to_owned(),
                ),
                UpdateWhat::Failed => (
                    format!("Lodestar couldn't update to {v}"),
                    "The update didn't finish, and Lodestar kept the version it had. \
                     See Settings \u{2192} Updates."
                        .to_owned(),
                ),
            };
            Ok(Some(Notification::with_id(
                &id,
                NotificationKind::Update,
                title,
                body,
            )))
        }
        // Rendered by the dispatcher, never from the store.
        Payload::Digest { .. } => Ok(None),
        Payload::Health(note) => {
            let (title, body) = match (note.reason, note.recovered) {
                (HealthReason::WriterStalled, false) => (
                    "Lodestar has stopped saving",
                    "Nothing new has been saved for over two minutes. \
                     Open Lodestar \u{2192} Insights to see why.",
                ),
                (HealthReason::WriterStalled, true) => (
                    "Lodestar is saving again",
                    "New torrents are being saved again.",
                ),
                (HealthReason::IndexLag, false) => (
                    "Lodestar's search is behind",
                    "New torrents are taking more than 30 seconds to show up in search. \
                     Open Lodestar \u{2192} Insights to see why.",
                ),
                (HealthReason::IndexLag, true) => (
                    "Lodestar's search has caught up",
                    "New torrents show up in search again within seconds.",
                ),
            };
            Ok(Some(Notification::with_id(
                &id,
                NotificationKind::Health,
                title,
                body,
            )))
        }
    }
}

/// The id a delivery is sent with, the same every time it's sent:
/// receivers can drop a copy (`X-Lodestar-Delivery`, `Message-ID`).
fn delivery_id(key: &str, channel: u8) -> String {
    let digest = Sha256::digest(format!("{key}\n{channel}").as_bytes());
    digest[..16].iter().map(|b| format!("{b:02x}")).collect()
}

impl DispatchStats {
    fn record(&self, channel: u8, outcome: &DeliveryOutcome) {
        let Some(at) = CHANNELS.iter().position(|&c| code(c) == channel) else {
            return;
        };
        let counter = if outcome.result.is_ok() {
            &self.delivered[at]
        } else {
            &self.failed[at]
        };
        counter.fetch_add(1, Ordering::Relaxed);
        self.retries.fetch_add(
            u64::from(outcome.attempts.saturating_sub(1)),
            Ordering::Relaxed,
        );
    }
}

/// The running dispatcher's counters, for `/metrics`; `None` while none
/// runs (fixture mode, or before the start).
static PUBLISHED: Mutex<Option<Arc<DispatchStats>>> = Mutex::new(None);

/// Sets (or clears) the counters `/metrics` renders.
pub fn publish(stats: Option<Arc<DispatchStats>>) {
    *PUBLISHED.lock().unwrap_or_else(PoisonError::into_inner) = stats;
}

/// The counters `/metrics` renders, if a dispatcher runs.
pub fn published() -> Option<Arc<DispatchStats>> {
    PUBLISHED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// The running dispatcher's inbox for update events; `None` while none
/// runs.
static UPDATE_INBOX: Mutex<Option<Inbox>> = Mutex::new(None);

/// Wires update events into `inbox` (and clears that when `inbox` is
/// `None`).
pub fn tee_updates(inbox: Option<Inbox>) {
    *UPDATE_INBOX.lock().unwrap_or_else(PoisonError::into_inner) = inbox;
}

/// Hands an update event to the dispatcher, if one runs. Each publisher of
/// update events calls it before the hub: the Unix engine
/// (`update::engine`) and Windows' notifier (`update::windows::check`).
/// Never blocks: a full inbox counts the event and drops it.
pub fn offer_update(e: &UpdatesEvent) {
    let inbox = UPDATE_INBOX
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    if let Some(inbox) = inbox {
        inbox.offer(e);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use lodestar_integrations::BoxFuture;
    use lodestar_integrations::notify::{
        AttemptError, DeliveryError, discord::Discord, email, ntfy::Ntfy, webhook::Webhook,
    };
    use lodestar_store::{NewTorrent, SavedSearchInput, SourceId, StoreConfig, flags};

    use super::*;

    const NOW: i64 = 1_700_000_100;

    /// How a fake channel answers.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Answer {
        Ok,
        Fail,
        /// Never answers, as a server that hangs.
        Stall,
    }

    /// Every notification sent, by channel.
    type Sent = Arc<Mutex<Vec<(Channel, Notification)>>>;

    #[derive(Debug)]
    struct Fake {
        channel: Channel,
        answer: Answer,
        sent: Sent,
        /// Each attempt waits for a permit, when set.
        gate: Option<Arc<tokio::sync::Semaphore>>,
    }

    impl Notifier for Fake {
        fn channel(&self) -> lodestar_integrations::notify::Channel {
            lodestar_integrations::notify::Channel::Webhook
        }

        fn attempt<'a>(&'a self, n: &'a Notification) -> BoxFuture<'a, Result<(), AttemptError>> {
            Box::pin(async move {
                self.sent.lock().unwrap().push((self.channel, n.clone()));
                if let Some(gate) = &self.gate {
                    let _ = gate.acquire().await;
                }
                match self.answer {
                    Answer::Ok => Ok(()),
                    Answer::Fail => {
                        Err(AttemptError::fatal(DeliveryError::Rejected { status: 400 }))
                    }
                    Answer::Stall => std::future::pending().await,
                }
            })
        }
    }

    /// Senders for every channel that's "set up" in `set_up`.
    struct FakeSenders {
        set_up: Vec<Channel>,
        answer: Answer,
        /// Channels that never answer, whatever `answer` says.
        stalled: Vec<Channel>,
        sent: Sent,
        gate: Option<Arc<tokio::sync::Semaphore>>,
    }

    impl Senders for FakeSenders {
        fn sender(&self, _: &Notifications, channel: Channel) -> Option<Box<dyn Notifier>> {
            self.set_up.contains(&channel).then(|| {
                let answer = if self.stalled.contains(&channel) {
                    Answer::Stall
                } else {
                    self.answer
                };
                Box::new(Fake {
                    channel,
                    answer,
                    sent: self.sent.clone(),
                    gate: self.gate.clone(),
                }) as Box<dyn Notifier>
            })
        }
    }

    fn info(name: &str) -> Vec<u8> {
        let mut raw = b"d6:lengthi2000000000e4:name".to_vec();
        raw.extend(format!("{}:{name}", name.len()).bytes());
        raw.extend(b"12:piece lengthi65536e6:pieces20:");
        raw.extend([0u8; 20]);
        raw.push(b'e');
        raw
    }

    fn add(store: &mut Store, names: &[&str]) -> Vec<i64> {
        let raws: Vec<Vec<u8>> = names.iter().map(|n| info(n)).collect();
        let infos: Vec<_> = raws
            .iter()
            .map(|r| lodestar_metainfo::Info::parse(r).unwrap())
            .collect();
        let batch: Vec<NewTorrent<'_>> = infos
            .iter()
            .zip(&raws)
            .map(|(info, raw)| NewTorrent {
                info,
                raw_info: Some(raw),
                discovered_at: NOW,
                metadata_at: NOW,
                extra_flags: 0,
                source: SourceId::new(0).unwrap(),
            })
            .collect();
        store
            .insert(&batch)
            .unwrap()
            .into_iter()
            .map(|i| i.id())
            .collect()
    }

    fn save(store: &mut Store, name: &str) -> i64 {
        let ast = serde_json::to_string(&lodestar_search::parse("show").unwrap()).unwrap();
        store
            .create_saved_search(
                &SavedSearchInput {
                    name,
                    query: "show",
                    ast: &ast,
                    sort: None,
                    alert: true,
                    rss: false,
                    channels: 0,
                    paused: false,
                },
                0,
                0,
            )
            .unwrap()
    }

    fn alert(store: &Store, search: i64, torrent: i64) {
        store
            .connection()
            .execute(
                "INSERT INTO alerts (saved_search_id, torrent_id, created_at) VALUES (?1, ?2, ?3)",
                [search, torrent, NOW],
            )
            .unwrap();
    }

    fn set_flag(store: &Store, torrent: i64, flag: i64) {
        store
            .connection()
            .execute(
                "UPDATE torrents SET flags = flags | ?1 WHERE id = ?2",
                [flag, torrent],
            )
            .unwrap();
    }

    struct Setup {
        _dir: tempfile::TempDir,
        db: std::path::PathBuf,
        search: i64,
        torrents: Vec<i64>,
    }

    /// A store with a saved search and three torrents, the dispatcher's
    /// cursor at the start.
    fn setup() -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("s.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        let search = save(&mut store, "Shows");
        let torrents = add(&mut store, &["Show.One", "Show.Two", "Show.Three"]);
        store.set_notify_alerts_through(0).unwrap();
        Setup {
            _dir: dir,
            db,
            search,
            torrents,
        }
    }

    fn store_of(s: &Setup) -> Store {
        Store::open(&s.db, StoreConfig::default()).unwrap()
    }

    fn routes(alerts: &[Channel], updates: &[Channel]) -> Notifications {
        Notifications {
            route_alerts: alerts.to_vec(),
            route_updates: updates.to_vec(),
            ..Notifications::default()
        }
    }

    fn quick() -> DispatchConfig {
        DispatchConfig {
            poll: Duration::from_millis(50),
            stop_deadline: Duration::from_millis(200),
            health_timeout: Duration::from_millis(200),
            health_grace_secs: 0,
            retry: RetryPolicy {
                max_attempts: 1,
                ..RetryPolicy::default()
            },
            ..DispatchConfig::default()
        }
    }

    struct Running {
        stop: watch::Sender<bool>,
        task: JoinHandle<()>,
        wiring: Wiring,
        stats: Arc<DispatchStats>,
    }

    fn start(
        s: &Setup,
        settings: Notifications,
        updates: Updates,
        senders: FakeSenders,
        config: DispatchConfig,
    ) -> Running {
        let d = Dispatcher::new(
            store_of(s),
            watch::channel(settings).1,
            watch::channel(updates).1,
            AdultVisibility::default(),
            Arc::new(senders),
            config,
        );
        let stats = d.stats.clone();
        let (stop, stopped) = watch::channel(false);
        let (wiring, task) = d.spawn(stopped);
        Running {
            stop,
            task,
            wiring,
            stats,
        }
    }

    async fn stop(r: Running) {
        r.stop.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(10), r.task)
            .await
            .expect("stopped in time")
            .unwrap();
    }

    /// Waits for `done` with a deadline that only stops a hang.
    async fn until(what: &str, mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "waited for {what}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn sent_to(sent: &Sent) -> Vec<Channel> {
        let mut c: Vec<Channel> = sent.lock().unwrap().iter().map(|(c, _)| *c).collect();
        c.sort_unstable();
        c
    }

    fn senders(set_up: &[Channel], answer: Answer, sent: &Sent) -> FakeSenders {
        FakeSenders {
            set_up: set_up.to_vec(),
            answer,
            stalled: Vec::new(),
            sent: sent.clone(),
            gate: None,
        }
    }

    /// A stop starts no new send: the one under way may finish within the
    /// deadline, and the rows after it wait for the next start.
    #[tokio::test]
    async fn a_stop_starts_no_new_send() {
        let s = setup();
        let mut store = store_of(&s);
        for (i, &t) in s.torrents.iter().enumerate() {
            claim_alert(&mut store, &format!("alert:queued:{i}"), s.search, t, 0);
        }
        store.set_notify_alerts_through(i64::MAX).unwrap();
        let sent = Sent::default();
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let mut fake = senders(&ALL, Answer::Ok, &sent);
        fake.gate = Some(gate.clone());
        let r = start(
            &s,
            routes(&[Channel::Ntfy], &[]),
            Updates::default(),
            fake,
            DispatchConfig {
                stop_deadline: Duration::from_secs(5),
                ..quick()
            },
        );
        until("the first send under way", || {
            sent.lock().unwrap().len() == 1
        })
        .await;
        r.stop.send(true).unwrap();
        gate.add_permits(100);
        tokio::time::timeout(Duration::from_secs(10), r.task)
            .await
            .expect("stopped in time")
            .unwrap();
        assert_eq!(
            sent.lock().unwrap().len(),
            1,
            "no send began after the stop"
        );
        let states: Vec<_> = (0..3)
            .map(|i| {
                store
                    .notify_state(&format!("alert:queued:{i}"), code(Channel::Ntfy))
                    .unwrap()
            })
            .collect();
        assert_eq!(
            states
                .iter()
                .filter(|s| **s == Some(DeliveryState::Pending))
                .count(),
            2,
            "the rest wait: {states:?}"
        );
        assert_eq!(
            store.notify_unbegun(None, 10).unwrap().len(),
            2,
            "and were never begun"
        );
    }

    /// A delivery whose build keeps failing (the store can't read it) is
    /// given up after a few passes, not tried for ever at its channel's
    /// head.
    #[tokio::test]
    async fn a_delivery_that_never_builds_is_given_up() {
        let s = setup();
        let mut store = store_of(&s);
        store.set_notify_alerts_through(i64::MAX).unwrap();
        let sent = Sent::default();
        let r = start(
            &s,
            routes(&[Channel::Ntfy], &[]),
            Updates::default(),
            senders(&ALL, Answer::Ok, &sent),
            quick(),
        );
        // Opened already: the saved search can't be read from here on.
        store
            .connection()
            .execute(
                "ALTER TABLE saved_searches RENAME TO saved_searches_gone",
                [],
            )
            .unwrap();
        claim_alert(&mut store, "alert:broken:1", s.search, s.torrents[0], 0);
        r.wiring.wake.notify_one();
        until("given up", || {
            store
                .notify_state("alert:broken:1", code(Channel::Ntfy))
                .unwrap()
                == Some(DeliveryState::Failed)
        })
        .await;
        let stats = r.stats.clone();
        stop(r).await;
        assert!(sent.lock().unwrap().is_empty());
        assert_eq!(stats.stale.load(Ordering::Relaxed), 1);
    }

    /// A channel taken off the route after a claim isn't sent the claimed
    /// delivery.
    #[tokio::test]
    async fn a_channel_taken_off_the_route_isnt_sent() {
        let s = setup();
        let mut store = store_of(&s);
        claim_alert(&mut store, "alert:unrouted:1", s.search, s.torrents[0], 0);
        store.set_notify_alerts_through(i64::MAX).unwrap();
        let sent = Sent::default();
        let r = start(
            &s,
            routes(&[Channel::Email], &[Channel::Ntfy]),
            Updates::default(),
            senders(&ALL, Answer::Ok, &sent),
            quick(),
        );
        until("marked empty", || {
            store
                .notify_state("alert:unrouted:1", code(Channel::Ntfy))
                .unwrap()
                == Some(DeliveryState::Empty)
        })
        .await;
        stop(r).await;
        assert!(sent.lock().unwrap().is_empty());
    }

    /// A backlog is claimed CLAIM_BATCHES batches per call, so a stop is
    /// looked at between them.
    #[tokio::test]
    async fn a_backlog_is_claimed_a_few_batches_at_a_time() {
        let s = setup();
        let mut store = store_of(&s);
        let searches: Vec<i64> = (0..3)
            .map(|i| save(&mut store, &format!("More {i}")))
            .chain([s.search])
            .collect();
        let mut ids = Vec::new();
        for &search in &searches {
            for &t in &s.torrents {
                alert(&store, search, t);
                ids.push(store.connection().last_insert_rowid());
            }
        }
        assert!(ids.len() > CLAIM_BATCHES);
        let d = Dispatcher::new(
            store_of(&s),
            watch::channel(routes(&[Channel::Ntfy], &[])).1,
            watch::channel(Updates::default()).1,
            AdultVisibility::default(),
            Arc::new(senders(&ALL, Answer::Ok, &Sent::default())),
            DispatchConfig {
                batch: 1,
                ..quick()
            },
        );
        assert!(d.claim_alerts().await, "more to come");
        assert_eq!(
            store.notify_alerts_through().unwrap(),
            Some(ids[CLAIM_BATCHES - 1]),
            "{CLAIM_BATCHES} batches of 1"
        );
        while d.claim_alerts().await {}
        assert_eq!(store.notify_alerts_through().unwrap(), ids.last().copied());
    }

    fn claim_alert(store: &mut Store, key: &str, search: i64, torrent: i64, begun: u32) {
        let payload = serde_json::to_vec(&Payload::Alert {
            saved_search_id: search,
            torrent_ids: vec![torrent],
        })
        .unwrap();
        store
            .notify_claim(key, code(Channel::Ntfy), &payload, crate::unix_now())
            .unwrap();
        for _ in 0..begun {
            store.notify_begin(key, code(Channel::Ntfy)).unwrap();
        }
    }

    /// A paused search's alerts aren't claimed, and one claimed before its
    /// search was paused (or its Alert turned off) is built empty.
    #[tokio::test]
    async fn a_paused_search_sends_nothing() {
        let s = setup();
        let mut store = store_of(&s);
        claim_alert(&mut store, "alert:early:1", s.search, s.torrents[0], 0);
        store
            .connection()
            .execute("UPDATE saved_searches SET paused = 1", [])
            .unwrap();
        alert(&store, s.search, s.torrents[1]);
        let sent = Sent::default();
        let r = start(
            &s,
            routes(&[Channel::Ntfy], &[]),
            Updates::default(),
            senders(&ALL, Answer::Ok, &sent),
            quick(),
        );
        r.wiring.wake.notify_one();
        until("the claimed one", || {
            store
                .notify_state("alert:early:1", code(Channel::Ntfy))
                .unwrap()
                == Some(DeliveryState::Empty)
        })
        .await;
        until("the cursor past the paused one", || {
            store.notify_alerts_through().unwrap() >= Some(1)
        })
        .await;
        stop(r).await;
        assert!(sent.lock().unwrap().is_empty());
        assert!(
            store.notify_pending(10).unwrap().is_empty(),
            "nothing claimed"
        );
    }

    /// A channel that hangs holds up only its own messages.
    #[tokio::test]
    async fn a_stalled_channel_holds_up_no_other() {
        let s = setup();
        let store = store_of(&s);
        alert(&store, s.search, s.torrents[0]);
        let sent = Sent::default();
        let mut fake = senders(&ALL, Answer::Ok, &sent);
        fake.stalled = vec![Channel::Ntfy];
        let r = start(
            &s,
            routes(&[Channel::Ntfy, Channel::Email], &[]),
            Updates::default(),
            fake,
            quick(),
        );
        r.wiring.wake.notify_one();
        until("email, while ntfy hangs", || {
            store
                .notify_state(&format!("alert:{}:1", s.search), code(Channel::Email))
                .unwrap()
                == Some(DeliveryState::Sent)
        })
        .await;
        until("ntfy's send under way", || {
            sent.lock()
                .unwrap()
                .iter()
                .any(|(c, _)| *c == Channel::Ntfy)
        })
        .await;
        // An alert that comes after the stall began still reaches email.
        alert(&store, s.search, s.torrents[1]);
        r.wiring.wake.notify_one();
        until("the later alert by email", || {
            store
                .notify_state(&format!("alert:{}:2", s.search), code(Channel::Email))
                .unwrap()
                == Some(DeliveryState::Sent)
        })
        .await;
        stop(r).await;
        assert_eq!(
            store
                .notify_state(&format!("alert:{}:1", s.search), code(Channel::Ntfy))
                .unwrap(),
            Some(DeliveryState::Pending),
            "cut off by the stop, sent at the next start"
        );
    }

    /// Results the store doesn't serve yet because B1's core gate holds
    /// them (a core change being judged again) are left out, and aren't
    /// sent later: an alert with only those is marked empty.
    #[tokio::test]
    async fn a_core_gated_result_is_left_out() {
        let s = setup();
        let mut store = store_of(&s);
        claim_alert(&mut store, "alert:gated:1", s.search, s.torrents[0], 0);
        store
            .connection()
            .execute_batch(
                "INSERT INTO settings (key, value) VALUES ('filter.core.gate', 1);
                 INSERT INTO settings (key, value) VALUES ('filter.core.gate.after', 0);",
            )
            .unwrap();
        store.set_notify_alerts_through(i64::MAX).unwrap();
        let sent = Sent::default();
        let r = start(
            &s,
            routes(&[Channel::Ntfy], &[]),
            Updates::default(),
            senders(&ALL, Answer::Ok, &sent),
            quick(),
        );
        until("marked empty", || {
            store
                .notify_state("alert:gated:1", code(Channel::Ntfy))
                .unwrap()
                == Some(DeliveryState::Empty)
        })
        .await;
        let stats = r.stats.clone();
        stop(r).await;
        assert!(sent.lock().unwrap().is_empty());
        assert_eq!(stats.empty.load(Ordering::Relaxed), 1);
    }

    /// An Adult result is left out while Adult is hidden (the default);
    /// the rest of the alert is sent.
    #[tokio::test]
    async fn an_adult_result_is_left_out_while_adult_is_hidden() {
        let s = setup();
        let mut store = store_of(&s);
        store
            .set_enrichments(&[(
                s.torrents[0],
                lodestar_store::Enriched {
                    version: lodestar_classify::ENRICHMENT_VERSION,
                    content_type: lodestar_classify::ContentType::Adult.code(),
                    junk_score: 0,
                    comp: Vec::new(),
                    data: Vec::new(),
                },
            )])
            .unwrap();
        let payload = serde_json::to_vec(&Payload::Alert {
            saved_search_id: s.search,
            torrent_ids: vec![s.torrents[0], s.torrents[1]],
        })
        .unwrap();
        store
            .notify_claim(
                "alert:adult:1",
                code(Channel::Ntfy),
                &payload,
                crate::unix_now(),
            )
            .unwrap();
        store.set_notify_alerts_through(i64::MAX).unwrap();
        let sent = Sent::default();
        let r = start(
            &s,
            routes(&[Channel::Ntfy], &[]),
            Updates::default(),
            senders(&ALL, Answer::Ok, &sent),
            quick(),
        );
        until("sent", || !sent.lock().unwrap().is_empty()).await;
        stop(r).await;
        let got = sent.lock().unwrap();
        let names: Vec<&str> = got[0].1.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["Show.Two"], "Adult is hidden by default");
    }

    /// The update tee going away (another stop clearing it) ends only the
    /// update events; alerts go on.
    #[tokio::test]
    async fn alerts_go_on_after_the_inbox_closes() {
        let s = setup();
        let store = store_of(&s);
        let sent = Sent::default();
        let r = start(
            &s,
            routes(&[Channel::Ntfy], &[]),
            Updates::default(),
            senders(&ALL, Answer::Ok, &sent),
            quick(),
        );
        let wake = r.wiring.wake.clone();
        let Running {
            stop: tx,
            task,
            wiring,
            stats,
        } = r;
        drop(wiring);
        alert(&store, s.search, s.torrents[0]);
        wake.notify_one();
        until("the alert", || !sent.lock().unwrap().is_empty()).await;
        stop(Running {
            stop: tx,
            task,
            wiring: Wiring {
                wake,
                inbox: Inbox {
                    tx: mpsc::channel(1).0,
                    stats: stats.clone(),
                },
            },
            stats,
        })
        .await;
    }

    /// A running dispatcher never sends a delivery whose send began and
    /// wasn't recorded (say the record failed): only the next start does,
    /// once.
    #[tokio::test]
    async fn a_begun_delivery_isnt_sent_again_while_running() {
        let s = setup();
        let mut store = store_of(&s);
        let sent = Sent::default();
        let r = start(
            &s,
            routes(&[Channel::Ntfy], &[]),
            Updates::default(),
            senders(&ALL, Answer::Ok, &sent),
            quick(),
        );
        // A first alert sent: the start's recovery is behind it.
        alert(&store, s.search, s.torrents[1]);
        r.wiring.wake.notify_one();
        until("the first alert", || sent.lock().unwrap().len() == 1).await;
        claim_alert(&mut store, "alert:begun:1", s.search, s.torrents[0], 1);
        // Older, so a pass that took it would send it first.
        store
            .connection()
            .execute(
                "UPDATE notify_deliveries SET created_at = created_at - 100
                 WHERE key = 'alert:begun:1'",
                [],
            )
            .unwrap();
        alert(&store, s.search, s.torrents[2]);
        r.wiring.wake.notify_one();
        until("the second alert", || sent.lock().unwrap().len() >= 2).await;
        until("the second one recorded", || {
            store
                .notify_state(&format!("alert:{}:2", s.search), code(Channel::Ntfy))
                .unwrap()
                == Some(DeliveryState::Sent)
        })
        .await;
        stop(r).await;
        let names: Vec<String> = sent
            .lock()
            .unwrap()
            .iter()
            .map(|(_, n)| n.items[0].name.clone())
            .collect();
        assert_eq!(
            names,
            ["Show.Two", "Show.Three"],
            "the begun one waits for a start"
        );
        assert_eq!(
            store
                .notify_state("alert:begun:1", code(Channel::Ntfy))
                .unwrap(),
            Some(DeliveryState::Pending)
        );
    }

    const ALL: [Channel; 4] = [
        Channel::Ntfy,
        Channel::Discord,
        Channel::Email,
        Channel::Webhook,
    ];

    fn health(reason: Option<&str>) -> HealthNow {
        HealthNow {
            paused: reason == Some("paused"),
            writer_stalled: reason == Some("writer_stalled") || reason == Some("both"),
            index_lag: reason == Some("index_lag") || reason == Some("both"),
        }
    }

    /// Reads `seq` a minute apart from `start`; the notes each gave.
    fn watch(w: &mut HealthWatch, start: i64, seq: &[Option<&str>]) -> Vec<(i64, HealthNote)> {
        seq.iter()
            .enumerate()
            .flat_map(|(i, r)| {
                let now = start + 60 * i as i64;
                w.observe(Some(&health(*r)), now)
                    .into_iter()
                    .map(move |n| (now, n))
            })
            .collect()
    }

    const STALL: Option<&str> = Some("writer_stalled");
    const LAG: Option<&str> = Some("index_lag");
    const OK: Option<&str> = None;

    /// One note per transition: entered after two readings, recovered
    /// after five minutes clear.
    #[test]
    fn health_sends_one_note_per_transition() {
        let mut w = HealthWatch::default();
        let notes = watch(
            &mut w,
            0,
            &[OK, STALL, STALL, STALL, STALL, OK, OK, OK, OK, OK, OK, OK],
        );
        let keys: Vec<String> = notes.iter().map(|(_, n)| n.key()).collect();
        assert_eq!(
            keys,
            [
                "health:writer_stalled:120",
                "health:writer_stalled:120:recovered"
            ]
        );
        assert_eq!(notes[1].0, 300 + 300, "five minutes after it cleared");
        // One reading isn't a transition.
        let mut w = HealthWatch::default();
        assert!(watch(&mut w, 0, &[OK, LAG, OK, LAG, OK, OK]).is_empty());
    }

    /// Flapping is damped: a reason that clears and comes back inside the
    /// recovery window is still the same transition; one that comes back
    /// inside the gap after recovering isn't sent, nor is its recovery.
    #[test]
    fn flapping_health_is_damped() {
        let mut w = HealthWatch::default();
        let mut seq = vec![STALL, STALL];
        for _ in 0..10 {
            seq.extend([OK, OK, STALL]);
        }
        let notes = watch(&mut w, 0, &seq);
        assert_eq!(notes.len(), 1, "one entry: {notes:?}");
        // Recovers, then flaps back in within 30 minutes: nothing more.
        let mut w = HealthWatch::default();
        let mut seq = vec![LAG, LAG];
        seq.extend([OK; 6]);
        seq.extend([LAG, LAG]);
        seq.extend([OK; 6]);
        let keys: Vec<String> = watch(&mut w, 0, &seq)
            .iter()
            .map(|(_, n)| n.key())
            .collect();
        assert_eq!(
            keys,
            ["health:index_lag:60", "health:index_lag:60:recovered"]
        );
        // After the gap it's sent again.
        let mut w = HealthWatch::default();
        let mut seq = vec![LAG, LAG];
        seq.extend([OK; 40]);
        seq.extend([LAG, LAG]);
        let notes = watch(&mut w, 0, &seq);
        assert_eq!(notes.len(), 3, "{notes:?}");
        assert!(!notes[2].1.recovered);
    }

    /// Paused (the user's choice) and no reading change nothing; each
    /// reason is tracked on its own.
    #[test]
    fn paused_or_unread_health_changes_nothing() {
        let mut w = HealthWatch::default();
        let notes = watch(&mut w, 0, &[STALL, STALL, Some("paused"), Some("paused")]);
        assert_eq!(notes.len(), 1);
        for i in 0..20 {
            assert!(
                w.observe(Some(&health(Some("paused"))), 300 + i * 60)
                    .is_empty()
            );
            assert!(w.observe(None, 300 + i * 60).is_empty());
        }
        // Still entered: the stall then the lag each count.
        let notes = watch(&mut w, 2000, &[LAG, LAG]);
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].1.reason, HealthReason::IndexLag);
    }

    /// An outage that starts inside the gap after an earlier one is sent
    /// once the gap has passed, while it lasts; a stall and a lag at once
    /// each count.
    #[test]
    fn a_long_outage_inside_the_gap_is_still_sent() {
        let mut w = HealthWatch::default();
        let mut seq = vec![LAG, LAG];
        seq.extend([OK; 6]);
        seq.extend([LAG; 40]);
        let keys: Vec<(i64, String)> = watch(&mut w, 0, &seq)
            .into_iter()
            .map(|(at, n)| (at, n.key()))
            .collect();
        assert_eq!(
            keys,
            [
                (60, "health:index_lag:60".to_owned()),
                (420, "health:index_lag:60:recovered".to_owned()),
                (1860, "health:index_lag:540".to_owned()),
            ]
        );
        let mut w = HealthWatch::default();
        let both = Some("both");
        assert_eq!(watch(&mut w, 0, &[both, both]).len(), 2);
    }

    /// A start gets the same grace as a resume.
    #[test]
    fn a_slow_start_isnt_a_stall() {
        let mut w = HealthWatch::starting(0, HEALTH_RESUME_GRACE_SECS);
        let notes = watch(&mut w, 60, &[STALL, STALL, STALL, STALL]);
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].0, 240);
    }

    /// Just after a pause, a writer that hasn't flushed yet isn't a stall.
    #[test]
    fn a_resume_isnt_a_stall() {
        let mut w = HealthWatch::default();
        let notes = watch(&mut w, 0, &[Some("paused"), STALL, STALL, STALL, STALL]);
        // Ignored for three minutes after the pause, then two readings.
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].0, 240);
    }

    // -- The digest (X-notify-dispatch-c) ----------------------------------

    fn at(s: &str) -> i64 {
        s.parse::<jiff::Timestamp>().unwrap().as_second()
    }

    fn daily(hour: u8) -> DigestSchedule {
        DigestSchedule {
            period: Period::Daily,
            hour,
            day: Weekday::Mon,
        }
    }

    fn weekly(day: Weekday, hour: u8) -> DigestSchedule {
        DigestSchedule {
            period: Period::Weekly,
            hour,
            day,
        }
    }

    /// Central European and US Eastern time, from their POSIX rules.
    fn cet() -> TimeZone {
        TimeZone::posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap()
    }

    fn eastern() -> TimeZone {
        TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap()
    }

    #[test]
    fn the_digest_is_due_at_its_hour_and_day() {
        let utc = TimeZone::UTC;
        let due = |s: DigestSchedule, now: &str| s.latest_due(at(now), &utc);
        // 2026-10-22 is a Thursday.
        assert_eq!(
            due(daily(3), "2026-10-22T02:59:59Z"),
            Some(at("2026-10-21T03:00:00Z"))
        );
        assert_eq!(
            due(daily(3), "2026-10-22T03:00:00Z"),
            Some(at("2026-10-22T03:00:00Z"))
        );
        let thu = weekly(Weekday::Thu, 3);
        assert_eq!(
            due(thu, "2026-10-22T03:00:00Z"),
            Some(at("2026-10-22T03:00:00Z"))
        );
        assert_eq!(
            due(thu, "2026-10-22T02:00:00Z"),
            Some(at("2026-10-15T03:00:00Z"))
        );
        assert_eq!(
            due(thu, "2026-10-28T23:00:00Z"),
            Some(at("2026-10-22T03:00:00Z"))
        );
        // Local time: 03:00 in Central Europe is 01:00 UTC in summer.
        assert_eq!(
            daily(3).latest_due(at("2026-07-01T12:00:00Z"), &cet()),
            Some(at("2026-07-01T01:00:00Z"))
        );
    }

    #[test]
    fn a_skipped_hour_is_its_transition_and_a_repeated_one_its_first_pass() {
        // 2026-03-29: 02:00 CET jumps to 03:00 CEST (01:00 UTC).
        assert_eq!(
            daily(2).latest_due(at("2026-03-29T05:00:00Z"), &cet()),
            Some(at("2026-03-29T01:00:00Z"))
        );
        assert_eq!(
            weekly(Weekday::Sun, 2).latest_due(at("2026-03-29T05:00:00Z"), &cet()),
            Some(at("2026-03-29T01:00:00Z"))
        );
        // 2026-10-25: 03:00 CEST falls back to 02:00 CET; 02:00 is its
        // first pass (00:00 UTC), and the second sends nothing new.
        let first = Some(at("2026-10-25T00:00:00Z"));
        assert_eq!(
            daily(2).latest_due(at("2026-10-25T00:30:00Z"), &cet()),
            first
        );
        assert_eq!(
            daily(2).latest_due(at("2026-10-25T01:30:00Z"), &cet()),
            first
        );
        // US Eastern: 2026-03-08 02:00 is skipped (07:00 UTC); 2026-11-01
        // 01:00 repeats, first as EDT (05:00 UTC).
        assert_eq!(
            daily(2).latest_due(at("2026-03-08T12:00:00Z"), &eastern()),
            Some(at("2026-03-08T07:00:00Z"))
        );
        assert_eq!(
            daily(1).latest_due(at("2026-11-01T12:00:00Z"), &eastern()),
            Some(at("2026-11-01T05:00:00Z"))
        );
    }

    #[test]
    fn only_the_latest_missed_period_is_caught_up_once() {
        let utc = TimeZone::UTC;
        let on = Some(daily(3));
        let mut clock = DigestClock::default();
        // A start after four missed days: the latest only.
        let latest = at("2026-10-22T03:00:00Z");
        assert_eq!(
            clock.due(on, at("2026-10-22T10:00:00Z"), &utc),
            Some((Period::Daily, latest))
        );
        clock.claimed(latest);
        assert_eq!(clock.due(on, at("2026-10-22T10:01:00Z"), &utc), None);
        // A clock set back reaches no older period.
        assert_eq!(clock.due(on, at("2026-10-22T02:00:00Z"), &utc), None);
        // Back to the right time, the period claimed before comes up again:
        // its key is in the store already, so it isn't claimed twice.
        assert_eq!(
            clock.due(on, at("2026-10-22T10:02:00Z"), &utc),
            Some((Period::Daily, latest))
        );
        clock.claimed(latest);
        // The next one, when it falls due.
        assert_eq!(clock.due(on, at("2026-10-23T02:59:00Z"), &utc), None);
        assert_eq!(
            clock.due(on, at("2026-10-23T03:00:00Z"), &utc),
            Some((Period::Daily, at("2026-10-23T03:00:00Z")))
        );
        // Unclaimed (the store refused), it's asked for again.
        assert_eq!(
            clock.due(on, at("2026-10-23T03:01:00Z"), &utc),
            Some((Period::Daily, at("2026-10-23T03:00:00Z")))
        );
        // Off: nothing.
        assert_eq!(clock.due(None, at("2026-10-24T03:00:00Z"), &utc), None);
    }

    /// A clock that was ahead at a start and is then put right holds no
    /// later period back, and sends none it had passed.
    #[test]
    fn a_clock_put_right_holds_nothing_back() {
        let utc = TimeZone::UTC;
        let on = Some(daily(3));
        let mut clock = DigestClock::default();
        // Started two days ahead.
        let ahead = at("2026-10-24T03:00:00Z");
        assert_eq!(
            clock.due(on, at("2026-10-24T05:00:00Z"), &utc),
            Some((Period::Daily, ahead))
        );
        clock.claimed(ahead);
        // Put right: today's 03:00 has passed and isn't sent now...
        assert_eq!(clock.due(on, at("2026-10-22T05:00:00Z"), &utc), None);
        // ...and tomorrow's is.
        let next = at("2026-10-23T03:00:00Z");
        assert_eq!(clock.due(on, next, &utc), Some((Period::Daily, next)));
    }

    #[test]
    fn a_schedule_changed_while_running_sends_nothing_from_before() {
        let utc = TimeZone::UTC;
        let mut clock = DigestClock::default();
        assert_eq!(clock.due(None, at("2026-10-22T10:00:00Z"), &utc), None);
        // Turned on at 10:01: 03:00's isn't sent.
        let on = Some(daily(3));
        assert_eq!(clock.due(on, at("2026-10-22T10:01:00Z"), &utc), None);
        let next = at("2026-10-23T03:00:00Z");
        assert_eq!(clock.due(on, next, &utc), Some((Period::Daily, next)));
        clock.claimed(next);
        // Moved to 09:00 at 10:00: today's 09:00 has passed, so tomorrow's.
        let later = Some(daily(9));
        assert_eq!(clock.due(later, at("2026-10-23T10:00:00Z"), &utc), None);
        let nine = at("2026-10-24T09:00:00Z");
        assert_eq!(clock.due(later, nine, &utc), Some((Period::Daily, nine)));
        // Weekly from daily: its own latest isn't back-sent either.
        let thu = Some(weekly(Weekday::Thu, 3));
        assert_eq!(clock.due(thu, at("2026-10-24T10:00:00Z"), &utc), None);
        let week = at("2026-10-29T03:00:00Z");
        assert_eq!(clock.due(thu, week, &utc), Some((Period::Weekly, week)));
    }

    /// A digest source that renders a fixed digest and counts its reads;
    /// the first `.1` reads fail.
    struct FixedDigest(std::sync::atomic::AtomicU64, u64);

    fn rendered() -> lodestar_api::Digest {
        lodestar_api::Digest {
            generated_at: NOW,
            html: "<!DOCTYPE html>\n<html><body><h1>Lodestar daily digest</h1>\
                   <p><a href=\"/insights\">/insights</a></p></body></html>\n"
                .into(),
            mail_html: "<!DOCTYPE html>\n<html><body><h1>Lodestar daily digest</h1>\
                        <p>/insights</p></body></html>\n"
                .into(),
            range: lodestar_api::dto::insights::InsightsRange {
                bucket: lodestar_api::dto::insights::Bucket::Hour,
                from: NOW - 86_400,
                to: NOW,
                tz: "UTC".into(),
            },
            subject: "Lodestar daily digest".into(),
            text: "Lodestar daily digest\n\nNew searchable: 8\n".into(),
        }
    }

    impl DigestSource for FixedDigest {
        fn digest(&self, period: Period) -> BoxFuture<'_, Option<lodestar_api::Digest>> {
            let read = self.0.fetch_add(1, Ordering::Relaxed);
            assert_eq!(period, Period::Daily);
            let ok = read >= self.1;
            Box::pin(async move { ok.then(rendered) })
        }
    }

    /// The hour it is now, UTC: a daily digest at it fell due this hour,
    /// and the next is a day away, so a test never sees a second one.
    fn this_hour() -> u8 {
        (crate::unix_now().rem_euclid(86_400) / 3600) as u8
    }

    fn digest_on(channels: &[DigestChannel]) -> Insights {
        Insights {
            digest: insights_settings::Digest::Daily,
            digest_hour: this_hour(),
            digest_channels: channels.to_vec(),
            ..Insights::default()
        }
    }

    /// A dispatcher with the digest, ticking fast in UTC; health reads
    /// count its ticks.
    fn digest_dispatcher(
        s: &Setup,
        sent: &Sent,
        insights: watch::Receiver<Insights>,
    ) -> (Dispatcher, Arc<Scripted>) {
        let (d, ticks, _) = digest_dispatcher_with(s, sent, insights, 0);
        (d, ticks)
    }

    /// [`digest_dispatcher`] whose first `failures` renders fail; and the
    /// source, to count them.
    fn digest_dispatcher_with(
        s: &Setup,
        sent: &Sent,
        insights: watch::Receiver<Insights>,
        failures: u64,
    ) -> (Dispatcher, Arc<Scripted>, Arc<FixedDigest>) {
        let source = Arc::new(FixedDigest(0.into(), failures));
        let (d, ticks) = digest_built(
            s,
            sent,
            insights,
            Notifications::default(),
            source.clone(),
            digest_config(),
        );
        (d, ticks, source)
    }

    /// Ticks, render retries and the zone for the digest tests.
    fn digest_config() -> DispatchConfig {
        DispatchConfig {
            health_tick: Duration::from_millis(20),
            digest_tick: Duration::from_millis(20),
            digest_timeout: Duration::from_millis(20),
            digest_retry: Duration::from_millis(20),
            zone: TimeZone::UTC,
            ..quick()
        }
    }

    /// A dispatcher with `source` as its digest, all channels set up.
    fn digest_built(
        s: &Setup,
        sent: &Sent,
        insights: watch::Receiver<Insights>,
        notifications: Notifications,
        source: Arc<dyn DigestSource>,
        config: DispatchConfig,
    ) -> (Dispatcher, Arc<Scripted>) {
        let ticks = Arc::new(Scripted(Mutex::new(vec![None]), 0.into()));
        let d = Dispatcher::new(
            store_of(s),
            watch::channel(notifications).1,
            watch::channel(Updates::default()).1,
            AdultVisibility::default(),
            Arc::new(senders(&ALL, Answer::Ok, sent)),
            config,
        )
        .with_health(ticks.clone())
        .with_digest(source, insights);
        (d, ticks)
    }

    /// A digest source whose renders never finish; it counts them.
    struct Hung(std::sync::atomic::AtomicU64);

    impl DigestSource for Hung {
        fn digest(&self, _: Period) -> BoxFuture<'_, Option<lodestar_api::Digest>> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Box::pin(std::future::pending())
        }
    }

    /// The digest's keys and their delivery states.
    fn digest_rows(store: &Store) -> Vec<(String, i64)> {
        let mut stmt = store
            .connection()
            .prepare("SELECT key, state FROM notify_deliveries WHERE key LIKE 'digest:%'")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn running(d: Dispatcher) -> Running {
        let stats = d.stats.clone();
        let (stop, stopped) = watch::channel(false);
        let (wiring, task) = d.spawn(stopped);
        Running {
            stop,
            task,
            wiring,
            stats,
        }
    }

    /// Many more ticks after `ticks`' count now.
    async fn ticks_pass(ticks: &Scripted) {
        let after = ticks.1.load(Ordering::Relaxed);
        until("ten more ticks", || {
            ticks.1.load(Ordering::Relaxed) >= after + 10
        })
        .await;
    }

    /// A due digest goes to each of its channels once (the RSS feed isn't
    /// one), as rendered: text to every channel, the HTML too by email.
    /// Started again, it isn't sent again.
    #[tokio::test]
    async fn a_due_digest_is_sent_once_and_not_again_after_a_restart() {
        let s = setup();
        let mut store = store_of(&s);
        store.set_notify_alerts_through(i64::MAX).unwrap();
        let sent = Sent::default();
        let channels = [
            DigestChannel::Rss,
            DigestChannel::Ntfy,
            DigestChannel::Email,
        ];
        let settings = digest_on(&channels);
        let started = crate::unix_now();
        let (d, ticks, source) =
            digest_dispatcher_with(&s, &sent, watch::channel(settings.clone()).1, 0);
        let r = running(d);
        until("the digest", || sent.lock().unwrap().len() == 2).await;
        let pending = || store.notify_unbegun(None, 10).unwrap().len();
        until("no row left", || pending() == 0).await;
        ticks_pass(&ticks).await;
        stop(r).await;
        assert_eq!(sent_to(&sent), vec![Channel::Ntfy, Channel::Email]);
        // Rendered once for both: the same numbers in each.
        assert_eq!(source.0.load(Ordering::Relaxed), 1);
        let want = rendered();
        for (channel, n) in sent.lock().unwrap().iter() {
            assert_eq!(n.kind, NotificationKind::Digest);
            assert_eq!(
                (&n.title, &n.body),
                (&want.subject, &want.text),
                "{channel:?}"
            );
            // Email's copy: links as text.
            assert_eq!(n.html.as_deref(), Some(want.mail_html.as_str()));
            assert!(n.link.is_none() && n.items.is_empty());
        }
        // What each channel's wire carries is the digest and nothing else:
        // no torrent can be named that the digest doesn't name (§18.7; the
        // API's tests show it names none).
        let n = sent.lock().unwrap()[0].1.clone();
        let email = email::Email::new(&email::EmailConfig::new(
            "mail.example.com".to_owned(),
            email::SmtpSecurity::Tls,
            "a@example.com".to_owned(),
            vec!["b@example.com".to_owned()],
        ))
        .unwrap();
        // Line ends in the parts are CRLF on the wire.
        let mail = email_text(&email.message(&n).unwrap()).replace("\r\n", "\n");
        assert!(mail.contains(&want.mail_html), "{mail}");
        assert!(mail.contains("New searchable: 8"), "{mail}");
        for body in [Ntfy::message(&n), Discord::payload(&n).to_string()] {
            assert!(body.contains("New searchable: 8"), "{body}");
        }
        // Started again in the same period: not sent again.
        let (d, ticks) = digest_dispatcher(&s, &sent, watch::channel(settings.clone()).1);
        let r = running(d);
        ticks_pass(&ticks).await;
        stop(r).await;
        assert_eq!(sent.lock().unwrap().len(), 2);
        let due = DigestSchedule::of(&settings)
            .unwrap()
            .latest_due(started, &TimeZone::UTC)
            .unwrap();
        let key = format!("digest:daily:{due}");
        assert!(
            store
                .notify_state(&key, code(Channel::Ntfy))
                .unwrap()
                .is_some()
        );
    }

    /// Turned on while running, it waits for its next hour: today's,
    /// already past, isn't sent.
    #[tokio::test]
    async fn a_digest_turned_on_while_running_waits_for_its_hour() {
        let s = setup();
        let mut store = store_of(&s);
        store.set_notify_alerts_through(i64::MAX).unwrap();
        let sent = Sent::default();
        let (tx, rx) = watch::channel(Insights::default());
        let (d, ticks) = digest_dispatcher(&s, &sent, rx);
        let r = running(d);
        ticks_pass(&ticks).await;
        tx.send(digest_on(&[DigestChannel::Ntfy])).unwrap();
        ticks_pass(&ticks).await;
        stop(r).await;
        assert!(sent.lock().unwrap().is_empty());
        assert_eq!(store.notify_unbegun(None, 10).unwrap().len(), 0);
    }

    /// A digest whose channel was taken off `digest_channels`, or that
    /// was turned off, after its claim isn't sent; one still routed is.
    #[tokio::test]
    async fn a_digest_off_its_route_before_its_send_isnt_sent() {
        for (insights, ntfy) in [
            (digest_on(&[DigestChannel::Ntfy]), DeliveryState::Sent),
            (Insights::default(), DeliveryState::Empty),
        ] {
            let s = setup();
            let mut store = store_of(&s);
            store.set_notify_alerts_through(i64::MAX).unwrap();
            let due = crate::unix_now() - 60;
            let payload = serde_json::to_vec(&Payload::Digest {
                period: Period::Daily,
                due,
            })
            .unwrap();
            for channel in [Channel::Ntfy, Channel::Discord] {
                store
                    .notify_claim("digest:daily:1", code(channel), &payload, due)
                    .unwrap();
            }
            let sent = Sent::default();
            let (d, ticks) = digest_dispatcher(&s, &sent, watch::channel(insights).1);
            let r = running(d);
            until("the rows settled", || {
                store.notify_unbegun(None, 10).unwrap().is_empty()
            })
            .await;
            ticks_pass(&ticks).await;
            stop(r).await;
            let state = |c: Channel| store.notify_state("digest:daily:1", code(c)).unwrap();
            assert_eq!(state(Channel::Ntfy), Some(ntfy));
            assert_eq!(state(Channel::Discord), Some(DeliveryState::Empty));
        }
    }

    /// A render that fails is tried again later, not given up within a
    /// few passes; one still failing long after its period fell due is.
    #[tokio::test]
    async fn a_failed_render_is_tried_again_then_given_up_once_stale() {
        let s = setup();
        let mut store = store_of(&s);
        store.set_notify_alerts_through(i64::MAX).unwrap();
        let sent = Sent::default();
        // Fails more times than BUILD_TRIES, then renders.
        let failures = u64::from(BUILD_TRIES) + 2;
        let (d, _, source) = digest_dispatcher_with(
            &s,
            &sent,
            watch::channel(digest_on(&[DigestChannel::Ntfy])).1,
            failures,
        );
        let r = running(d);
        until("the digest", || !sent.lock().unwrap().is_empty()).await;
        stop(r).await;
        assert_eq!(source.0.load(Ordering::Relaxed), failures + 1);
        // Long past its period and never rendered: given up.
        let s = setup();
        let mut store = store_of(&s);
        store.set_notify_alerts_through(i64::MAX).unwrap();
        let due = crate::unix_now() - DIGEST_GIVE_UP_SECS - 60;
        let payload = serde_json::to_vec(&Payload::Digest {
            period: Period::Daily,
            due,
        })
        .unwrap();
        store
            .notify_claim(
                "digest:daily:1",
                code(Channel::Ntfy),
                &payload,
                crate::unix_now(),
            )
            .unwrap();
        let sent = Sent::default();
        let (d, _, _) = digest_dispatcher_with(
            &s,
            &sent,
            watch::channel(Insights {
                digest_channels: vec![DigestChannel::Ntfy],
                ..digest_on(&[])
            })
            .1,
            u64::MAX,
        );
        let stats = d.stats.clone();
        let r = running(d);
        until("given up", || stats.stale.load(Ordering::Relaxed) == 1).await;
        stop(r).await;
        assert!(sent.lock().unwrap().is_empty());
        assert_eq!(
            store
                .notify_state("digest:daily:1", code(Channel::Ntfy))
                .unwrap(),
            Some(DeliveryState::Failed)
        );
    }

    /// A render that doesn't finish holds up nothing on its channel past
    /// its wait (an alert goes out meanwhile), and isn't started again
    /// beside itself: a hung Insights holds one task.
    #[tokio::test]
    async fn a_hung_render_holds_up_nothing_and_isnt_stacked() {
        let s = setup();
        let store = store_of(&s);
        let sent = Sent::default();
        let source = Arc::new(Hung(0.into()));
        let (d, ticks) = digest_built(
            &s,
            &sent,
            watch::channel(digest_on(&[DigestChannel::Ntfy])).1,
            routes(&[Channel::Ntfy], &[]),
            source.clone(),
            digest_config(),
        );
        let r = running(d);
        // The alert comes after the digest, on the same channel.
        until("the render begun", || source.0.load(Ordering::Relaxed) >= 1).await;
        alert(&store, s.search, s.torrents[1]);
        r.wiring.wake.notify_one();
        until("the alert, past the hung digest", || {
            sent.lock()
                .unwrap()
                .iter()
                .any(|(_, n)| n.kind == NotificationKind::Alert)
        })
        .await;
        ticks_pass(&ticks).await;
        ticks_pass(&ticks).await;
        stop(r).await;
        assert_eq!(
            source.0.load(Ordering::Relaxed),
            1,
            "one render, never stacked"
        );
        assert!(
            sent.lock()
                .unwrap()
                .iter()
                .all(|(_, n)| n.kind != NotificationKind::Digest)
        );
        let rows = digest_rows(&store);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1, 0, "still pending");
    }

    /// A stop ends the wait for a render, however long its timeout.
    #[tokio::test]
    async fn a_stop_ends_the_wait_for_a_render() {
        let s = setup();
        let mut store = store_of(&s);
        store.set_notify_alerts_through(i64::MAX).unwrap();
        let sent = Sent::default();
        let source = Arc::new(Hung(0.into()));
        let (d, _) = digest_built(
            &s,
            &sent,
            watch::channel(digest_on(&[DigestChannel::Ntfy])).1,
            Notifications::default(),
            source.clone(),
            DispatchConfig {
                digest_timeout: Duration::from_secs(3600),
                ..digest_config()
            },
        );
        let r = running(d);
        until("the render begun", || source.0.load(Ordering::Relaxed) >= 1).await;
        // `stop` fails past its 10 s deadline.
        stop(r).await;
        assert!(sent.lock().unwrap().is_empty());
    }

    /// A failed render isn't tried again before its retry time, however
    /// many channels and passes ask.
    #[tokio::test]
    async fn a_failed_render_waits_for_its_retry_time() {
        let s = setup();
        let mut store = store_of(&s);
        store.set_notify_alerts_through(i64::MAX).unwrap();
        let sent = Sent::default();
        let source = Arc::new(FixedDigest(0.into(), u64::MAX));
        let (d, ticks) = digest_built(
            &s,
            &sent,
            watch::channel(digest_on(&[
                DigestChannel::Ntfy,
                DigestChannel::Discord,
                DigestChannel::Email,
            ]))
            .1,
            Notifications::default(),
            source.clone(),
            DispatchConfig {
                digest_retry: Duration::from_secs(3600),
                ..digest_config()
            },
        );
        let r = running(d);
        until("the first render", || source.0.load(Ordering::Relaxed) >= 1).await;
        ticks_pass(&ticks).await;
        ticks_pass(&ticks).await;
        stop(r).await;
        assert_eq!(source.0.load(Ordering::Relaxed), 1);
        assert!(sent.lock().unwrap().is_empty());
        assert_eq!(digest_rows(&store_of(&s)).len(), 3, "each still pending");
    }

    /// A claim the store refused is tried again on a later tick, and sent
    /// once; one claimed isn't claimed again while running, even with its
    /// row gone (pruned).
    #[tokio::test]
    async fn a_refused_digest_claim_is_tried_again_and_a_claimed_one_isnt() {
        let s = setup();
        let mut store = store_of(&s);
        store.set_notify_alerts_through(i64::MAX).unwrap();
        let sent = Sent::default();
        let (d, ticks) = digest_dispatcher(
            &s,
            &sent,
            watch::channel(digest_on(&[DigestChannel::Ntfy])).1,
        );
        // Its store is open: now every claim is refused until the key goes.
        store
            .connection()
            .execute_batch(
                "INSERT INTO settings (key, value) VALUES ('test.refuse', 1);
                 CREATE TRIGGER refuse BEFORE INSERT ON notify_deliveries
                 WHEN EXISTS (SELECT 1 FROM settings WHERE key = 'test.refuse')
                 BEGIN SELECT RAISE(FAIL, 'full'); END;",
            )
            .unwrap();
        let r = running(d);
        ticks_pass(&ticks).await;
        assert!(sent.lock().unwrap().is_empty(), "refused");
        store
            .connection()
            .execute("DELETE FROM settings WHERE key = 'test.refuse'", [])
            .unwrap();
        until("sent once the store takes it", || {
            !sent.lock().unwrap().is_empty()
        })
        .await;
        let pending = || store.notify_unbegun(None, 10).unwrap().len();
        until("no row left", || pending() == 0).await;
        // Its row gone: the period isn't claimed again while running.
        store
            .connection()
            .execute("DELETE FROM notify_deliveries", [])
            .unwrap();
        ticks_pass(&ticks).await;
        ticks_pass(&ticks).await;
        stop(r).await;
        assert_eq!(sent.lock().unwrap().len(), 1);
        assert!(digest_rows(&store).is_empty());
    }

    /// A render past its wait is spaced like a failure: later passes don't
    /// wait on it again, so a channel's alerts go out promptly while
    /// Insights hangs, however many channels the digest goes to.
    #[tokio::test]
    async fn a_hung_render_isnt_waited_on_again_before_its_retry() {
        let s = setup();
        let store = store_of(&s);
        let sent = Sent::default();
        let source = Arc::new(Hung(0.into()));
        let wait = Duration::from_secs(3);
        let (d, _) = digest_built(
            &s,
            &sent,
            watch::channel(digest_on(&[
                DigestChannel::Ntfy,
                DigestChannel::Discord,
                DigestChannel::Email,
            ]))
            .1,
            routes(&[Channel::Ntfy], &[]),
            source.clone(),
            DispatchConfig {
                digest_timeout: wait,
                digest_retry: Duration::from_secs(3600),
                ..digest_config()
            },
        );
        let r = running(d);
        until("the render begun", || source.0.load(Ordering::Relaxed) >= 1).await;
        let alerts = |sent: &Sent| {
            sent.lock()
                .unwrap()
                .iter()
                .filter(|(_, n)| n.kind == NotificationKind::Alert)
                .count()
        };
        // The first alert waits out the first wait at most.
        alert(&store, s.search, s.torrents[0]);
        r.wiring.wake.notify_one();
        until("the first alert", || alerts(&sent) == 1).await;
        // The second isn't held up by another wait.
        let asked = Instant::now();
        alert(&store, s.search, s.torrents[1]);
        r.wiring.wake.notify_one();
        until("the second alert", || alerts(&sent) == 2).await;
        let took = asked.elapsed();
        stop(r).await;
        assert!(took < wait, "held up {took:?} by the hung render");
        assert_eq!(source.0.load(Ordering::Relaxed), 1);
    }

    /// Two digest keys keep their own render state: each failing one is
    /// rendered once until its retry time, neither resetting the other's.
    #[tokio::test]
    async fn two_failing_digests_keep_their_own_retry_times() {
        let s = setup();
        let mut store = store_of(&s);
        store.set_notify_alerts_through(i64::MAX).unwrap();
        let now = crate::unix_now();
        for (key, due) in [("digest:daily:1", now - 120), ("digest:daily:2", now - 60)] {
            let payload = serde_json::to_vec(&Payload::Digest {
                period: Period::Daily,
                due,
            })
            .unwrap();
            store
                .notify_claim(key, code(Channel::Ntfy), &payload, due)
                .unwrap();
        }
        let sent = Sent::default();
        let source = Arc::new(FixedDigest(0.into(), u64::MAX));
        let (d, ticks) = digest_built(
            &s,
            &sent,
            watch::channel(digest_on(&[DigestChannel::Ntfy])).1,
            Notifications::default(),
            source.clone(),
            DispatchConfig {
                digest_retry: Duration::from_secs(3600),
                ..digest_config()
            },
        );
        let r = running(d);
        // The two above and the period the dispatcher claims itself.
        until("each key rendered", || {
            source.0.load(Ordering::Relaxed) >= 3
        })
        .await;
        ticks_pass(&ticks).await;
        ticks_pass(&ticks).await;
        stop(r).await;
        let keys: std::collections::BTreeSet<String> =
            digest_rows(&store).into_iter().map(|(k, _)| k).collect();
        assert_eq!(keys.len(), 3);
        assert_eq!(source.0.load(Ordering::Relaxed), 3, "once per key");
        assert!(sent.lock().unwrap().is_empty());
    }

    struct Scripted(Mutex<Vec<Option<HealthNow>>>, std::sync::atomic::AtomicU64);

    impl HealthSource for Scripted {
        fn health(&self) -> BoxFuture<'_, Option<HealthNow>> {
            self.1.fetch_add(1, Ordering::Relaxed);
            let next = {
                let mut v = self.0.lock().unwrap();
                if v.len() > 1 { v.remove(0) } else { v[0] }
            };
            Box::pin(async move { next })
        }
    }

    /// The health tick sends a stall once, on `route_health`, and nothing
    /// more while it lasts.
    #[tokio::test]
    async fn a_stall_is_sent_once_on_the_health_route() {
        let s = setup();
        let mut store = store_of(&s);
        store.set_notify_alerts_through(i64::MAX).unwrap();
        let sent = Sent::default();
        let reads: Arc<Scripted>;
        let d = Dispatcher::new(
            store_of(&s),
            watch::channel(Notifications {
                route_health: vec![Channel::Ntfy],
                ..Notifications::default()
            })
            .1,
            watch::channel(Updates::default()).1,
            AdultVisibility::default(),
            Arc::new(senders(&ALL, Answer::Ok, &sent)),
            DispatchConfig {
                health_tick: Duration::from_millis(20),
                ..quick()
            },
        )
        .with_health({
            let source = Arc::new(Scripted(Mutex::new(vec![Some(health(STALL))]), 0.into()));
            reads = source.clone();
            source
        });
        let stats = d.stats.clone();
        let (stop_tx, stopped) = watch::channel(false);
        let (wiring, task) = d.spawn(stopped);
        until("the stall", || !sent.lock().unwrap().is_empty()).await;
        // Many more readings of the same stall.
        let after = reads.1.load(Ordering::Relaxed);
        until("ten more readings", || {
            reads.1.load(Ordering::Relaxed) >= after + 10
        })
        .await;
        let pending = || store.notify_unbegun(None, 10).unwrap().len();
        until("no row left", || pending() == 0).await;
        stop(Running {
            stop: stop_tx,
            task,
            wiring,
            stats,
        })
        .await;
        let got = sent.lock().unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].0, Channel::Ntfy);
        assert_eq!(got[0].1.kind, NotificationKind::Health);
        assert_eq!(got[0].1.title, "Lodestar has stopped saving");
    }

    fn health_dispatcher(s: &Setup, sent: &Sent, route: &[Channel]) -> Dispatcher {
        Dispatcher::new(
            store_of(s),
            watch::channel(Notifications {
                route_health: route.to_vec(),
                ..Notifications::default()
            })
            .1,
            watch::channel(Updates::default()).1,
            AdultVisibility::default(),
            Arc::new(senders(&ALL, Answer::Ok, sent)),
            DispatchConfig {
                health_tick: Duration::from_millis(20),
                ..quick()
            },
        )
    }

    /// A note the store refused is claimed again on a later tick, not lost
    /// for the gap.
    #[tokio::test]
    async fn a_refused_health_claim_is_tried_again() {
        let s = setup();
        let mut store = store_of(&s);
        store.set_notify_alerts_through(i64::MAX).unwrap();
        let sent = Sent::default();
        let source = Arc::new(Scripted(Mutex::new(vec![Some(health(STALL))]), 0.into()));
        let d = health_dispatcher(&s, &sent, &[Channel::Ntfy]).with_health(source.clone());
        // Its store is open: now every claim is refused until the key goes.
        store
            .connection()
            .execute_batch(
                "INSERT INTO settings (key, value) VALUES ('test.refuse', 1);
                 CREATE TRIGGER refuse BEFORE INSERT ON notify_deliveries
                 WHEN EXISTS (SELECT 1 FROM settings WHERE key = 'test.refuse')
                 BEGIN SELECT RAISE(FAIL, 'full'); END;",
            )
            .unwrap();
        let stats = d.stats.clone();
        let (stop_tx, stopped) = watch::channel(false);
        let (wiring, task) = d.spawn(stopped);
        until("readings past the entry", || {
            source.1.load(Ordering::Relaxed) >= 5
        })
        .await;
        assert!(sent.lock().unwrap().is_empty(), "refused");
        store
            .connection()
            .execute("DELETE FROM settings WHERE key = 'test.refuse'", [])
            .unwrap();
        until("sent once the store takes it", || {
            !sent.lock().unwrap().is_empty()
        })
        .await;
        stop(Running {
            stop: stop_tx,
            task,
            wiring,
            stats,
        })
        .await;
        assert_eq!(sent.lock().unwrap().len(), 1);
    }

    /// A recovery goes only where its outage was sent.
    #[tokio::test]
    async fn no_recovery_without_its_outage() {
        let s = setup();
        let store = store_of(&s);
        let sent = Sent::default();
        let d = health_dispatcher(&s, &sent, &[Channel::Ntfy]);
        let entry = HealthNote {
            reason: HealthReason::WriterStalled,
            entered_at: 100,
            recovered: false,
        };
        let recovered = HealthNote {
            recovered: true,
            ..entry
        };
        assert!(d.claim_health(recovered).await);
        assert_eq!(
            store
                .notify_state(&recovered.key(), code(Channel::Ntfy))
                .unwrap(),
            None
        );
        assert!(d.claim_health(entry).await);
        assert!(d.claim_health(recovered).await);
        assert_eq!(
            store
                .notify_state(&recovered.key(), code(Channel::Ntfy))
                .unwrap(),
            Some(DeliveryState::Pending)
        );
    }

    /// A health read that never answers is cut off: alerts still go, and
    /// later readings still count.
    #[tokio::test]
    async fn a_hung_health_read_holds_up_nothing() {
        struct HangsFirst(std::sync::atomic::AtomicU64);
        impl HealthSource for HangsFirst {
            fn health(&self) -> BoxFuture<'_, Option<HealthNow>> {
                let n = self.0.fetch_add(1, Ordering::Relaxed);
                Box::pin(async move {
                    if n == 0 {
                        std::future::pending::<()>().await;
                    }
                    Some(health(STALL))
                })
            }
        }
        let s = setup();
        let store = store_of(&s);
        let sent = Sent::default();
        let mut d = health_dispatcher(&s, &sent, &[Channel::Ntfy])
            .with_health(Arc::new(HangsFirst(0.into())));
        d.notifications = watch::channel(Notifications {
            route_alerts: vec![Channel::Email],
            route_health: vec![Channel::Ntfy],
            ..Notifications::default()
        })
        .1;
        let stats = d.stats.clone();
        let (stop_tx, stopped) = watch::channel(false);
        let (wiring, task) = d.spawn(stopped);
        alert(&store, s.search, s.torrents[0]);
        wiring.wake.notify_one();
        until("the alert and the stall", || {
            let got = sent.lock().unwrap();
            got.iter().any(|(c, _)| *c == Channel::Email)
                && got.iter().any(|(c, _)| *c == Channel::Ntfy)
        })
        .await;
        stop(Running {
            stop: stop_tx,
            task,
            wiring,
            stats,
        })
        .await;
    }

    /// The real senders: a webhook's is built signed with its secret, and
    /// not at all without one (Send test builds its own).
    #[test]
    fn the_webhook_sender_is_signed_or_not_built() {
        let mut settings = Notifications {
            webhook_url: crate::settings::SecretText("https://hooks.example/in".to_owned()),
            ..Notifications::default()
        };
        assert!(FromSettings.sender(&settings, Channel::Webhook).is_none());
        settings.webhook_secret = crate::settings::SecretText(format!("lsw_{}", "a".repeat(64)));
        let sender = FromSettings.sender(&settings, Channel::Webhook).unwrap();
        let printed = format!("{sender:?}");
        assert!(printed.contains("signed: true"), "{printed}");
        assert!(!printed.contains("aaaa"), "{printed}");
    }

    /// A webhook is sent notifications only once it has a signing secret.
    #[tokio::test]
    async fn a_webhook_is_routed_only_once_signed() {
        for signed in [false, true] {
            let s = setup();
            let store = store_of(&s);
            alert(&store, s.search, s.torrents[0]);
            let sent = Sent::default();
            let mut settings = routes(&[Channel::Webhook, Channel::Ntfy], &[]);
            if signed {
                settings.webhook_secret =
                    crate::settings::SecretText(format!("lsw_{}", "a".repeat(64)));
            }
            let r = start(
                &s,
                settings,
                Updates::default(),
                senders(&ALL, Answer::Ok, &sent),
                quick(),
            );
            r.wiring.wake.notify_one();
            until("ntfy", || {
                store
                    .notify_state(&format!("alert:{}:1", s.search), code(Channel::Ntfy))
                    .unwrap()
                    == Some(DeliveryState::Sent)
            })
            .await;
            if signed {
                until("the webhook", || {
                    store
                        .notify_state(&format!("alert:{}:1", s.search), code(Channel::Webhook))
                        .unwrap()
                        == Some(DeliveryState::Sent)
                })
                .await;
            }
            stop(r).await;
            let webhook = store
                .notify_state(&format!("alert:{}:1", s.search), code(Channel::Webhook))
                .unwrap();
            assert_eq!(webhook.is_some(), signed, "signed: {signed}");
        }
    }

    #[tokio::test]
    async fn an_alert_goes_to_each_routed_channel_once_and_never_again() {
        let s = setup();
        let store = store_of(&s);
        for &t in &s.torrents[..2] {
            alert(&store, s.search, t);
        }
        let sent = Sent::default();
        let settings = routes(&[Channel::Ntfy, Channel::Email, Channel::Webhook], &[]);
        let r = start(
            &s,
            settings.clone(),
            Updates::default(),
            senders(&ALL, Answer::Ok, &sent),
            quick(),
        );
        r.wiring.wake.notify_one();
        until("both routed channels", || sent.lock().unwrap().len() >= 2).await;
        until("both recorded", || {
            [Channel::Ntfy, Channel::Email].iter().all(|&c| {
                store
                    .notify_state(&format!("alert:{}:2", s.search), code(c))
                    .unwrap()
                    == Some(DeliveryState::Sent)
            })
        })
        .await;
        stop(r).await;
        // Discord is set up but not routed; webhooks aren't routed yet.
        assert_eq!(sent_to(&sent), [Channel::Ntfy, Channel::Email]);
        {
            let (_, n) = &sent.lock().unwrap()[0];
            assert_eq!(n.title, "Shows: 2 new results");
            assert_eq!(n.items.len(), 2);
        }

        // A restart sends nothing again.
        let again = Sent::default();
        let r = start(
            &s,
            settings,
            Updates::default(),
            senders(&ALL, Answer::Ok, &again),
            quick(),
        );
        r.wiring.wake.notify_one();
        alert(&store, s.search, s.torrents[2]);
        r.wiring.wake.notify_one();
        until("the new alert", || again.lock().unwrap().len() >= 2).await;
        stop(r).await;
        let got = again.lock().unwrap();
        assert!(
            got.iter()
                .all(|(_, n)| n.items.len() == 1 && n.items[0].name == "Show.Three"),
            "only the new alert: {got:?}"
        );
    }

    #[tokio::test]
    async fn the_first_start_begins_at_the_newest_alert() {
        let s = setup();
        let store = store_of(&s);
        store
            .connection()
            .execute(
                "DELETE FROM settings WHERE key = 'notify.alerts_through'",
                [],
            )
            .unwrap();
        alert(&store, s.search, s.torrents[0]);
        let sent = Sent::default();
        let r = start(
            &s,
            routes(&[Channel::Ntfy], &[]),
            Updates::default(),
            senders(&ALL, Answer::Ok, &sent),
            quick(),
        );
        until("the cursor", || {
            store.notify_alerts_through().unwrap().is_some()
        })
        .await;
        alert(&store, s.search, s.torrents[1]);
        r.wiring.wake.notify_one();
        until("the new alert", || !sent.lock().unwrap().is_empty()).await;
        stop(r).await;
        let got = sent.lock().unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(
            got[0].1.items[0].name, "Show.Two",
            "not the one from before"
        );
    }

    /// A crash between a send and its record: the next start sends it
    /// once more; one sent again once already is given up.
    #[tokio::test]
    async fn a_crash_between_send_and_record_sends_once_more_at_most() {
        let s = setup();
        let mut store = store_of(&s);
        let payload = |t: i64| {
            serde_json::to_vec(&Payload::Alert {
                saved_search_id: s.search,
                torrent_ids: vec![t],
            })
            .unwrap()
        };
        let now = crate::unix_now();
        // Begun once (crashed during the send) and begun twice.
        for (key, t, begun) in [
            ("alert:x:1", s.torrents[0], 1),
            ("alert:x:2", s.torrents[1], 2),
        ] {
            store
                .notify_claim(key, code(Channel::Ntfy), &payload(t), now)
                .unwrap();
            for _ in 0..begun {
                store.notify_begin(key, code(Channel::Ntfy)).unwrap();
            }
        }
        store.set_notify_alerts_through(i64::MAX).unwrap();
        let sent = Sent::default();
        let r = start(
            &s,
            routes(&[Channel::Ntfy], &[]),
            Updates::default(),
            senders(&ALL, Answer::Ok, &sent),
            quick(),
        );
        until("the re-send", || {
            store
                .notify_state("alert:x:1", code(Channel::Ntfy))
                .unwrap()
                == Some(DeliveryState::Sent)
        })
        .await;
        let stats = r.stats.clone();
        stop(r).await;
        let got = sent.lock().unwrap();
        assert_eq!(got.len(), 1, "once more, and the twice-begun one never");
        assert_eq!(got[0].1.id(), delivery_id("alert:x:1", code(Channel::Ntfy)));
        assert_eq!(
            store
                .notify_state("alert:x:2", code(Channel::Ntfy))
                .unwrap(),
            Some(DeliveryState::Failed)
        );
        assert_eq!(stats.stale.load(Ordering::Relaxed), 1);
    }

    /// §18.7: a private-source result never leaves in any channel's body,
    /// title, link or headers' text; the shared one does.
    #[tokio::test]
    async fn a_private_source_result_never_appears_in_an_outgoing_body() {
        let s = setup();
        let store = store_of(&s);
        set_flag(&store, s.torrents[0], flags::PRIVATE_SOURCE);
        set_flag(&store, s.torrents[2], flags::PRIVATE);
        for &t in &s.torrents {
            alert(&store, s.search, t);
        }
        let private_hash = |t: i64| {
            let hash = store.torrent(t).unwrap().unwrap().info_hash.0;
            hash.iter().map(|b| format!("{b:02x}")).collect::<String>()
        };
        let secrets = [
            "Show.One".to_owned(),
            private_hash(s.torrents[0]),
            "Show.Three".to_owned(),
            private_hash(s.torrents[2]),
        ];
        let sent = Sent::default();
        let r = start(
            &s,
            routes(&[Channel::Ntfy], &[]),
            Updates::default(),
            senders(&ALL, Answer::Ok, &sent),
            quick(),
        );
        r.wiring.wake.notify_one();
        until("the alert", || !sent.lock().unwrap().is_empty()).await;
        stop(r).await;
        let n = sent.lock().unwrap()[0].1.clone();
        assert_eq!(n.withheld(), 2);
        let email = email::Email::new(&email::EmailConfig::new(
            "mail.example.com".to_owned(),
            email::SmtpSecurity::Tls,
            "a@example.com".to_owned(),
            vec!["b@example.com".to_owned()],
        ))
        .unwrap();
        let bodies = [
            ("ntfy", format!("{}\n{}", n.title, Ntfy::message(&n))),
            ("discord", Discord::payload(&n).to_string()),
            ("webhook", Webhook::payload(&n).to_string()),
            ("email", email_text(&email.message(&n).unwrap())),
        ];
        for (channel, body) in &bodies {
            for secret in &secrets {
                assert!(!body.contains(secret.as_str()), "{channel} leaked {secret}");
            }
            assert!(body.contains("Show.Two"), "{channel} has the shared one");
        }
        assert!(n.link.is_none());
    }

    /// An email's headers and its parts decoded (both are base64).
    fn email_text(wire: &[u8]) -> String {
        use base64::Engine as _;
        let wire = String::from_utf8_lossy(wire).replace("\r\n", "\n");
        let mut text = String::new();
        for (i, chunk) in wire
            .split("Content-Transfer-Encoding: base64\n\n")
            .enumerate()
        {
            if i == 0 {
                text.push_str(chunk);
                continue;
            }
            let b64: String = chunk.lines().take_while(|l| !l.starts_with("--")).collect();
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(b64.trim())
                .unwrap();
            text.push_str(&String::from_utf8(decoded).unwrap());
        }
        assert!(text.len() > wire.len() / 4, "parts decoded");
        text
    }

    /// Everything private: the notification names none of it.
    #[tokio::test]
    async fn an_all_private_alert_says_only_how_many() {
        let s = setup();
        let store = store_of(&s);
        set_flag(&store, s.torrents[0], flags::PRIVATE_SOURCE);
        alert(&store, s.search, s.torrents[0]);
        let sent = Sent::default();
        let r = start(
            &s,
            routes(&[Channel::Discord], &[]),
            Updates::default(),
            senders(&ALL, Answer::Ok, &sent),
            quick(),
        );
        r.wiring.wake.notify_one();
        until("the alert", || !sent.lock().unwrap().is_empty()).await;
        stop(r).await;
        let n = sent.lock().unwrap()[0].1.clone();
        let body = Discord::payload(&n).to_string();
        assert!(!body.contains("Show.One"));
        assert!(n.body.contains("kept on this computer"), "{}", n.body);
    }

    /// A result hidden by a rule (or no longer served) between the claim
    /// and the send is left out; with nothing left, nothing is sent.
    #[tokio::test]
    async fn a_result_hidden_between_claim_and_send_is_left_out() {
        let s = setup();
        let mut store = store_of(&s);
        let now = crate::unix_now();
        let claim = |store: &mut Store, key: &str, ids: Vec<i64>| {
            let payload = serde_json::to_vec(&Payload::Alert {
                saved_search_id: s.search,
                torrent_ids: ids,
            })
            .unwrap();
            store
                .notify_claim(key, code(Channel::Email), &payload, now)
                .unwrap();
        };
        claim(&mut store, "alert:h:1", vec![s.torrents[0], s.torrents[1]]);
        claim(&mut store, "alert:h:2", vec![s.torrents[2]]);
        // Hidden by a rule, and no longer served (a list's judgment).
        set_flag(&store, s.torrents[0], flags::HIDDEN);
        set_flag(&store, s.torrents[2], flags::LIST_PENDING);
        store.set_notify_alerts_through(i64::MAX).unwrap();
        let sent = Sent::default();
        let r = start(
            &s,
            routes(&[Channel::Email], &[]),
            Updates::default(),
            senders(&ALL, Answer::Ok, &sent),
            quick(),
        );
        until("both handled", || {
            store.notify_pending(10).unwrap().is_empty()
        })
        .await;
        let stats = r.stats.clone();
        stop(r).await;
        let got = sent.lock().unwrap();
        assert_eq!(got.len(), 1);
        let names: Vec<&str> = got[0].1.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["Show.Two"]);
        assert_eq!(
            store
                .notify_state("alert:h:2", code(Channel::Email))
                .unwrap(),
            Some(DeliveryState::Empty)
        );
        assert_eq!(stats.empty.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_full_inbox_counts_and_drops_without_waiting() {
        let (tx, _rx) = mpsc::channel(INBOX);
        let stats = Arc::new(DispatchStats::default());
        let inbox = Inbox {
            tx,
            stats: stats.clone(),
        };
        let event = |state| UpdatesEvent {
            state,
            version: Some("1.2.3".into()),
            bytes_done: None,
            bytes_total: None,
            error: None,
        };
        let started = Instant::now();
        for _ in 0..INBOX + 5 {
            inbox.offer(&event(UpdatesState::Available));
        }
        // States no notification is sent for aren't queued at all.
        inbox.offer(&event(UpdatesState::Downloading));
        assert_eq!(stats.dropped.load(Ordering::Relaxed), 5);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    /// A channel that never answers holds back neither the percolator's
    /// wake nor the update engine's inbox, and a stop still ends within
    /// its deadline, leaving the send pending for the next start.
    #[tokio::test]
    async fn a_stalled_channel_blocks_nothing_and_a_stop_ends_in_time() {
        let s = setup();
        let store = store_of(&s);
        alert(&store, s.search, s.torrents[0]);
        let sent = Sent::default();
        let r = start(
            &s,
            routes(&[Channel::Ntfy], &[Channel::Ntfy]),
            Updates {
                notify_before: true,
                ..Updates::default()
            },
            senders(&ALL, Answer::Stall, &sent),
            quick(),
        );
        r.wiring.wake.notify_one();
        until("the stalled send", || !sent.lock().unwrap().is_empty()).await;
        let started = Instant::now();
        for _ in 0..(INBOX * 2) {
            r.wiring.wake.notify_one();
            r.wiring.inbox.offer(&UpdatesEvent {
                state: UpdatesState::Available,
                version: Some("9.9.9".into()),
                bytes_done: None,
                bytes_total: None,
                error: None,
            });
        }
        assert!(started.elapsed() < Duration::from_secs(1), "nothing waited");
        let stats = r.stats.clone();
        let deadline = quick().stop_deadline;
        let started = Instant::now();
        stop(r).await;
        // The send under way gets its deadline, and no more (with a margin
        // for a slow runner).
        let took = started.elapsed();
        assert!(
            took >= deadline && took < deadline + Duration::from_secs(3),
            "{took:?}"
        );
        assert!(
            stats.dropped.load(Ordering::Relaxed) > 0,
            "the full inbox dropped"
        );
        assert_eq!(
            store
                .notify_state(&format!("alert:{}:1", s.search), code(Channel::Ntfy))
                .unwrap(),
            Some(DeliveryState::Pending),
            "left for the next start"
        );
    }

    /// What every update publisher calls (the Unix engine and Windows'
    /// notifier) reaches the running dispatcher, and nothing once it's
    /// cleared at a stop.
    #[tokio::test]
    async fn an_offered_update_reaches_the_dispatcher() {
        let s = setup();
        let mut store = store_of(&s);
        store.set_notify_alerts_through(i64::MAX).unwrap();
        let sent = Sent::default();
        let r = start(
            &s,
            routes(&[], &[Channel::Ntfy]),
            Updates {
                notify_before: true,
                ..Updates::default()
            },
            senders(&ALL, Answer::Ok, &sent),
            quick(),
        );
        let event = |v: &str| UpdatesEvent {
            state: UpdatesState::Available,
            version: Some(v.into()),
            bytes_done: None,
            bytes_total: None,
            error: None,
        };
        tee_updates(Some(r.wiring.inbox.clone()));
        offer_update(&event("3.0.0"));
        tee_updates(None);
        offer_update(&event("3.0.1"));
        until("the offered one", || {
            store
                .notify_state("update:available:3.0.0", code(Channel::Ntfy))
                .unwrap()
                == Some(DeliveryState::Sent)
        })
        .await;
        stop(r).await;
        assert_eq!(sent.lock().unwrap().len(), 1, "none after the clear");
        assert_eq!(
            store
                .notify_state("update:available:3.0.1", code(Channel::Ntfy))
                .unwrap(),
            None
        );
    }

    /// What an older version makes of a queued update, as 0.6.x declares it.
    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    enum OldPayload {
        Update(OldNote),
    }
    #[derive(Debug, PartialEq, Deserialize)]
    struct OldNote {
        what: String,
        version: String,
    }

    fn ended(state: UpdatesState, version: &str, error: Option<&str>) -> UpdatesEvent {
        UpdatesEvent {
            state,
            version: Some(version.into()),
            bytes_done: None,
            bytes_total: None,
            error: error.map(String::from),
        }
    }

    /// A queued notification about a rollback is read by an older version,
    /// which knows no rollbacks, and one an older version queued is read here.
    #[test]
    fn a_queued_rollback_is_read_both_ways() {
        let running = env!("LODESTAR_BUILD_VERSION");
        for (event, rollback) in [
            (
                ended(UpdatesState::Failed, running, Some("busy")),
                EndNote::RollbackNotDone,
            ),
            (
                ended(UpdatesState::Failed, running, Some("rollback_pending")),
                EndNote::RollbackPending,
            ),
            (
                ended(UpdatesState::RolledBack, "9.9.9", Some("manual")),
                EndNote::RollbackDone,
            ),
            (
                ended(UpdatesState::Failed, "9.9.9", Some("install_restart")),
                EndNote::InstallRestart,
            ),
        ] {
            let note = UpdateNote::of(&event).unwrap();
            assert_eq!(note.end, Some(rollback));
            let version = note.version.clone();
            let bytes = serde_json::to_vec(&Payload::Update(note)).unwrap();
            assert_eq!(
                serde_json::from_slice::<OldPayload>(&bytes).unwrap(),
                OldPayload::Update(OldNote {
                    what: "failed".into(),
                    version,
                })
            );
        }
        let old = br#"{"kind":"update","what":"failed","version":"0.6.0"}"#;
        assert_eq!(
            serde_json::from_slice::<Payload>(old).unwrap(),
            Payload::Update(UpdateNote {
                what: UpdateWhat::Failed,
                version: "0.6.0".into(),
                end: None,
            })
        );
    }

    /// A second Roll back that didn't happen is told too, on the same version;
    /// a second try to install a version isn't.
    #[test]
    fn each_rollback_is_told_and_each_version_once() {
        let running = env!("LODESTAR_BUILD_VERSION");
        let note = |version: &str| {
            UpdateNote::of(&ended(UpdatesState::Failed, version, Some("io"))).unwrap()
        };
        assert_ne!(note(running).once(NOW), note(running).once(NOW + 60));
        assert_eq!(note("9.9.9").once(NOW), note("9.9.9").once(NOW + 60));
    }

    /// An install stays one: a newer version's, the running version's from a
    /// queue on Linux, and a rollback after a failed health check.
    #[test]
    fn an_install_that_failed_isnt_told_as_a_rollback() {
        let running = env!("LODESTAR_BUILD_VERSION");
        for event in [
            ended(UpdatesState::Failed, "9.9.9", Some("io")),
            ended(UpdatesState::Failed, running, Some("not_candidate")),
            ended(UpdatesState::Failed, running, Some("unknown_version")),
            ended(UpdatesState::Failed, running, Some("version_skipped")),
            ended(UpdatesState::RolledBack, "9.9.9", Some("selftest")),
            ended(UpdatesState::RolledBack, "9.9.9", None),
        ] {
            assert_eq!(UpdateNote::of(&event).unwrap().end, None, "{event:?}");
        }
    }

    /// Each end of a rollback in its own words, once, though an install of
    /// the same version failed before.
    #[tokio::test]
    async fn a_rollback_is_told_in_its_own_words() {
        let s = setup();
        let mut store = store_of(&s);
        store.set_notify_alerts_through(i64::MAX).unwrap();
        let sent = Sent::default();
        let running = env!("LODESTAR_BUILD_VERSION");
        let r = start(
            &s,
            routes(&[], &[Channel::Discord]),
            Updates {
                notify_failure: true,
                ..Updates::default()
            },
            senders(&ALL, Answer::Ok, &sent),
            quick(),
        );
        for e in [
            ended(UpdatesState::Failed, running, Some("not_candidate")),
            ended(UpdatesState::Failed, running, Some("busy")),
            ended(UpdatesState::Failed, running, Some("rollback_pending")),
            ended(UpdatesState::RolledBack, "9.9.9", Some("manual")),
            ended(UpdatesState::Failed, "9.9.9", Some("install_restart")),
        ] {
            r.wiring.inbox.offer(&e);
        }
        until("all five", || sent.lock().unwrap().len() >= 5).await;
        stop(r).await;
        let mut got: Vec<(String, String)> = sent
            .lock()
            .unwrap()
            .iter()
            .map(|(_, n)| (n.title.clone(), n.body.clone()))
            .collect();
        got.sort();
        let mut want = vec![
            (
                format!("Lodestar couldn't update to {running}"),
                "The update didn't finish, and Lodestar kept the version it had. See Settings \u{2192} \
                 Updates."
                    .to_owned(),
            ),
            (
                "Lodestar didn't roll back".to_owned(),
                format!(
                    "The rollback didn't happen, and nothing was changed. Lodestar stays on {running}. \
                     See Settings \u{2192} Updates."
                ),
            ),
            (
                "Restart Windows to finish the rollback".to_owned(),
                "Lodestar's rollback finishes at the next start of Windows. Until then Lodestar may \
                 not run."
                    .to_owned(),
            ),
            (
                "Restart Windows to finish the update".to_owned(),
                "Lodestar 9.9.9 is installed. Restart Windows to finish it.".to_owned(),
            ),
            (
                "Lodestar rolled back from 9.9.9".to_owned(),
                "The rollback you asked for is done.".to_owned(),
            ),
        ];
        want.sort();
        assert_eq!(got, want);
    }

    #[tokio::test]
    async fn an_update_is_sent_once_when_its_switch_is_on() {
        let s = setup();
        let mut store = store_of(&s);
        store.set_notify_alerts_through(i64::MAX).unwrap();
        let sent = Sent::default();
        let event = |state, v: &str| UpdatesEvent {
            state,
            version: Some(v.into()),
            bytes_done: None,
            bytes_total: None,
            error: None,
        };
        let r = start(
            &s,
            routes(&[], &[Channel::Discord, Channel::Webhook]),
            Updates {
                notify_before: true,
                notify_after: false,
                notify_failure: true,
                ..Updates::default()
            },
            senders(&ALL, Answer::Ok, &sent),
            quick(),
        );
        for e in [
            event(UpdatesState::Available, "2.0.0"),
            event(UpdatesState::Available, "2.0.0"),
            event(UpdatesState::Done, "2.0.0"),
            event(UpdatesState::Failed, "2.0.1"),
        ] {
            r.wiring.inbox.offer(&e);
        }
        until("both", || sent.lock().unwrap().len() >= 2).await;
        until("recorded", || {
            store
                .notify_state("update:failed:2.0.1", code(Channel::Discord))
                .unwrap()
                == Some(DeliveryState::Sent)
        })
        .await;
        stop(r).await;
        let titles: Vec<String> = sent
            .lock()
            .unwrap()
            .iter()
            .map(|(c, n)| {
                assert_eq!(*c, Channel::Discord, "webhooks aren't routed yet");
                n.title.clone()
            })
            .collect();
        assert_eq!(
            titles,
            [
                "Lodestar 2.0.0 is available",
                "Lodestar couldn't update to 2.0.1"
            ],
            "once each; \"after\" is off"
        );
    }

    #[tokio::test]
    async fn a_failed_send_is_recorded_and_not_retried_later() {
        let s = setup();
        let store = store_of(&s);
        alert(&store, s.search, s.torrents[0]);
        let sent = Sent::default();
        let r = start(
            &s,
            routes(&[Channel::Email], &[]),
            Updates::default(),
            senders(&ALL, Answer::Fail, &sent),
            quick(),
        );
        r.wiring.wake.notify_one();
        let key = format!("alert:{}:1", s.search);
        until("the failure", || {
            store.notify_state(&key, code(Channel::Email)).unwrap() == Some(DeliveryState::Failed)
        })
        .await;
        stop(r).await;
        assert_eq!(sent.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_delivery_keeps_its_id() {
        assert_eq!(delivery_id("alert:1:2", 2), delivery_id("alert:1:2", 2));
        assert_ne!(delivery_id("alert:1:2", 2), delivery_id("alert:1:2", 4));
        assert_eq!(delivery_id("k", 1).len(), 32);
    }
}
