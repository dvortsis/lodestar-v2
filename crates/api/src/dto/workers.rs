//! `/workers` (architecture §19.6, §19.7): the remote workers Settings →
//! Workers shows, the one-time join token and the admin's actions.
//!
//! **What never appears here:** a join token outside
//! [`WorkerTokenCreated`] (the one response that carries it), a peer
//! address (§18.7), certificate material, or a credential. A worker's
//! external IP is its own egress as it reported it (§19.7 shows it), not a
//! peer's.
//!
//! Fields a later slice fills (version, uptime, egress, assigned shards,
//! per-minute throughput) are left out rather than faked.

use std::fmt;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::REDACTED;

/// A worker's state as Settings → Workers shows it (icon + text).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum WorkerStatus {
    /// Connected and taking work.
    Online,
    /// Finishing the leases it holds, then it stops (§19.6).
    Draining,
    /// Connected, taking no new work until resumed.
    Paused,
    /// Joined, not connected now.
    Offline,
    /// Quarantined (§19.4): it gets no work and what it sends is refused,
    /// connected or not, until it's released. Purge it to delete what it
    /// stored. See `quarantine`.
    Quarantined,
}

/// Why a worker is quarantined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuarantineReason {
    /// The admin quarantined it.
    Admin,
    /// Its saved standing couldn't be read, so it's treated as quarantined
    /// until released.
    Unreadable,
    /// This server fetched the info dict of one of its results itself, and
    /// what the worker said of it didn't match (re-verification, about one
    /// result in 200).
    ReverifyFailed,
}

/// A worker's quarantine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WorkerQuarantine {
    /// Unix seconds; null when its saved standing couldn't be read.
    #[schema(required = true)]
    pub since: Option<i64>,
    pub reason: QuarantineReason,
}

/// Whether a worker may run the DHT (§19.5 placement pins). `off` keeps
/// fetch and prepare.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum DhtPin {
    Auto,
    Off,
}

/// A worker's crawl intensity (§19.5: each worker has its own).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum WorkerIntensity {
    Low,
    Balanced,
    Aggressive,
}

/// A worker's resource budget. 0 means no cap beyond the defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WorkerBudget {
    /// CPU share in ‰, 1–1000.
    pub cpu_permille: u16,
    /// Download cap in kB/s. Not supported yet: a saved one changes nothing.
    pub down_kbps: u32,
    /// Memory cap in MB.
    pub ram_mb: u32,
    /// Upload cap in kB/s. Not supported yet: a saved one changes nothing.
    pub up_kbps: u32,
}

/// A worker's resource budget as a `PATCH` sets it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WorkerBudgetPatch {
    /// CPU share in ‰, 1–1000.
    pub cpu_permille: u16,
    /// Not supported yet: leave it out. A value is refused (422).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub down_kbps: Option<u32>,
    /// Memory cap in MB.
    pub ram_mb: u32,
    /// Not supported yet: leave it out. A value is refused (422).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub up_kbps: Option<u32>,
}

/// One worker. Live values are null while it has not connected since the
/// coordinator started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Worker {
    pub budget: WorkerBudget,
    /// Keys claimed, as the worker last reported (its counter).
    #[schema(required = true)]
    pub claimed: Option<u64>,
    /// The worker's clock minus the coordinator's, in ms.
    #[schema(required = true)]
    pub clock_offset_ms: Option<i64>,
    /// More than 60 s off (§19.3): fix NTP on the worker.
    pub clock_skewed: bool,
    /// Unix seconds when its current session started; null while it
    /// isn't connected.
    #[schema(required = true)]
    pub connected_since: Option<i64>,
    /// CPU use in ‰, as last reported.
    #[schema(required = true)]
    pub cpu_permille: Option<u16>,
    pub dht: DhtPin,
    /// The name the admin gave it here (`PATCH`), shown in place of
    /// `name`; null when none is set. `name` and `id` don't change.
    #[schema(required = true)]
    pub display_name: Option<String>,
    /// A drain stands and the worker isn't connected: it stops again each
    /// time it starts, until it's resumed or the main Lodestar restarts (a
    /// drain isn't saved; a pause is). `status` then says `offline`, or
    /// `quarantined` for one that is quarantined too.
    pub drained: bool,
    /// The public addresses the worker reported for itself (its egress),
    /// at most 8. Never a peer's.
    pub external_ips: Vec<String>,
    /// Metadata fetched, as the worker last reported.
    #[schema(required = true)]
    pub fetched: Option<u64>,
    /// The worker's id in this cluster.
    pub id: u32,
    pub intensity: WorkerIntensity,
    /// Unix seconds of its last message; null if not seen since start.
    #[schema(required = true)]
    pub last_seen_at: Option<i64>,
    /// Leases it holds now.
    pub leases: u64,
    /// The name it joined with (its certificate's); null when the
    /// coordinator has no certificate on record for it.
    #[schema(required = true)]
    pub name: Option<String>,
    /// Paused by the admin: it gets no new work until resumed, and stays
    /// paused across reconnects and restarts. Set while offline too, when
    /// `status` can only say `offline`.
    pub paused: bool,
    /// Fetch-pool cap in keys, 1–1,000,000.
    pub pool_cap: u32,
    /// Torrents processed, as the worker last reported.
    #[schema(required = true)]
    pub processed: Option<u64>,
    /// Resident memory in MB, as last reported.
    #[schema(required = true)]
    pub rss_mb: Option<u32>,
    /// Quarantined (§19.4): since when and why; null when it isn't. While
    /// it's set, `status` is `quarantined`.
    #[schema(required = true)]
    pub quarantine: Option<WorkerQuarantine>,
    /// Bytes waiting in its on-disk spool (§19.6).
    #[schema(required = true)]
    pub spool_bytes: Option<u64>,
    pub status: WorkerStatus,
    /// The app version the worker reported when it connected, kept while
    /// it's offline; its own word. Null for a worker that hasn't reported
    /// one (a build older than 0.5.0's protocol minor 2).
    #[schema(required = true)]
    pub version: Option<String>,
    /// The worker said its VPN, the one network interface it crawls
    /// through, is down: it stays connected but crawls nothing until the
    /// interface is back. Its own word; false while it's offline, and for
    /// a worker that never says (a build older than protocol minor 3).
    pub vpn_down: bool,
}

/// `GET /workers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WorkerList {
    /// Workers are on (`[cluster] enabled`) and the cluster port is serving.
    pub allowed: bool,
    /// Why the cluster port couldn't open, while workers are on and
    /// it's being tried again; null otherwise (X-cluster-start-retry). While
    /// it's set, `allowed` is false: the port isn't serving.
    #[schema(required = true)]
    pub start_failure: Option<ClusterStartFailure>,
    /// Of `workers`, how many are offline and not `drained`: one that was
    /// told to stop is no problem to report. Counted here, with `skewed`, so
    /// every screen shows the server's number (`docs/metrics.md`).
    pub offline: u64,
    /// Of `workers`, connected ones whose clock is off: `clock_skewed` and
    /// not offline (an offline worker's clock isn't being read).
    pub skewed: u64,
    /// Every joined worker, by id. Empty on a single machine.
    pub workers: Vec<Worker>,
}

impl WorkerList {
    /// The list with its counts, which are always taken from `workers`.
    pub fn new(
        allowed: bool,
        start_failure: Option<ClusterStartFailure>,
        workers: Vec<Worker>,
    ) -> Self {
        let offline = workers
            .iter()
            .filter(|w| w.status == WorkerStatus::Offline && !w.drained)
            .count() as u64;
        let skewed = workers
            .iter()
            .filter(|w| w.clock_skewed && w.status != WorkerStatus::Offline)
            .count() as u64;
        Self {
            allowed,
            start_failure,
            offline,
            skewed,
            workers,
        }
    }
}

/// A cluster port that couldn't open, and when it's tried next. Fixed
/// labels only: never error text, an address, a path or key material.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ClusterStartFailure {
    pub step: ClusterStartStep,
    pub kind: ClusterStartKind,
    /// When it's tried again, in unix seconds.
    pub next_retry_at: i64,
}

/// What the cluster port was doing when it failed to open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClusterStartStep {
    /// Binding `cluster.listen`.
    Bind,
    /// Opening the store.
    Store,
    /// Opening the secrets key.
    Secrets,
    /// Opening the cluster's certificate authority.
    Pki,
    /// Reading the workers saved as paused.
    Pauses,
    /// Starting the server.
    Server,
}

impl ClusterStartStep {
    /// The label, as the API and the `cluster.start_failed` log line say it.
    pub fn as_str(self) -> &'static str {
        match self {
            ClusterStartStep::Bind => "bind",
            ClusterStartStep::Store => "store",
            ClusterStartStep::Secrets => "secrets",
            ClusterStartStep::Pki => "pki",
            ClusterStartStep::Pauses => "pauses",
            ClusterStartStep::Server => "server",
        }
    }
}

/// Why the cluster port failed to open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClusterStartKind {
    /// Another program holds the port.
    AddrInUse,
    /// The address isn't one of this machine's.
    AddrNotAvailable,
    /// Not allowed to bind the port, or to read a file.
    PermissionDenied,
    /// Another I/O error.
    Io,
    /// The store couldn't be read or written.
    Store,
    /// The secrets key couldn't be opened.
    Secrets,
    /// A certificate or key couldn't be built or checked.
    Tls,
    /// Stored cluster data is damaged.
    Corrupt,
    /// The system's random source failed.
    Random,
    /// Another certificate-authority error.
    Pki,
    /// The background task opening it failed.
    TaskFailed,
}

impl ClusterStartKind {
    /// The label, as the API and the `cluster.start_failed` log line say it.
    pub fn as_str(self) -> &'static str {
        match self {
            ClusterStartKind::AddrInUse => "addr_in_use",
            ClusterStartKind::AddrNotAvailable => "addr_not_available",
            ClusterStartKind::PermissionDenied => "permission_denied",
            ClusterStartKind::Io => "io",
            ClusterStartKind::Store => "store",
            ClusterStartKind::Secrets => "secrets",
            ClusterStartKind::Tls => "tls",
            ClusterStartKind::Corrupt => "corrupt",
            ClusterStartKind::Random => "random",
            ClusterStartKind::Pki => "pki",
            ClusterStartKind::TaskFailed => "task_failed",
        }
    }
}

/// `POST /workers/tokens`. `Debug` redacts the password.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateWorkerToken {
    /// The new worker's name: 1–63 lowercase letters, digits and hyphens,
    /// not starting or ending with a hyphen. It goes in its certificate.
    pub name: String,
    /// The admin password: a join token admits a machine to the cluster,
    /// so it's confirmed like an API key (428 `confirm_required` without
    /// it, 401 `bad_password` when wrong).
    #[serde(default)]
    #[schema(nullable = false)]
    pub password: Option<String>,
}

impl fmt::Debug for CreateWorkerToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateWorkerToken")
            .field("name", &self.name)
            .field("password", &REDACTED)
            .finish()
    }
}

/// Ready-to-copy ways to join with the token (§19.6). Most hold the
/// token, so they're shown once with it. `Debug` redacts every one.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct JoinCommands {
    /// `lodestar worker`, given the token on standard input. The token is
    /// in the line, so it lands in the shell's history; it's single use
    /// and expires in 15 minutes. `cli_read` keeps it out.
    pub cli: String,
    /// The same as a bash line, reading the token from a hidden prompt
    /// (`read -rs`) in a subshell: paste the token when asked. Nothing
    /// secret is in the line, and the token leaves with the subshell.
    pub cli_read: String,
    /// A compose service.
    pub compose: String,
    /// A `docker run` line. Remove `LODESTAR_TOKEN` once the worker has
    /// joined (it's spent; the worker warns about it at each start).
    pub docker_run: String,
    /// What to enter in the Unraid "Lodestar Worker" template.
    pub unraid: String,
    /// What to enter in the Windows installer's "Join an existing
    /// Lodestar".
    pub windows: String,
}

impl fmt::Debug for JoinCommands {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JoinCommands").finish_non_exhaustive()
    }
}

/// The one response that carries a join token. It can't be read back:
/// only its hash is kept. `Debug` redacts the token and the commands.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WorkerTokenCreated {
    /// The cluster address workers dial, `https://host:port`.
    pub address: String,
    pub commands: JoinCommands,
    /// Unix seconds; 15 minutes from now.
    pub expires_at: i64,
    pub name: String,
    /// The `lsj1…` token: single use, for this name only.
    pub token: String,
}

impl fmt::Debug for WorkerTokenCreated {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkerTokenCreated")
            .field("address", &self.address)
            .field("commands", &self.commands)
            .field("expires_at", &self.expires_at)
            .field("name", &self.name)
            .field("token", &REDACTED)
            .finish()
    }
}

/// `POST /workers/{id}/revoke`: what revoking did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WorkerRevoked {
    /// Certificates invalidated now.
    pub certificates: u64,
    /// Seconds until its connection is closed, at most: one heartbeat.
    pub gone_within_secs: u32,
    pub id: u32,
    /// Leases taken back and offered to other workers.
    pub leases_returned: u64,
    #[schema(required = true)]
    pub name: Option<String>,
}

/// `PATCH /workers/{id}`: any of these; absent fields are kept. `budget`
/// is sent whole, both fields.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub budget: Option<WorkerBudgetPatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub dht: Option<DhtPin>,
    /// The name shown for it here, trimmed: 1–64 characters on one line,
    /// with no control or invisible formatting characters. `null` or `""`
    /// removes it.
    #[serde(
        default,
        deserialize_with = "super::user_items::nullable",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Option<String>, nullable = true)]
    pub display_name: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub intensity: Option<WorkerIntensity>,
    /// 1–1,000,000 keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub pool_cap: Option<u32>,
}

/// `POST /workers/{id}/release`. `Debug` redacts the password.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerRelease {
    /// The admin password: a release undoes a protective action, so it's
    /// confirmed fresh (428 `confirm_required` without it, 401
    /// `bad_password` when wrong).
    #[serde(default)]
    #[schema(nullable = false)]
    pub password: Option<String>,
}

impl fmt::Debug for WorkerRelease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkerRelease")
            .field("password", &REDACTED)
            .finish()
    }
}

/// `POST /workers/{id}/purge`. `Debug` redacts the password.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkerPurgeRequest {
    /// The admin password, checked fresh: a purge can't be undone.
    #[serde(default)]
    #[schema(nullable = false)]
    pub password: Option<String>,
    /// Also delete the remote torrents no worker is recorded for (written
    /// by v0.5.2 with workers on, before Lodestar recorded which worker
    /// stored what). See `unattributed` in the preview.
    #[serde(default)]
    pub unattributed: bool,
}

impl fmt::Debug for WorkerPurgeRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkerPurgeRequest")
            .field("password", &REDACTED)
            .field("unattributed", &self.unattributed)
            .finish()
    }
}

/// Stored torrents counted for a purge.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PurgeTorrents {
    /// Torrents deleted.
    pub torrents: u64,
    /// Of those, ones that also hold a source's claims, deleted with them
    /// (the source stores the key again as an unverified item if it
    /// reports it again).
    pub with_claims: u64,
}

/// `GET /workers/{id}/purge/preview`: what purging the worker would do if
/// it ran now (§10.10.7: shown before you commit). Nothing is changed.
///
/// A purge revokes the worker (it can't reconnect), refuses anything it
/// sends from then on, and deletes every torrent its records stored, its
/// floor reports and its Insights rows. It can't be undone. Torrents it
/// stored stay in the have-filter: they come back only if rediscovered,
/// fetched and judged again by another worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WorkerPurgePreview {
    pub id: u32,
    /// Its certificate's name; null when none is on record.
    #[schema(required = true)]
    pub name: Option<String>,
    /// Still holding a certificate that stands: the purge revokes it.
    pub revokes: bool,
    /// What its records stored, deleted.
    pub stored: PurgeTorrents,
    /// Of `stored`, your own imports the worker completed (it fetched the
    /// metadata a partial import lacked): purging the worker deletes those
    /// imports too.
    pub upgraded: u64,
    /// Remote torrents no worker is recorded for, deleted too when the
    /// purge asks for `unattributed`. Null unless the preview asked
    /// (`?unattributed=true`): counting them reads the whole store.
    #[schema(required = true)]
    pub unattributed: Option<PurgeTorrents>,
    /// Torrents the purge deletes without `unattributed`.
    pub total: u64,
    /// Torrents the purge deletes with `unattributed`; null when
    /// `unattributed` is.
    #[schema(required = true)]
    pub total_with_unattributed: Option<u64>,
}

impl WorkerPurgePreview {
    /// The preview with its totals, which are always taken from the counts.
    pub fn new(
        id: u32,
        name: Option<String>,
        revokes: bool,
        stored: PurgeTorrents,
        upgraded: u64,
        unattributed: Option<PurgeTorrents>,
    ) -> Self {
        Self {
            id,
            name,
            revokes,
            stored,
            upgraded,
            unattributed,
            total: stored.torrents,
            total_with_unattributed: unattributed
                .map(|u| stored.torrents.saturating_add(u.torrents)),
        }
    }
}
