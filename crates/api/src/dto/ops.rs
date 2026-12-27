//! `/stats`, `/crawler`, `/sources` and `/network/check` (architecture
//! §9, §10.9's global bar, §10.10's network check, §18.8): the process's
//! summary numbers and its controls. Field meanings and units are in
//! `docs/metrics.md` §7.6; a value that can't be measured is `null`,
//! never 0.

use super::events::CrawlWait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

/// How hard the crawler works (§5), as `/settings/crawler` has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum CrawlerIntensity {
    Low,
    Balanced,
    Aggressive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum CrawlerState {
    Running,
    Paused,
    /// X-vpn-bind: the network interface the crawl is limited to is
    /// missing or down, so nothing is crawled (whatever `paused` says).
    #[serde(rename = "vpn_down")]
    VpnDown,
    /// Not started: the question before the first crawl isn't answered, or
    /// its answer applies at the next start (`GET /crawler/start`).
    Waiting,
}

/// `GET /crawler/start`: the question before the first crawl, "Do you use
/// a VPN?", and what helps to answer it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(example = json!({
    "container": false,
    "interfaces": [],
    "restart_required": false,
    "waiting": false
}))]
pub struct CrawlStart {
    /// The question is open: nothing crawls until `POST /crawler/start`
    /// answers it. False once answered, and on an instance that was never
    /// asked.
    pub waiting: bool,
    /// Answered, and the crawl starts when Lodestar restarts: the answer
    /// chose an interface, which only a start applies.
    pub restart_required: bool,
    /// Lodestar runs in a container.
    pub container: bool,
    /// The network interfaces that are up and have an address, likely
    /// VPNs first. Empty unless `waiting`.
    #[schema(inline)]
    pub interfaces: Vec<FoundInterface>,
}

/// One interface the crawl could be limited to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FoundInterface {
    pub name: String,
    #[schema(required = true)]
    pub address: Option<String>,
    /// It looks like a VPN's: a tunnel, not a network card. A guess, to
    /// sort by.
    pub vpn: bool,
}

/// `POST /crawler/start`: the answer. It starts the first crawl.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(example = json!({ "vpn": false }))]
pub struct CrawlAnswer {
    pub vpn: bool,
    /// With `vpn`: the interface to limit the crawl to, saved as
    /// `crawler.interface`. Without it the crawl uses the usual route, as
    /// in a container that goes through a VPN container.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
}

/// X-vpn-bind: whether the crawl's interface can be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum InterfaceState {
    Up,
    Down,
}

/// X-vpn-bind: the network interface the crawl is limited to
/// (`dht.interface` in `config.toml`, as this start applied it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(example = json!({ "interface": "wg0", "reason": "missing", "state": "down" }))]
pub struct CrawlerInterface {
    pub interface: String,
    #[schema(inline)]
    pub state: InterfaceState,
    /// Why it's down: `missing`, `down`, `no_address`, `bind_failed`,
    /// `unsupported`, or on Windows `weak_host_send`, `forwarding` or
    /// `host_model_unreadable`. Null while it's up.
    #[schema(required = true)]
    pub reason: Option<String>,
}

/// The DHT node's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DhtStatus {
    /// It has a routing table to crawl from.
    pub bootstrapped: bool,
    /// Queries awaiting an answer.
    pub outstanding: u64,
    /// Nodes across its routing tables.
    pub routing_nodes: u64,
}

/// The metadata-fetch pool's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FetchStatus {
    /// Fetches running now.
    pub in_flight: u64,
    /// Peer lookups out.
    pub lookups: u64,
    /// Keys waiting for a fetch slot or for peers.
    pub queued: u64,
}

/// `GET /crawler`, and the answer to every crawler control.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[schema(example = json!({
    "dht": { "bootstrapped": true, "outstanding": 212, "routing_nodes": 3104 },
    "fetch": { "in_flight": 388, "lookups": 120, "queued": 15022 },
    "interface": null,
    "intensity": "balanced",
    "intensity_env": null,
    "paused": false,
    "since": 1792677600,
    "state": "running"
}))]
pub struct CrawlerStatus {
    /// Null when the DHT is off or hasn't started yet.
    #[schema(required = true)]
    pub dht: Option<DhtStatus>,
    pub fetch: FetchStatus,
    /// X-vpn-bind: the interface the crawl is limited to. Null: any
    /// route.
    #[schema(required = true)]
    pub interface: Option<CrawlerInterface>,
    #[schema(inline)]
    pub intensity: CrawlerIntensity,
    /// The environment variable that sets the intensity, which then
    /// can't be changed here; null when it can.
    #[schema(required = true)]
    pub intensity_env: Option<String>,
    pub paused: bool,
    /// Unix seconds of the last pause or resume; the start when running
    /// since then.
    pub since: i64,
    #[schema(inline)]
    pub state: CrawlerState,
    /// With `waiting`: whether it's for the answer or for the restart that
    /// applies it; absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(inline)]
    pub waiting: Option<CrawlWait>,
}

/// `PATCH /crawler`: the global bar's intensity control. The same
/// setting as `crawler.intensity` in `/settings/crawler`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(example = json!({ "intensity": "low" }))]
pub struct CrawlerPatch {
    #[schema(inline)]
    pub intensity: CrawlerIntensity,
}

/// `GET /stats`: what the global bar and status pill show
/// (`docs/metrics.md` §7.6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[schema(example = json!({
    "data_bytes": 9126805504u64,
    "dht_enabled": true,
    "disk_free_bytes": null,
    "fetched_per_hour": 1260.0,
    "harvested_per_hour": 184320.0,
    "index_lag_s": 2,
    "paused": false,
    "queue_depth": 15410,
    "sampling_blocked": null,
    "searchable_torrents": 2410388,
    "stored_torrents": 2410391,
    "updated_at": 1792681200,
    "uptime_s": 86400
}))]
pub struct StatsResponse {
    /// Bytes the data directory holds (database, index, state).
    #[schema(required = true)]
    pub data_bytes: Option<u64>,
    /// The DHT is on in the settings this process started with. Still true
    /// while the crawler is paused, waits for the VPN or finds no nodes.
    pub dht_enabled: bool,
    /// Bytes free on the data directory's volume; null where it can't be
    /// read.
    #[schema(required = true)]
    pub disk_free_bytes: Option<u64>,
    /// Info dicts fetched per hour, over the last 5 minutes; null in the
    /// first minute.
    #[schema(required = true)]
    pub fetched_per_hour: Option<f64>,
    /// Keys the sources reported per hour, over the last 5 minutes; null
    /// in the first minute.
    #[schema(required = true)]
    pub harvested_per_hour: Option<f64>,
    /// Seconds the index trails the store's last commit; null when search
    /// is off or either hasn't committed since the start.
    #[schema(required = true)]
    pub index_lag_s: Option<u64>,
    pub paused: bool,
    /// Keys queued or in flight in the fetch pool.
    pub queue_depth: u64,
    /// Why the DHT isn't sampling yet; null when it is, before its first
    /// report, and when it is off or not running.
    #[schema(required = true)]
    pub sampling_blocked: Option<SamplingBlocked>,
    /// Documents in the search index; null when search is off.
    #[schema(required = true)]
    pub searchable_torrents: Option<u64>,
    /// Torrents stored; null while the start-up count runs (seconds
    /// after a start on a large store), and for the rest of the run if
    /// the store couldn't be counted then.
    #[schema(required = true)]
    pub stored_torrents: Option<u64>,
    /// Unix seconds these numbers were read.
    pub updated_at: i64,
    pub uptime_s: u64,
}

/// Why the DHT briefly holds back its samples after a start (CR-0w): the
/// start hold (at most 10 s while the restart lock and start work land) or
/// the crash-loop guard (`dirty`, at most a minute after a run that lived
/// under a minute). Otherwise `sampling_blocked` is null.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SamplingBlocked {
    /// `dht_sample_suppression_reason`'s label (`docs/metrics.md`), such
    /// as `off`, `first_start`, `dirty`, `locked` or `invalidate_failed`.
    pub reason: String,
    /// Seconds until sampling may begin (`dht_sample_suppression_seconds`):
    /// at most 10 for the start hold, at most 60 for the crash-loop guard.
    pub remaining_s: u64,
}

/// A source's stored lifecycle state (§18.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum SourceState {
    Enabled,
    Paused,
    Disabled,
    Purged,
}

/// How a credential field is entered: `secret` (a password, API key or
/// token) is masked, `username` isn't. Neither is returned once stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKind {
    Secret,
    Username,
}

/// One credential a source reads, as its plugin declares it: what the
/// Account dialog asks for. It describes the field and never holds a
/// value. Store it with `PATCH /sources/{id}/credentials` under `name`;
/// `credentials` then lists the name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CredentialField {
    #[schema(inline)]
    pub kind: CredentialKind,
    /// What to call it, in English, such as "API key".
    pub label: String,
    /// The name it's stored under, such as `api_key`.
    pub name: String,
    /// Enabling the source needs it stored.
    pub required: bool,
}

/// What enabling a source requires (§18.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ConsentClass {
    None,
    External,
    Account,
    Restricted,
    Overlay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum RiskLevel {
    Low,
    Medium,
    High,
}

/// A source's share of the fetch pool (§18.4: weights 1 / 3 / 6 / 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum SourcePriority {
    Low,
    Normal,
    High,
    Max,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Discovery,
    Importer,
    PeerFinder,
    Enrichment,
    Network,
    Output,
}

/// How a source is doing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SourceHealth {
    /// Keys it was first to report in the last 24 hours.
    pub harvested_24h: i64,
    /// Why it last stopped with an error; null when it didn't.
    #[schema(required = true)]
    pub last_error: Option<String>,
    /// Why its last poll gave nothing, as a code; null when it was fine or
    /// it hasn't polled. `http_status`: an answer other than a page.
    /// `blocked`: the source refused it (401, 403, or a `Retry-After`), so
    /// nothing was sent. `transport`: no answer. `egress`: its egress is
    /// down. `setup`: nothing was sent because it can't reach the source
    /// yet (an address it can't use, a companion not ready).
    /// `listener_untrusted`: nothing was sent, because another account on
    /// this computer, or a companion Lodestar runs, listens at its address
    /// (`POST /sources/{id}/listener` names it). `listener_unverified`: the
    /// same, where who listens can't be told. `no_items`: a
    /// page whose every item was skipped. `not_a_feed`: an answer that
    /// isn't a feed (an HTML challenge or login page, a body cut short).
    /// `api_error`:
    /// the service answered with an error. `state_unsaved`: its poll times
    /// can't be saved, so a restart may poll early.
    // `default` only lets a client or fixture written before this field
    // read a `SourceHealth`.
    #[serde(default)]
    #[schema(required = true)]
    pub last_failure: Option<String>,
    /// Its last parsed page; null before one.
    #[serde(default)]
    #[schema(required = true, inline)]
    pub last_parse: Option<SourceParse>,
    /// Unix seconds of its last poll; null before one this run.
    #[serde(default)]
    #[schema(required = true)]
    pub last_poll: Option<i64>,
    /// Unix seconds it last started; null when it hasn't run since the
    /// process started.
    #[schema(required = true)]
    pub last_run: Option<i64>,
    /// Its last answer's class: `2xx`, `3xx`, `4xx`, `5xx`, or `transport`
    /// for none; null before one.
    #[serde(default)]
    #[schema(required = true)]
    pub last_status: Option<String>,
    /// Whether it may send now ("blocked by source" and back-off, §18.1).
    #[serde(default)]
    #[schema(required = true, inline)]
    pub pacing: SourcePacing,
    pub running: bool,
    /// Of `harvested_24h`, the ones stored.
    pub stored_24h: i64,
    /// BitTorrent keys it found with claims and no metadata yet, held now.
    pub unverified: i64,
}

/// `POST /sources/{id}/listener`: who listens where the source was refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SourceListener {
    /// The one listener on this computer at the source's address that
    /// isn't trusted, which `POST /settings/listener/approve` can approve
    /// for its port. Absent when there's none to name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub listener: Option<super::companions_guided::CompanionListener>,
}

/// A source's last parsed page: counts only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SourceParse {
    /// Unix seconds.
    pub at: i64,
    /// Items it kept.
    pub kept: i64,
    /// Items it skipped (no key, a bad key, a field over a cap).
    pub skipped: i64,
    /// Why the parse stopped before the end of the page, as a code
    /// (`bytes`, `not_utf8`, `doctype`, `depth`, `elements`, `items`,
    /// `malformed`, `namespaces`); null when it read it all.
    #[schema(required = true)]
    pub stop: Option<String>,
}

/// Whether a source may send now, the worst of its hosts and feeds.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
pub struct SourcePacing {
    /// The hold covers everything it asks: every host, or every feed or
    /// indexer, is held. False when only some are (one indexer of several
    /// rate-limiting it) and the rest are still asked; false when `ready`.
    #[serde(default)]
    #[schema(required = true)]
    pub all: bool,
    #[schema(inline)]
    pub state: PacingState,
    /// Unix seconds the hold ends; null when `ready`.
    #[schema(required = true)]
    pub until: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PacingState {
    /// It may send.
    #[default]
    Ready,
    /// Waiting after failures (a 5xx, a 429, no answer).
    BackingOff,
    /// Blocked by the source (a 401 or 403, or a `Retry-After`), or
    /// waiting for the source's own limit (a quota): nothing is sent to
    /// what's held until `until`.
    Blocked,
}

/// What enabling a source still needs (§18.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceNeed {
    /// An `external` source: show the endpoint list, then enable with
    /// `consent` and `consent_version`.
    EndpointsAck,
    /// An `account` source: store its credentials first
    /// (`PATCH /sources/{id}/credentials`).
    Credentials,
    /// A `restricted` or `overlay` source: show the consent screen, then
    /// enable with `consent`, `consent_version` and the admin `password`
    /// (which enabling it always needs).
    Consent,
}

/// A companion a source waits for (§18.10): it isn't started, or is
/// paused, until the companion is there and healthy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompanionNeed {
    /// The companion's catalogue id, such as `prowlarr` or `qbittorrent`
    /// (for a source any download client satisfies, the suggested one).
    pub companion: String,
    #[schema(inline)]
    pub state: CompanionNeedState,
}

/// Why a source waits for its companion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CompanionNeedState {
    /// Not installed or detected, or its state isn't known yet: the source
    /// doesn't start ("Needs Prowlarr · Set up").
    Missing,
    /// Installed or detected but failing its health check: the source is
    /// paused until it recovers.
    Unhealthy,
}

/// How a source's traffic leaves (§18.4, §18.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EgressRoute {
    /// The system's routing table (a VPN that routes the whole container
    /// still applies).
    Direct,
    /// Through a SOCKS5 proxy. Its kill switch is always on: when the
    /// proxy can't be reached, the source's requests are refused, never
    /// sent directly.
    Socks5,
    /// Through a network interface by name. Not offered yet: the server
    /// refuses it with `409 route_unavailable`, because DNS lookups would
    /// leave outside the interface.
    Interface,
    /// From a local address. Not offered yet, as for `interface`.
    BindAddress,
}

/// Who resolves names on a SOCKS5 route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum SocksDns {
    /// The proxy (`socks5h`): no lookup leaves outside the tunnel. The
    /// proxy decides what a name reaches, so a public name that resolves
    /// to an address on the proxy's own network reaches that network.
    Proxy,
    /// Lodestar, through its address checks (`socks5`): lookups leave
    /// outside the tunnel, but every address is checked before the proxy
    /// is asked.
    Local,
}

/// A source's egress setting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(example = json!({ "route": "socks5", "proxy": "10.8.0.1:1080" }))]
pub struct EgressSetting {
    #[schema(inline)]
    pub route: EgressRoute,
    /// For `socks5`: the proxy as `host:port` (a name, an IPv4 address or
    /// a bracketed IPv6 address). A name is resolved when the source
    /// starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub proxy: Option<String>,
    /// For `socks5`: who resolves names. Left out, it's `local`: names are
    /// resolved on this machine, outside the tunnel. Choose `proxy` to keep
    /// lookups inside the tunnel. A source that reaches a plain `http` site
    /// always resolves with `local`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, inline)]
    pub dns: Option<SocksDns>,
}

/// The live state of a source's route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EgressState {
    /// Direct: there's nothing to check.
    Direct,
    /// Not checked yet.
    Unchecked,
    Up,
    /// The kill switch is on: requests are refused.
    Down,
}

/// Counts since the source started (`source_egress_*` in
/// `docs/metrics.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
pub struct EgressCounts {
    /// Requests that got an HTTP answer.
    pub answered: u64,
    /// Requests abandoned in flight because the route went down.
    pub kill_switch_aborts: u64,
    /// Requests refused before sending because the route was down.
    pub kill_switch_refusals: u64,
    /// Requests refused by the address checks or the host list.
    pub policy_refusals: u64,
    /// Requests that failed to connect, timed out or were too large.
    pub transport_failures: u64,
    /// Times the route went down.
    pub trips: u64,
}

/// A running source's route, as its kill switch sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EgressLive {
    #[schema(inline)]
    pub counts: EgressCounts,
    /// What you should know about this route's privacy; null when
    /// nothing.
    #[schema(required = true)]
    pub notice: Option<String>,
    /// Why it's down; null when it isn't.
    #[schema(required = true)]
    pub reason: Option<String>,
    #[schema(inline)]
    pub state: EgressState,
}

/// A source's egress: what's set, how the running source's route is
/// doing, and warnings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SourceEgress {
    /// The running source's route; null when it isn't running (a change
    /// applies at the next start).
    #[schema(required = true, inline)]
    pub live: Option<EgressLive>,
    /// What's saved; null when it can't be read (saved by a newer
    /// version, or damaged). An unreadable setting is never taken as
    /// direct: the source's requests are refused until you set its route
    /// again.
    #[schema(required = true, inline)]
    pub setting: Option<EgressSetting>,
    /// Things to fix or know, such as `HTTPS_PROXY` being set while the
    /// source connects directly (source plugins never use it).
    pub warnings: Vec<String>,
}

/// A source's concurrency, in the plugin's own unit (§18.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SourceAgents {
    pub count: u32,
    /// Whether the running source follows `count`. Always false in this
    /// version: it's saved and shown, and the scheduler applies it in a
    /// later version. Label it "not active yet".
    pub enforced: bool,
    /// The most the plugin allows; 1 means it can't be changed.
    pub max: u32,
}

/// When a source may run (§18.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SourceSchedule {
    /// The plugin's own windows, which apply when you haven't set any.
    pub default: Vec<String>,
    /// Whether the running source keeps to `windows`. Always false in
    /// this version: they're saved and shown, and the scheduler applies
    /// them in a later version. Label them "not active yet".
    pub enforced: bool,
    /// The daily windows, as `HH:MM-HH:MM` in the server's local time (an
    /// end at or before the start wraps past midnight). Empty: any time.
    pub windows: Vec<String>,
}

/// What a lookup service asks to be credited with (ENR-terms), in its own
/// prescribed words: shown beside its answers in the detail drawer and in
/// its Sources row. It comes from the plugin's own terms, compiled into
/// this build, never from anything the service sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(example = json!({
    "link": "https://www.themoviedb.org",
    "text": "Lodestar uses TMDB and the TMDB APIs but is not endorsed, certified, or otherwise approved by TMDB."
}))]
pub struct SourceAttribution {
    /// The `https` page the credit links to.
    pub link: String,
    /// The id of a bundled logo asset, when the service requires its
    /// logo. **Absent**, never null, when it doesn't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub logo: Option<String>,
    /// The credit, word for word as the service prescribes it.
    pub text: String,
}

/// One source plugin of this build.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Source {
    #[schema(inline)]
    pub agents: SourceAgents,
    /// Everything it finds is Adult (§20.9, X-source-adult): its finds are
    /// stored and judged as Adult unless you say Not adult. The detail view
    /// reads it too, to keep a torrent such a source found out of the
    /// "Identified as" section.
    // `default` only lets a client or fixture written before this field
    // read a `Source`; every listing sends it. The default, `false`, fails
    // open: the server never deserializes a `Source` today, and anything
    // that ever reads a listing from elsewhere (a remote host, a peer)
    // must treat a missing field as unknown, never as "not always adult".
    #[serde(default)]
    #[schema(required = true)]
    pub always_adult: bool,
    /// What its service asks to be credited with, from its plugin's own
    /// terms (ENR-terms): show it in the source's row. **Absent**, never
    /// null, when its terms ask for none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub attribution: Option<SourceAttribution>,
    /// The companion it waits for before it runs (§18.10); null when it
    /// needs none, or has it and it's healthy. Not the same as `needs`,
    /// which is what enabling it asks for.
    // `default` only lets a client or fixture written before this field
    // read a `Source`.
    #[serde(default)]
    #[schema(required = true, inline)]
    pub companion_need: Option<CompanionNeed>,
    /// The JSON Schema (draft 2020-12) of its settings, as its plugin
    /// declares it: the settings form is generated from it, and `config`
    /// in `PATCH /sources/{id}` is checked against the plugin's own rules
    /// (when `editable` lists `config`). Read-only, and the same for every
    /// install: it holds no setting's value. Secrets are never in it: they
    /// are `credential_spec`'s.
    // Always sent. `default` only lets a client or test fixture written
    // before this field read a `Source` (X-sources-api-spec).
    #[serde(default)]
    #[schema(value_type = std::collections::BTreeMap<String, Value>, required = true)]
    pub config_schema: Value,
    /// Its saved settings, as `PATCH /sources/{id}`'s `config` last wrote
    /// them: the settings form starts from them. Null when its settings
    /// can't be written (see `editable`) or none are saved. Never holds a
    /// secret: a setting the schema marks as one, or whose name is
    /// credential-shaped, is left out (credentials are `credentials`').
    #[serde(default)]
    #[schema(value_type = Option<std::collections::BTreeMap<String, Value>>, required = true)]
    pub config: Option<Value>,
    #[schema(inline)]
    pub consent: ConsentClass,
    /// Its class is enabled by acknowledging what's shown (`external`,
    /// `restricted`, `overlay`).
    ///
    /// This build refuses to enable any source whose class isn't `none`
    /// (`400 invalid_setting` on `enabled`), this one included, whatever
    /// the request sends: it can't show its consent text yet. Once a
    /// later version shows the class's consent text, enabling a source
    /// with this set sends `"consent"` naming the class and
    /// `"consent_version"`, unless that version is already acknowledged.
    pub consent_required: bool,
    /// The version an acknowledgement must name, sent back as it is. It
    /// holds the class's consent-text version and every address in
    /// `endpoints`, so it changes when either does, and then the source
    /// asks again. Empty for `none` and `account`.
    pub consent_version: String,
    /// The credentials its plugin reads, in the order to ask for them;
    /// empty for a source that reads none. It describes the fields, never
    /// a value.
    #[serde(default)]
    #[schema(required = true)]
    pub credential_spec: Vec<CredentialField>,
    /// The names of its stored credentials; their values are never
    /// returned.
    pub credentials: Vec<String>,
    /// The names of the credentials this change removed, because they were
    /// saved for the proxy or the address it replaced: enter them again.
    /// Empty in every other answer.
    #[serde(default)]
    #[schema(required = true)]
    pub credentials_removed: Vec<String>,
    /// Fields `PATCH /sources/{id}` changes now.
    pub editable: Vec<String>,
    #[schema(inline)]
    pub egress: SourceEgress,
    /// Its stored state is `enabled`.
    pub enabled: bool,
    /// The addresses it contacts, as `protocol://address`, sorted: what
    /// the consent dialog shows and an acknowledgement covers, compared
    /// exactly. A built-in source lists hosts; one whose addresses come
    /// from your settings (a torrent cache) lists each full address
    /// template, path and query included, such as
    /// `https://cache.example/~me/{hash}.torrent`. These are the
    /// addresses it runs with now: settings saved since apply at the next
    /// start (`restart_required`). An indexer manager's (Prowlarr or
    /// Jackett) is the one saved now, which the next start uses; empty, it
    /// can't be turned on.
    pub endpoints: Vec<String>,
    /// What it finds reflects your own setup (download clients, indexers,
    /// Sonarr and Radarr): kept private, and never named to an API key or
    /// feed token as a source of anything (§18.7).
    pub finds_private: bool,
    pub health: SourceHealth,
    pub id: u8,
    pub kinds: Vec<SourceKind>,
    pub name: String,
    /// The networks it reaches, such as `bt`, `bt_i2p`, `ed2k`,
    /// `ipfs` or `usenet` (§18.6).
    pub networks: Vec<String>,
    /// Fields `PATCH` refuses: `purge`, which runs as a job through
    /// `POST /sources/{id}/purge`.
    pub not_yet_editable: Vec<String>,
    /// What enabling it still needs; null when enabling is a toggle.
    #[schema(required = true, inline)]
    pub needs: Option<SourceNeed>,
    /// Enabling it asks for the admin password, every time
    /// (`account`, `restricted`, `overlay`).
    pub password_required: bool,
    /// The manifest id.
    pub plugin: String,
    #[schema(inline)]
    pub priority: SourcePriority,
    /// A purge started and didn't finish (cancelled, failed, or cut short
    /// by a restart): what it removed stays removed, and the source stays
    /// off until a purge run again finishes it.
    pub purge_pending: bool,
    /// Its stored state or saved settings differ from what's running: it
    /// starts or picks up its new settings at the next restart. Turning
    /// it off stops it at once: for that, this stays true only until it
    /// has stopped.
    pub restart_required: bool,
    #[schema(inline)]
    pub risk: RiskLevel,
    #[schema(inline)]
    pub schedule: SourceSchedule,
    #[schema(inline)]
    pub state: SourceState,
    pub version: String,
}

/// `GET /sources`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[schema(example = json!({
    "sources": [{
        "agents": { "count": 1, "enforced": false, "max": 1 },
        "companion_need": null,
        "config": null,
        "config_schema": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object", "properties": {}, "additionalProperties": false
        },
        "consent": "none",
        "consent_required": false,
        "consent_version": "",
        "credential_spec": [],
        "credentials": [],
        "credentials_removed": [],
        "editable": ["agents", "egress", "enabled", "priority", "schedule"],
        "egress": {
            "live": { "counts": { "answered": 0, "kill_switch_aborts": 0, "kill_switch_refusals": 0,
                "policy_refusals": 0, "transport_failures": 0, "trips": 0 },
                "notice": null, "reason": null, "state": "direct" },
            "setting": { "route": "direct" },
            "warnings": []
        },
        "enabled": true,
        "endpoints": [],
        "finds_private": false,
        "health": {
            "harvested_24h": 1840221,
            "last_error": null,
            "last_failure": null,
            "last_parse": null,
            "last_poll": null,
            "last_run": 1792677600,
            "last_status": null,
            "pacing": { "all": false, "state": "ready", "until": null },
            "running": true,
            "stored_24h": 30115,
            "unverified": 0
        },
        "id": 0,
        "kinds": ["discovery", "peer_finder"],
        "name": "Mainline DHT",
        "needs": null,
        "networks": ["bt"],
        "not_yet_editable": ["purge"],
        "password_required": false,
        "plugin": "dht",
        "priority": "normal",
        "purge_pending": false,
        "restart_required": false,
        "risk": "low",
        "schedule": { "default": [], "enforced": false, "windows": [] },
        "state": "enabled",
        "version": "0.0.0"
    }]
}))]
pub struct SourceList {
    pub sources: Vec<Source>,
}

/// `PATCH /sources/{id}`. Fields left out keep their values. A new
/// priority applies at once, and disabling stops the source at once;
/// enabling takes effect at the next start (`restart_required`).
#[derive(Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(example = json!({ "enabled": true, "priority": "high" }))]
pub struct SourcePatch {
    /// The consent class you acknowledge.
    ///
    /// Needed to enable a source whose `needs` is `endpoints_ack` or
    /// `consent`, and must be its class. An `external` source is refused
    /// with or without it (`400 invalid_setting` on `enabled`): this build
    /// can't show its consent text yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, inline)]
    pub consent: Option<ConsentClass>,
    /// The `consent_version` you were shown, with `consent`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub consent_version: Option<String>,
    /// The source's `endpoints` as you showed them, needed to enable an
    /// `account` source. If they've changed since, nothing is saved (`409
    /// addresses_changed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub endpoints: Option<Vec<String>>,
    /// The admin password, to enable an `account`, `restricted` or
    /// `overlay` source,
    /// to change any source's `egress`, or to change an `account`
    /// source's `config` (`428 confirm_required` without it). Asked every
    /// time; never stored, logged or serialized.
    #[serde(default, skip_serializing)]
    #[schema(nullable = false, write_only)]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, inline)]
    pub priority: Option<SourcePriority>,
    /// Its concurrency, 1 to its `agents.max`. Applies at the next start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub agents: Option<u32>,
    /// How its traffic leaves. Applies at the next start. Changing it
    /// needs the admin `password` (`428 confirm_required`): a route is
    /// what keeps a source's traffic on your VPN. `interface` and
    /// `bind_address` are refused (`409 route_unavailable`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, inline)]
    pub egress: Option<EgressSetting>,
    /// Not editable yet: refused with `409 not_editable`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Value, nullable = false)]
    pub purge: Option<Value>,
    /// Daily windows as `HH:MM-HH:MM`, at most 8; `[]` runs it any time.
    /// Applies at the next start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub schedule: Option<Vec<String>>,
    /// The source's settings, as its `config_schema` describes them: a
    /// JSON object of at most 16 KiB, checked by the source's own rules
    /// (`400 invalid_config` names the rule broken, never a value). Only
    /// a source whose `editable` lists `config` takes it. Applies at the
    /// next start. A torrent cache's list is `{"caches": [...]}`; a list
    /// with an address its acknowledgement doesn't cover switches it off
    /// at that start until you acknowledge the new list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Object, nullable = false)]
    pub config: Option<Value>,
}

impl std::fmt::Debug for SourcePatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourcePatch")
            .field("consent", &self.consent)
            // It holds every address, which can be a per-user one.
            .field(
                "consent_version",
                &self.consent_version.as_ref().map(|_| "…"),
            )
            .field("password", &self.password.as_ref().map(|_| "…"))
            .field("enabled", &self.enabled)
            .field("priority", &self.priority)
            .field("agents", &self.agents)
            .field("egress", &self.egress)
            .field("schedule", &self.schedule)
            // Settings can hold a per-user address: never printed.
            .field("config", &self.config.as_ref().map(|_| "…"))
            .finish_non_exhaustive()
    }
}

/// `PATCH /sources/{id}/credentials`: credential names to values (a
/// string stores it, sealed; `null` removes it). Names are 1–64 of
/// `a-z`, `0-9` and `_`, or `egress.socks5.username` and
/// `egress.socks5.password` for the source's SOCKS5 proxy; values are
/// 1–4096 bytes; a source holds at most 16. Values are never returned,
/// logged or exported. Storing a value needs the admin `password`
/// (`428 confirm_required`); a change that only removes doesn't.
/// `"enabled": true` also turns the source on, under the same password
/// check; a refusal to turn it on after the values were stored carries
/// `"reason": "credentials_saved"`.
#[derive(Clone, Default, PartialEq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(example = json!({ "credentials": { "api_key": "…", "old_token": null }, "password": "…" }))]
pub struct CredentialsPatch {
    #[schema(value_type = std::collections::BTreeMap<String, Option<String>>, write_only)]
    pub credentials: std::collections::BTreeMap<String, Option<String>>,
    /// The admin password, when the change stores a value or turns the
    /// source on.
    #[serde(default)]
    #[schema(write_only)]
    pub password: Option<String>,
    /// `true` turns the source on after storing, as `PATCH /sources/{id}`
    /// with `"enabled": true` would, under this request's one password
    /// check. Only `true` turns it on; `false` is refused (turn a source
    /// off with `PATCH /sources/{id}`).
    #[serde(default)]
    #[schema(value_type = bool, required = false)]
    pub enabled: Option<bool>,
    /// The source's `endpoints` as you showed them, needed with `enabled`
    /// for an `account` source. If they've changed since, nothing is
    /// stored (`409 addresses_changed`).
    #[serde(default)]
    #[schema(value_type = Vec<String>, required = false)]
    pub endpoints: Option<Vec<String>>,
}

impl std::fmt::Debug for CredentialsPatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialsPatch")
            .field("names", &self.credentials.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl SourcePatch {
    /// The first field given that can't be changed yet.
    pub fn not_yet_editable(&self) -> Option<&'static str> {
        self.purge.is_some().then_some("purge")
    }
}

/// Why `reachable` reads as it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReachReason {
    /// The DHT is off.
    DhtOff,
    /// The node has no routing table yet.
    Bootstrapping,
    /// Less than `min_window_s` since bootstrap or a restart of the check.
    Measuring,
    /// Nodes we never queried are reaching us from at least 3 networks
    /// (/24 or /64): the port is open.
    UnsolicitedQueries,
    /// Some did, but from fewer than 3 networks: too little to call the
    /// port open (a NAT can let a neighbour's query through).
    FewUnsolicitedSources,
    /// None did in the window: the port looks closed to inbound packets.
    NoUnsolicitedQueries,
}

/// UPnP / NAT-PMP port mapping (§5). This build has neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PortMapping {
    Unavailable,
}

/// Our address as other DHT nodes see it: the BEP 42 `ip` key of their
/// replies, one vote per network (/24 or /64), the last 32 networks,
/// IPv4 and IPv6 tallied apart (the IPv4 consensus wins when both have
/// one).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ExternalAddress {
    /// Voting networks naming the leading address.
    pub agreeing: u32,
    /// The consensus address: at least 5 voters, and more than half of
    /// them, agree; null until they do.
    #[schema(required = true)]
    pub ip: Option<String>,
    /// The port most of those voters saw; null without a consensus.
    #[schema(required = true)]
    pub port: Option<u16>,
    pub voters: u32,
}

/// `GET /network/check` and `POST /network/check`: the first-run
/// wizard's network check and the dashboard's "reachable" flag. Every
/// probe is ordinary DHT traffic; no outside service is asked (§18.7).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[schema(example = json!({
    "checked_at": 1792681200,
    "external": { "agreeing": 14, "ip": "203.0.113.9", "port": 6881, "voters": 16 },
    "inbound_queries": 412,
    "mapping": "unavailable",
    "measured_s": 590,
    "min_window_s": 120,
    "reachable": true,
    "reason": "unsolicited_queries",
    "unsolicited_queries": 37,
    "unsolicited_sources": 21,
    "window_s": 600,
    "window_started_at": 1792677610
}))]
pub struct NetworkCheck {
    pub checked_at: i64,
    pub external: ExternalAddress,
    /// DHT queries received in the window; null until measuring.
    #[schema(required = true)]
    pub inbound_queries: Option<u64>,
    #[schema(inline)]
    pub mapping: PortMapping,
    /// Seconds the evidence covers.
    pub measured_s: u64,
    /// `reachable` stays null until the window has run this long.
    pub min_window_s: u64,
    /// Whether unsolicited inbound DHT queries arrive on the DHT port;
    /// null is unknown.
    #[schema(required = true)]
    pub reachable: Option<bool>,
    #[schema(inline)]
    pub reason: ReachReason,
    /// Of `inbound_queries`, the ones from nodes we hadn't sent anything to lately.
    #[schema(required = true)]
    pub unsolicited_queries: Option<u64>,
    /// The distinct networks (/24 or /64) those came from, counting at
    /// most the 64 most recent; null until measuring. `reachable` needs
    /// at least 3.
    #[schema(required = true)]
    pub unsolicited_sources: Option<u64>,
    /// The longest stretch of evidence looked at.
    pub window_s: u64,
    /// Unix seconds the window started (bootstrap or a restart); null
    /// before bootstrap.
    #[schema(required = true)]
    pub window_started_at: Option<i64>,
}

/// Setting names that are left out of [`Source::config`] wherever they
/// appear, as credential-shaped (WEBFEAT-03): compared lower-cased, with
/// `-` and a camelCase step read as `_`, against the whole name or any
/// `_`-separated part (so `key` covers `api_key`, `privateKey`,
/// `sessionKey`).
pub const SECRET_NAMES: &[&str] = &[
    "apikey",
    "api_key",
    "passkey",
    "token",
    "password",
    "passwd",
    "secret",
    "credential",
    "credentials",
    "cookie",
    "auth",
    "authorization",
    "key",
];

fn secret_name(name: &str, credentials: &[&str]) -> bool {
    // camelCase splits as `_` does: `accessToken` reads `access_token`.
    let mut n = String::with_capacity(name.len() + 4);
    let mut prev_lower = false;
    for c in name.chars() {
        if c.is_ascii_uppercase() && prev_lower {
            n.push('_');
        }
        prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        n.push(if c == '-' {
            '_'
        } else {
            c.to_ascii_lowercase()
        });
    }
    credentials.iter().any(|c| c.eq_ignore_ascii_case(name))
        || SECRET_NAMES
            .iter()
            .any(|s| n == *s || n.split('_').any(|part| part == *s))
}

/// Whether the JSON Schema `prop` marks its value as secret: `writeOnly`,
/// a `password` format, or `x-secret`.
fn secret_schema(prop: &Value) -> bool {
    prop.get("writeOnly") == Some(&Value::Bool(true))
        || prop.get("x-secret") == Some(&Value::Bool(true))
        || prop.get("format").and_then(Value::as_str) == Some("password")
}

/// `value` with every secret setting left out, as `schema` describes it:
/// a property the schema marks secret, or one with a credential-shaped
/// name (or the name of one of the plugin's `credentials`), at any depth
/// (objects inside arrays included).
fn strip_secrets(value: &mut Value, schema: Option<&Value>, credentials: &[&str]) {
    match value {
        Value::Object(map) => {
            let props = schema.and_then(|s| s.get("properties"));
            map.retain(|k, _| {
                let prop = props.and_then(|p| p.get(k));
                !secret_name(k, credentials) && !prop.is_some_and(secret_schema)
            });
            for (k, v) in map.iter_mut() {
                strip_secrets(v, props.and_then(|p| p.get(k)), credentials);
            }
        }
        Value::Array(items) => {
            let item = schema.and_then(|s| s.get("items"));
            for v in items {
                strip_secrets(v, item, credentials);
            }
        }
        _ => {}
    }
}

/// A source's saved settings as [`Source::config`] returns them: parsed
/// from the store's JSON and with every secret left out. `None` when
/// nothing is saved or it isn't a JSON object. `credentials` are the
/// names the plugin stores its credentials under, left out too.
pub fn public_config(saved: Option<&str>, schema: &Value, credentials: &[&str]) -> Option<Value> {
    let mut v: Value = serde_json::from_str(saved?).ok()?;
    if !v.is_object() {
        return None;
    }
    strip_secrets(&mut v, Some(schema), credentials);
    Some(v)
}

#[cfg(test)]
mod public_config_tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_config_with_a_secret_comes_back_without_it() {
        let schema = json!({
            "type": "object",
            "properties": {
                "url": { "type": "string" },
                "pin": { "type": "string", "writeOnly": true },
                "code": { "type": "string", "format": "password" },
                "hidden": { "type": "string", "x-secret": true },
                "rows": { "type": "array", "items": { "type": "object", "properties": {
                    "host": { "type": "string" },
                    "word": { "type": "string", "writeOnly": true }
                } } }
            }
        });
        let saved = json!({
            "url": "http://prowlarr:9696",
            "pin": "1234",
            "code": "hunter2",
            "hidden": "x",
            "api_key": "abc",
            "apiKey": "abc",
            "X-Api-Token": "abc",
            "passkey": "p",
            "rows": [{ "host": "a", "word": "w", "token": "t" }],
            "agents": 2,
            "bearer": "a credential the plugin names"
        });
        let got = public_config(Some(&saved.to_string()), &schema, &["bearer"]).unwrap();
        assert_eq!(
            got,
            json!({ "url": "http://prowlarr:9696", "rows": [{ "host": "a" }], "agents": 2 })
        );
    }

    #[test]
    fn what_isnt_a_saved_object_is_none() {
        let schema = json!({ "type": "object" });
        assert_eq!(public_config(None, &schema, &[]), None);
        assert_eq!(public_config(Some("not json"), &schema, &[]), None);
        assert_eq!(public_config(Some("[1]"), &schema, &[]), None);
    }

    #[test]
    fn ordinary_names_are_kept() {
        for name in [
            "url",
            "manager",
            "agents",
            "caches",
            "usenet",
            "author",
            "tokenizer",
            "keyboard",
            "monkey",
        ] {
            assert!(!secret_name(name, &[]), "{name}");
        }
        for name in [
            "api_key",
            "API-KEY",
            "apikey",
            "user_password",
            "session_cookie",
            "auth",
            "accessToken",
            "authToken",
            "userPassword",
            "privateKey",
            "access_key",
            "sessionKey",
        ] {
            assert!(secret_name(name, &[]), "{name}");
        }
    }
}
