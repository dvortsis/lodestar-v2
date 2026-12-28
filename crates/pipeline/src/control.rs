//! Process control (architecture §9 `crawler` and `sources`, §10.9's
//! global bar, §10.10's network check): the crawler's pause, the events
//! Insights annotates, live source priorities and stored states, and the
//! sampled counters behind `/stats` rates and the reachability check.
//!
//! - **Pause** stops harvesting, metadata fetching and swarm scrapes: the
//!   DHT node stops sampling, lookups, scrapes and harvests but keeps
//!   answering other nodes (`NodeHandle::set_paused`), the fetch pool
//!   starts no fetches or lookups (`PoolHandle::set_paused`), and no
//!   tracker is asked (`HealthHandle::set_paused`). What's in flight
//!   finishes or times out; the writer and indexer go on. The paused
//!   state itself is the settings registry's (`crawler.paused`): after
//!   each change the binary calls [`Control::sync`], which applies the
//!   registry's value as it is then.
//! - **The setup hold** (LEGAL-2, [`crate::setup_hold`]): while the
//!   pipeline waits for setup, the crawler is paused whatever the setting
//!   says, and [`CrawlerStatus::waiting_for_setup`] says why. The setting
//!   is still followed underneath: when setup completes the hold lifts
//!   on its own and the setting's value applies, so a pause the user
//!   chose stays on.
//! - **Events:** every pause, resume and intensity change is an `events`
//!   row ([`crate::event`]), written through the control connection.
//! - **Rates and reachability** come from one sampler task reading the
//!   same counters `/metrics` shows, every [`SAMPLE_EVERY`]; nothing is
//!   counted twice.
//! - **Reachable** means queries are arriving, from at least
//!   [`MIN_UNSOLICITED_SOURCES`] networks, from nodes we hadn't sent
//!   anything to lately (`Stats::queries_in_unsolicited`), which only a
//!   port open to unsolicited inbound packets allows. Every probe is the
//!   DHT's own traffic (§18.7); no outside service is asked.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use lodestar_dht::node::{ExternalVotes, Intensity, StatsSnapshot};
use lodestar_sources::consent::{self, Ack, CredentialRefusal, Need, Secret, SourceCredentials};
use lodestar_sources::{Consent, Priority, ProxySpec, SocksDns, SourcePlugin, Stage, Window};
use lodestar_store::{
    Event, SourceId, SourceSetting, SourceState, SourceWrites, Store, WriteBatch,
};
use tokio::time::Instant;

use lodestar_network_policy::iface::{Down, State as VpnState};

use crate::{DhtSource, Error, Monitor, SourceStatus, event, unix_now};

/// Why the interface is down, `None` while it's up.
fn vpn_down(state: VpnState) -> Option<Down> {
    match state {
        VpnState::Up { .. } => None,
        VpnState::Down(why) => Some(why),
    }
}

/// Applies each change of the guard's state until the control or the
/// guard goes away.
async fn follow_vpn(inner: Weak<Inner>, mut rx: tokio::sync::watch::Receiver<VpnState>) {
    loop {
        let down = vpn_down(*rx.borrow_and_update());
        let Some(inner) = inner.upgrade() else { return };
        Control { inner }.apply_vpn(down).await;
        if rx.changed().await.is_err() {
            return;
        }
    }
}

/// Where a source's priority saved in the app lives in the `settings`
/// table: this, then the plugin's manifest id. The value is JSON text.
pub const PRIORITY_KEY: &str = "sources.priority.";
/// How often the counters are sampled.
pub const SAMPLE_EVERY: Duration = Duration::from_secs(10);
/// Rates are measured over the last this many seconds...
pub const RATE_WINDOW_SECS: u64 = 300;
/// ...once at least this many seconds have been sampled.
pub const RATE_MIN_SECS: u64 = 60;
/// Reachability looks at the last this many seconds of evidence...
pub const REACH_WINDOW_SECS: u64 = 600;
/// ...and says nothing until the window has run this long after
/// bootstrap (or a restart of the check).
pub const REACH_MIN_SECS: u64 = 120;
/// Distinct networks (/24 or /64) that must reach us unsolicited in the
/// window before we call the port open: one stray query (a neighbour
/// whose NAT mapping we can't see, a spoofed packet) isn't enough.
pub const MIN_UNSOLICITED_SOURCES: u64 = 3;
/// The check can be restarted at most this often.
pub const RESTART_EVERY_SECS: u64 = 30;
/// Samples kept: the longest window, plus one.
const KEEP: usize = (REACH_WINDOW_SECS / 10 + 2) as usize;

/// The priority saved in the app for `plugin`, if any (an unreadable
/// value is ignored with a warning).
pub fn saved_priority(store: &Store, plugin: &'static str) -> Result<Option<Priority>, Error> {
    let Some(text) = store.setting_text(&format!("{PRIORITY_KEY}{plugin}"))? else {
        return Ok(None);
    };
    let parsed = serde_json_str(&text).and_then(parse_priority);
    if parsed.is_none() {
        lodestar_log::log_event!(crate::log_events::PRIORITY_UNREADABLE, plugin = plugin);
    }
    Ok(parsed)
}

/// A source's egress as the user set it (`sources.egress.<plugin>`). The
/// network-interface and bind-address routes aren't offered: their DNS
/// lookups would leave outside them (SRC-5, until a bound resolver exists).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum EgressSetting {
    #[default]
    Direct,
    Socks5(ProxySpec),
}

impl EgressSetting {
    /// `direct`, or `socks5 <host> <port> <auto|proxy|local>`.
    pub fn encode(&self) -> String {
        match self {
            EgressSetting::Direct => "direct".into(),
            EgressSetting::Socks5(p) => {
                let dns = match p.dns {
                    None => "auto",
                    Some(SocksDns::Proxy) => "proxy",
                    Some(SocksDns::Local) => "local",
                };
                format!("socks5 {} {} {dns}", p.host, p.port)
            }
        }
    }

    pub fn decode(text: &str) -> Option<EgressSetting> {
        let mut parts = text.split(' ');
        let setting = match parts.next()? {
            "direct" => EgressSetting::Direct,
            "socks5" => {
                let host = parts.next()?;
                let port: u16 = parts.next()?.parse().ok().filter(|p| *p != 0)?;
                let dns = match parts.next()? {
                    "auto" => None,
                    "proxy" => Some(SocksDns::Proxy),
                    "local" => Some(SocksDns::Local),
                    _ => return None,
                };
                if !proxy_host_ok(host) {
                    return None;
                }
                EgressSetting::Socks5(ProxySpec {
                    host: host.to_owned(),
                    port,
                    dns,
                })
            }
            _ => return None,
        };
        parts.next().is_none().then_some(setting)
    }
}

/// A proxy host as the API passes it (`lodestar_api::ops::parse_proxy`'s
/// rules): an IP literal (no brackets) a proxy can be at
/// ([`lodestar_sources::egress::usable_proxy`]), or a DNS name of 1–63-byte labels
/// of letters, digits and hyphens (not at either end), at most 253 bytes,
/// whose last label isn't a number in disguise.
pub fn proxy_host_ok(host: &str) -> bool {
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return lodestar_sources::egress::usable_proxy(ip);
    }
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        && !host.split('.').next_back().is_some_and(|l| {
            l.bytes().all(|b| b.is_ascii_digit()) || l.to_ascii_lowercase().starts_with("0x")
        })
}

/// Most windows a source's schedule holds.
pub const MAX_WINDOWS: usize = 8;

/// Windows as `start-end` minutes, comma-separated (`""`: any time).
pub fn encode_schedule(windows: &[Window]) -> String {
    windows
        .iter()
        .map(|w| format!("{}-{}", w.start, w.end))
        .collect::<Vec<_>>()
        .join(",")
}

pub fn decode_schedule(text: &str) -> Option<Vec<Window>> {
    if text.is_empty() {
        return Some(Vec::new());
    }
    let windows = text
        .split(',')
        .map(|w| {
            let (a, b) = w.split_once('-')?;
            let (a, b): (u16, u16) = (a.parse().ok()?, b.parse().ok()?);
            let day = 24 * 60;
            (a < day && b < day).then(|| Window::new(a, b))
        })
        .collect::<Option<Vec<_>>>()?;
    (windows.len() <= MAX_WINDOWS).then_some(windows)
}

/// A saved egress setting that doesn't decode (a rollback from a version
/// with a route this one can't read, a stricter parser, a damaged row).
/// It's never read as direct: the source's route stays down (fail closed,
/// runner #394 review).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unreadable;

/// A source's saved egress: what's set (absent is direct), or unreadable.
pub type SavedEgress = Result<EgressSetting, Unreadable>;

/// A source's own settings beyond its state and priority (§18.4). The
/// schedule and agents are stored and reported only: scheduler v2
/// enforces them (runner, SRC-14a). An unreadable schedule or agents
/// value falls back to its default; an unreadable egress doesn't.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceSettings {
    pub egress: SavedEgress,
    /// `None`: the plugin's default windows.
    pub schedule: Option<Vec<Window>>,
    /// `None`: one agent.
    pub agents: Option<u32>,
}

impl Default for SourceSettings {
    fn default() -> SourceSettings {
        SourceSettings {
            egress: Ok(EgressSetting::Direct),
            schedule: None,
            agents: None,
        }
    }
}

/// `plugin`'s saved settings. A schedule or agents value that isn't
/// readable keeps its default; an egress that isn't is [`Unreadable`].
/// Each is logged when `warn` (once, at start: `GET /sources` reads them
/// on every call).
pub fn saved_settings(
    store: &Store,
    plugin: &'static str,
    warn: bool,
) -> Result<SourceSettings, Error> {
    let read =
        |setting| -> Result<Option<String>, Error> { Ok(store.source_setting(plugin, setting)?) };
    let decoded = |text: Option<String>, label: &'static str, ok: bool| {
        if text.is_some() && !ok && warn {
            lodestar_log::log_event!(
                crate::log_events::SOURCE_SETTING_UNREADABLE,
                plugin = plugin,
                setting = label
            );
        }
    };
    let egress = read(SourceSetting::Egress)?;
    let saved_egress_absent = egress.is_none();
    let egress_value = egress.as_deref().and_then(EgressSetting::decode);
    decoded(egress, "egress", egress_value.is_some());
    let schedule = read(SourceSetting::Schedule)?;
    let schedule_value = schedule.as_deref().and_then(decode_schedule);
    decoded(schedule, "schedule", schedule_value.is_some());
    let agents = read(SourceSetting::Agents)?;
    let agents_value = agents
        .as_deref()
        .and_then(|t| t.parse::<u32>().ok().filter(|n| *n >= 1));
    decoded(agents, "agents", agents_value.is_some());
    Ok(SourceSettings {
        egress: match (egress_value, saved_egress_absent) {
            (Some(e), _) => Ok(e),
            (None, true) => Ok(EgressSetting::Direct),
            (None, false) => Err(Unreadable),
        },
        schedule: schedule_value,
        agents: agents_value,
    })
}

/// `"high"` → `high`: the JSON string the value is saved as.
fn serde_json_str(text: &str) -> Option<&str> {
    text.strip_prefix('"')?.strip_suffix('"')
}

pub fn priority_name(p: Priority) -> &'static str {
    match p {
        Priority::Low => "low",
        Priority::Normal => "normal",
        Priority::High => "high",
        Priority::Max => "max",
    }
}

pub fn parse_priority(name: &str) -> Option<Priority> {
    Some(match name {
        "low" => Priority::Low,
        "normal" => Priority::Normal,
        "high" => Priority::High,
        "max" => Priority::Max,
        _ => return None,
    })
}

pub fn intensity_name(i: Intensity) -> &'static str {
    match i {
        Intensity::Low => "low",
        Intensity::Balanced => "balanced",
        Intensity::Aggressive => "aggressive",
    }
}

/// One sample of the counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sample {
    /// Seconds since the control started (monotonic).
    t: u64,
    /// Keys the sources reported (`intake_received_total`).
    received: u64,
    /// Info dicts fetched (`fetch_fetched_total`).
    fetched: u64,
    dht: Option<DhtSample>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DhtSample {
    queries_in: u64,
    unsolicited: u64,
    routing_nodes: u64,
}

impl From<&StatsSnapshot> for DhtSample {
    fn from(s: &StatsSnapshot) -> DhtSample {
        DhtSample {
            queries_in: s.queries_in,
            unsolicited: s.queries_in_unsolicited,
            routing_nodes: s.routing_nodes,
        }
    }
}

#[derive(Debug, Default)]
struct Samples {
    ring: VecDeque<Sample>,
    /// When the reachability window started (a restart of the check).
    window_from: u64,
    /// The first sample with a routing table, since `window_from`.
    bootstrapped_at: Option<u64>,
    last_restart: Option<u64>,
    external: ExternalVotes,
    /// When (sample time) each recent network last reached us
    /// unsolicited, from the node's snapshot.
    unsolicited_at: Vec<u64>,
    /// Rates look no further back than this (the last resume), so the
    /// paused stretch doesn't drag them down.
    rates_from: u64,
}

impl Samples {
    fn push(&mut self, s: Sample) {
        if self.bootstrapped_at.is_none() && s.dht.is_some_and(|d| d.routing_nodes > 0) {
            self.bootstrapped_at = Some(s.t);
        }
        self.ring.push_back(s);
        while self.ring.len() > KEEP {
            self.ring.pop_front();
        }
    }

    /// The change in `f` per hour over the last [`RATE_WINDOW_SECS`]
    /// (since the last resume, if later); `None` until [`RATE_MIN_SECS`]
    /// are covered.
    fn per_hour(&self, f: impl Fn(&Sample) -> u64) -> Option<f64> {
        let head = self.ring.back()?;
        let from = head.t.saturating_sub(RATE_WINDOW_SECS).max(self.rates_from);
        let base = self.ring.iter().find(|s| s.t >= from)?;
        let span = head.t - base.t;
        if span < RATE_MIN_SECS {
            return None;
        }
        Some(f(head).saturating_sub(f(base)) as f64 * 3600.0 / span as f64)
    }

    fn reachability(&self, dht_on: bool) -> Reachability {
        let unknown = |reason| Reachability {
            reachable: None,
            reason,
            inbound: None,
            unsolicited: None,
            sources: None,
            measured_secs: 0,
        };
        if !dht_on {
            return unknown(ReachReason::DhtOff);
        }
        let Some(start) = self.bootstrapped_at.map(|b| b.max(self.window_from)) else {
            return unknown(ReachReason::Bootstrapping);
        };
        let Some(head) = self.ring.back().filter(|h| h.dht.is_some()) else {
            return unknown(ReachReason::Bootstrapping);
        };
        let from = start.max(head.t.saturating_sub(REACH_WINDOW_SECS));
        let Some((base, b)) = self
            .ring
            .iter()
            .find_map(|s| s.dht.filter(|_| s.t >= from).map(|d| (s.t, d)))
        else {
            return unknown(ReachReason::Bootstrapping);
        };
        let h = head.dht.expect("filtered above");
        let inbound = h.queries_in.saturating_sub(b.queries_in);
        let unsolicited = h.unsolicited.saturating_sub(b.unsolicited);
        let measured_secs = head.t - base;
        let sources = self.unsolicited_at.iter().filter(|t| **t >= from).count() as u64;
        let (reachable, reason) = if head.t - start < REACH_MIN_SECS {
            (None, ReachReason::Measuring)
        } else if sources >= MIN_UNSOLICITED_SOURCES {
            (Some(true), ReachReason::UnsolicitedQueries)
        } else if sources > 0 {
            (Some(false), ReachReason::FewUnsolicitedSources)
        } else {
            (Some(false), ReachReason::NoUnsolicitedQueries)
        };
        Reachability {
            reachable,
            reason,
            inbound: Some(inbound),
            unsolicited: Some(unsolicited),
            sources: Some(sources),
            measured_secs,
        }
    }
}

/// Why reachability reads as it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReachReason {
    /// The DHT is off, so there's nothing to measure.
    DhtOff,
    /// The node has no routing table yet.
    Bootstrapping,
    /// Not long enough since bootstrap or a restart of the check.
    Measuring,
    /// Nodes we never queried are reaching us, from at least
    /// [`MIN_UNSOLICITED_SOURCES`] networks.
    UnsolicitedQueries,
    /// Some did, but from too few networks to tell.
    FewUnsolicitedSources,
    /// None did in the window: the port looks closed to inbound packets.
    NoUnsolicitedQueries,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reachability {
    /// `None` is unknown.
    pub reachable: Option<bool>,
    pub reason: ReachReason,
    /// Queries received in the window; `None` when not measuring.
    pub inbound: Option<u64>,
    /// Of those, from nodes we hadn't sent anything to lately.
    pub unsolicited: Option<u64>,
    /// Distinct networks (/24 or /64) those came from.
    pub sources: Option<u64>,
    /// Seconds the evidence covers.
    pub measured_secs: u64,
}

/// The network check: what other nodes see, and whether they reach us.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkCheck {
    pub external: ExternalVotes,
    pub reach: Reachability,
    /// Unix seconds the current window started (bootstrap or restart).
    pub window_started_at: Option<i64>,
}

/// The crawler's state for `GET /crawler`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrawlerStatus {
    pub paused: bool,
    /// Paused by the setup hold (LEGAL-2): nobody has set the instance
    /// up yet. `paused` is then `true` whatever the setting says.
    pub waiting_for_setup: bool,
    /// Unix seconds of the last pause or resume (or the start).
    pub since: i64,
    /// X-vpn-bind: the interface the crawl is limited to, and why it's
    /// down if it is (`paused` is then `true` too). `None`: any route.
    pub vpn: Option<VpnStatus>,
    /// `None` when the DHT is off or hasn't reported yet.
    pub dht: Option<DhtStatus>,
    /// Fetches running now.
    pub fetching: u64,
    /// Keys waiting for a fetch slot or for peers.
    pub queued: u64,
    /// Peer lookups out.
    pub lookups: u64,
}

/// The crawl's network interface (X-vpn-bind); its name is
/// [`Control::vpn_interface`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VpnStatus {
    /// Why it's down ([`lodestar_network_policy::iface::Down::code`]);
    /// `None` while it's up.
    pub down: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DhtStatus {
    pub bootstrapped: bool,
    pub routing_nodes: u64,
    pub outstanding: u64,
}

/// One source, for `GET /sources`.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceView {
    pub status: SourceStatus,
    /// The stored state (§18.1); it decides whether the source runs at
    /// the next start.
    pub state: SourceState,
    pub version: String,
    /// Its priority now (live).
    pub priority: Priority,
    /// Keys it was first to report in the last 24 hours (discovery
    /// cohorts), and how many of those were stored.
    pub harvested_24h: i64,
    pub stored_24h: i64,
    /// BitTorrent unverified items it holds now
    /// ([`lodestar_store::Store::unverified_source_counts`]).
    pub unverified: u64,
    /// When it last started (the pipeline's start), if it ran.
    pub last_run: Option<i64>,
    /// What enabling it still needs (§18.7); `None` when it's a toggle.
    pub need: Option<Need>,
    /// The version an acknowledgement must name ([`consent::version`]);
    /// empty for a class that's never acknowledged.
    pub consent_version: String,
    /// What it contacts: its manifest's addresses, or those its saved
    /// settings name, which the next start uses.
    pub addresses: Vec<String>,
    /// The names of its stored credentials. Never their values.
    pub credentials: Vec<String>,
    /// The names the change that gave this view removed, because its route
    /// or address is another one now. Empty in every other view.
    pub credentials_removed: Vec<String>,
    /// Its egress, schedule and agents as saved (they apply at the next
    /// start).
    pub settings: SourceSettings,
    /// Warnings about its egress, for the Sources screen.
    pub egress_warnings: Vec<&'static str>,
    /// A purge started and didn't finish (a crash, a cancel or an error):
    /// the source stays off until a purge run again finishes it.
    pub purge_pending: bool,
    /// Its saved settings differ from the ones it was built with at this
    /// start, or its plugin keeps the credentials it was built with
    /// (`SourcePlugin::pins_credentials`) and they've been saved since:
    /// either applies at the next start.
    pub config_pending: bool,
    /// Its plugin was stopped since this start, because it was turned off
    /// or purged (X-tcache-recheck). Turned on again, it runs only from
    /// the next start.
    pub stopped: bool,
    /// Its saved settings as JSON, in the form the plugin's own check reads
    /// them back (`SourcePlugin::check_config`), for a source whose
    /// settings can be written; `None` otherwise, when none are saved, or
    /// when the check refuses them (a start then builds from defaults)
    /// (WEBFEAT-03). The API leaves out anything secret-shaped.
    pub config: Option<String>,
}

/// `HTTPS_PROXY` or `ALL_PROXY` is set while a source connects directly.
pub const WARN_PROXY_ENV: &str = "HTTPS_PROXY or ALL_PROXY is set, but source plugins never use \
     it: this source connects directly. To send it through a proxy, choose SOCKS5.";
/// The proxy resolves names and is on the user's network: the trade, plainly
/// (runner, #394).
pub const WARN_LAN_PROXY_DNS: &str = "The proxy resolves names, so lookups stay inside the \
     tunnel. Because the proxy is on your network, a public name that resolves to one of your \
     devices would reach that device. Choosing Lodestar's DNS prevents that, but lookups then \
     leave outside the tunnel.";
/// The saved egress setting can't be read.
pub const WARN_SETTING_UNREADABLE: &str = "This source's saved network setting couldn't be \
     read, so its requests are refused rather than sent directly. Set its network route again.";

/// The warnings for a source's egress: `saved` as saved, `live` as it
/// runs, whether a proxy variable is set, and who resolves names on a
/// SOCKS5 route left on `auto` for this plugin ([`crate::egress::auto_dns`]).
/// The running route is judged only while it was built from what's saved:
/// once the user changes the setting, the warnings follow the new one.
pub fn egress_warnings(
    saved: &SavedEgress,
    live: Option<&crate::EgressLive>,
    proxy_env: bool,
    auto_dns: SocksDns,
) -> Vec<&'static str> {
    let mut out = Vec::new();
    let setting = match saved {
        Ok(s) => s,
        Err(Unreadable) => return vec![WARN_SETTING_UNREADABLE],
    };
    if proxy_env && *setting == EgressSetting::Direct {
        out.push(WARN_PROXY_ENV);
    }
    let current = live.filter(|l| l.setting == *saved);
    let lan_proxy_dns = match current.and_then(|l| l.route.as_ref()) {
        Some(lodestar_sources::Egress::Socks5 { proxy, dns }) => {
            *dns == SocksDns::Proxy && lodestar_sources::egress::on_lan(proxy.ip())
        }
        // Not running, or not on what's saved: judge the saved setting.
        // A name's address is known only once it has resolved.
        _ => match setting {
            EgressSetting::Socks5(ProxySpec { host, dns, .. }) => {
                dns.unwrap_or(auto_dns) == SocksDns::Proxy
                    && host.parse().is_ok_and(lodestar_sources::egress::on_lan)
            }
            EgressSetting::Direct => false,
        },
    };
    if lan_proxy_dns {
        out.push(WARN_LAN_PROXY_DNS);
    }
    out
}

/// Why enabling a source whose class needs consent is refused, as the
/// API's message says it (X-consent-gate-052).
pub const CONSENT_GATE_REASON: &str = "this source asks for your consent before it's turned \
     on, and this version of Lodestar can't show you an approved consent text yet, so it stays \
     off. It can be turned on in a later version";

/// Why enabling a source is refused while no address is saved for it to
/// contact ([`lodestar_sources::SourcePlugin::saved_addresses`]): its
/// dialog names the address its credentials are sent to.
pub const NO_ADDRESS_REASON: &str =
    "this source has no address yet: save its address in its settings, then turn it on";

/// Why turning an Account source on is refused without the addresses the
/// user was shown ([`SourceChange::shown`]): they say where its
/// credentials go, and nothing else in the request does.
pub const NOT_SHOWN_REASON: &str =
    "turning this source on needs the addresses you were shown: send its endpoints with it";

/// Whether this build ships the owner-approved dialog for `class`
/// (§2.49), so a source of that class may be turned on through
/// [`Control::update_source`] and kept on at a start. Passing it opens
/// nothing by itself: the class's own condition ([`consent::need_with`])
/// still has to hold, which for External, Restricted and Overlay is an
/// accepted acknowledgement of exactly the current text version
/// ([`consent::text_version`]) and address list, for Account its stored
/// credentials and a saved address, and for Account, Restricted and
/// Overlay the admin password on every enable as well.
///
/// - **None:** shows no dialog.
/// - **Restricted and Overlay:** SRC-15b's dialogs show their approved
///   texts (X-consent-gate-lift).
/// - **External:** refused. The Legal Notice says the torrent cache can't
///   be turned on in this version; it opens in X-consent-gate-lift-external
///   once the owner approves the notice's new wording.
/// - **Account:** SRC-15c's credentials dialog shows its approved text and
///   asks for the admin password (X-consent-gate-lift-account).
///
/// A class this build doesn't know can't reach here: [`Consent`] is
/// closed, and a stored record naming an unknown class doesn't decode
/// ([`Ack::decode`]), so it counts as no acknowledgement.
pub const fn consent_text_approved(class: Consent) -> bool {
    match class {
        Consent::None | Consent::Account | Consent::Restricted | Consent::Overlay => true,
        Consent::External => false,
    }
}

/// Why a start switched a source off, as its
/// `pipeline.source_state_changed` event's `reason`: its class's consent
/// text isn't approved in this build ([`consent_text_approved`]).
pub const REASON_TEXT_UNAPPROVED: &str = "consent_text_unapproved";
/// Why a start switched a source off: its class condition no longer
/// holds (§18.7, §18.9; [`consent::need_in`]): the consent text or
/// endpoints changed since it was acknowledged, its credentials are gone,
/// or it was enabled some other way.
pub const REASON_LAPSED: &str = "consent_lapsed";
/// Why a change of a source's address or proxy switched it off: the
/// credentials it needs were saved for the one before it, and went with it.
pub const REASON_CREDENTIALS_REMOVED: &str = "credentials_removed";

/// Switches off, at a start and before anything runs, every enabled
/// source that may not run (both start checks live here; the name is
/// from when it held only the class check), and logs `pipeline.source_state_changed` with
/// the reason:
/// - [`REASON_TEXT_UNAPPROVED`]: this build doesn't ship its class's
///   approved dialog ([`consent_text_approved`]: External today), so one
///   turned on by an earlier build (a nightly, or a backup restored from
///   one) doesn't run. Its stored acknowledgement is left as it is: once
///   the dialog ships, `consent::need_in_with` decides whether it covers
///   it (blocking).
/// - [`REASON_LAPSED`]: its class condition no longer holds
///   ([`consent::need_in_with`] against the plugin's declared
///   credentials, §18.7, §18.9).
///
/// The class check comes first, so a source that fails both is logged
/// once, as unapproved.
pub(crate) fn switch_off_unapproved<'a>(
    store: &mut Store,
    sources: impl IntoIterator<
        Item = (
            (
                &'a lodestar_sources::Manifest,
                &'a [lodestar_sources::consent::CredentialSpec],
            ),
            &'a SourceId,
        ),
    >,
) -> Result<(), lodestar_store::Error> {
    let rows = store.sources()?;
    for ((manifest, spec), id) in sources {
        let enabled = rows
            .iter()
            .any(|r| r.id == *id && r.state == SourceState::Enabled);
        if !enabled {
            continue;
        }
        let approved = consent_text_approved(manifest.consent);
        let need = if approved {
            consent::need_in_with(store, manifest, spec)?
        } else {
            None
        };
        let Some(reason) = off_reason(approved, need) else {
            continue;
        };
        store.set_source_state(*id, SourceState::Disabled)?;
        lodestar_log::log_event!(
            crate::log_events::SOURCE_STATE_CHANGED,
            plugin = manifest.id,
            state = crate::log_events::state(SourceState::Disabled),
            reason = reason
        );
    }
    Ok(())
}

/// Why a start switches off an enabled source, if it does: `approved` is
/// [`consent_text_approved`] for its class, `need` what
/// [`consent::need_in`] says it still needs.
fn off_reason(approved: bool, need: Option<Need>) -> Option<&'static str> {
    if !approved {
        Some(REASON_TEXT_UNAPPROVED)
    } else if need.is_some() {
        Some(REASON_LAPSED)
    } else {
        None
    }
}

/// Whether a source that isn't enabled may be turned on by `change`,
/// decided from what's stored: `Ok(Some(record))` enables it and writes
/// that new acknowledgement, `Ok(None)` enables it on what's stored, and
/// anything else is refused. Every check must pass, in this order, and a
/// case none of them lets through is refused:
/// 1. `approved` ([`consent_text_approved`] for its class): else the gate's
///    refusal, before anything else is looked at.
/// 2. No purge under way (`purge_pending`, SRC-14b).
/// 3. An address to contact, for a plugin whose settings name it
///    (`no_address`): else its dialog would name none.
/// 4. Its class condition ([`consent::need_with`] against `spec`, the
///    plugin's declared credentials): Account's credentials stored, and
///    left by this change ([`Held`]), or for
///    External, Restricted and Overlay an accepted acknowledgement that
///    covers the current text version and addresses, either `stored` or
///    named exactly by `change`.
/// 5. Account, Restricted and Overlay: the admin password, every time
///    ([`consent::needs_password`]).
#[allow(clippy::too_many_arguments)]
fn enable_decision(
    approved: bool,
    purge_pending: bool,
    no_address: bool,
    manifest: &lodestar_sources::Manifest,
    spec: &[consent::CredentialSpec],
    stored: Option<&Ack>,
    credentials: Held<'_>,
    change: &SourceChange,
) -> Result<Option<String>, SourceError> {
    if !approved {
        return Err(SourceError::Invalid {
            field: "enabled",
            reason: CONSENT_GATE_REASON.into(),
        });
    }
    if purge_pending {
        return Err(SourceError::Invalid {
            field: "enabled",
            reason: "a purge of this source didn't finish: purge it again to finish, then \
                     enable it"
                .into(),
        });
    }
    if no_address {
        return Err(SourceError::Invalid {
            field: "enabled",
            reason: NO_ADDRESS_REASON.into(),
        });
    }
    let mut ack = None;
    match consent::need_with(manifest, spec, stored, &credentials.left()) {
        None => {}
        Some(Need::Credentials) => return Err(SourceError::CredentialsRequired),
        Some(Need::Endpoints | Need::Consent) => {
            let wanted = consent::version(manifest);
            if change.consent != Some(manifest.consent)
                || change.consent_version.as_deref() != Some(wanted.as_str())
            {
                return Err(SourceError::ConsentRequired {
                    class: manifest.consent,
                    version: wanted,
                });
            }
            ack = Some(Ack::of(manifest).encode());
        }
    }
    // Enabling Account, Restricted or Overlay asks for the password every
    // time, not only when the consent is first accepted (§20.11: never
    // remembered).
    if consent::needs_password(manifest.consent) && !change.password_confirmed {
        return Err(SourceError::PasswordRequired);
    }
    Ok(ack)
}

/// The names of a source's stored credentials, and of those a change
/// removes.
#[derive(Clone, Copy)]
struct Held<'a> {
    names: &'a [String],
    dropped: &'a [String],
}

impl Held<'_> {
    /// The names as they'll be once the change is saved.
    fn left(self) -> Vec<String> {
        let mut left = self.names.to_vec();
        left.retain(|n| !self.dropped.contains(n));
        left
    }
}

/// The largest settings document `PATCH /sources/{id}` takes, in bytes.
/// A plugin's own rules are tighter (a torrent cache's list is at most
/// about 4 KiB); this bounds what reaches them.
pub const MAX_CONFIG_BYTES: usize = 16 * 1024;

#[derive(Clone, Default, PartialEq, Eq)]
pub struct SourceChange {
    pub enabled: Option<bool>,
    pub priority: Option<Priority>,
    /// The consent class the user acknowledged, for enabling a source
    /// whose class needs it...
    pub consent: Option<Consent>,
    /// ...and the version of what they were shown ([`consent::version`]).
    pub consent_version: Option<String>,
    /// The addresses the user was shown ([`SourceView::addresses`]), if
    /// they were shown any: refused whole when they aren't the source's now.
    /// Turning an Account source on needs them ([`NOT_SHOWN_REASON`]).
    pub shown: Option<Vec<String>>,
    /// The caller checked the admin password for this change. Enabling an
    /// Account, Restricted or Overlay source needs it, every time (Q13,
    /// [`consent::needs_password`]), and so does any egress change.
    pub password_confirmed: bool,
    pub egress: Option<EgressSetting>,
    /// `Some(windows)` sets them (`[]`: any time).
    pub schedule: Option<Vec<Window>>,
    pub agents: Option<u32>,
    /// The plugin's settings as JSON, checked by the plugin
    /// (`SourcePlugin::check_config`). Applies at the next start.
    pub config: Option<String>,
}

impl std::fmt::Debug for SourceChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourceChange")
            .field("enabled", &self.enabled)
            .field("priority", &self.priority)
            .field("consent", &self.consent)
            .field(
                "consent_version",
                &self.consent_version.as_ref().map(|_| "…"),
            )
            // Addresses can be per-user ones.
            .field("shown", &self.shown.as_ref().map(|_| "…"))
            .field("password_confirmed", &self.password_confirmed)
            .field("egress", &self.egress)
            .field("schedule", &self.schedule)
            .field("agents", &self.agents)
            // Settings can hold a per-user address: never printed.
            .field("config", &self.config.as_ref().map(|_| "…"))
            .finish()
    }
}

/// Its `Debug` leaves out a consent version, which holds every address
/// (they can be per-user ones).
pub enum SourceError {
    Unknown,
    /// Enabling needs an acknowledgement of this class, at this version
    /// (a missing, wrong or stale one).
    ConsentRequired {
        class: Consent,
        version: String,
    },
    /// Accepting this class's consent needs the admin password.
    PasswordRequired,
    /// Enabling needs the source's credentials stored first.
    CredentialsRequired,
    /// The source's addresses aren't the ones the user was shown.
    AddressesChanged,
    /// A credential change was refused.
    Credential(CredentialRefusal),
    /// The credentials couldn't be sealed (the key file couldn't be
    /// read or created). Carries nothing secret.
    Sealing,
    /// A setting was refused: `field` names it, `reason` says why.
    Invalid {
        field: &'static str,
        reason: String,
    },
    Store(Error),
}

impl std::fmt::Debug for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SourceError::Unknown => f.write_str("Unknown"),
            SourceError::ConsentRequired { class, .. } => f
                .debug_struct("ConsentRequired")
                .field("class", class)
                .finish_non_exhaustive(),
            SourceError::PasswordRequired => f.write_str("PasswordRequired"),
            SourceError::CredentialsRequired => f.write_str("CredentialsRequired"),
            SourceError::AddressesChanged => f.write_str("AddressesChanged"),
            SourceError::Credential(r) => f.debug_tuple("Credential").field(r).finish(),
            SourceError::Sealing => f.write_str("Sealing"),
            SourceError::Invalid { field, reason } => f
                .debug_struct("Invalid")
                .field("field", field)
                .field("reason", reason)
                .finish(),
            SourceError::Store(e) => f.debug_tuple("Store").field(e).finish(),
        }
    }
}

impl From<Error> for SourceError {
    fn from(e: Error) -> SourceError {
        SourceError::Store(e)
    }
}

impl From<lodestar_store::Error> for SourceError {
    fn from(e: lodestar_store::Error) -> SourceError {
        SourceError::Store(Error::Store(e))
    }
}

/// One credential change: a value to store, or `None` to remove it.
pub type CredentialChange = (String, Option<Secret>);

#[derive(Debug)]
struct State {
    /// What's applied: `wanted`, or paused while `held`.
    paused: bool,
    /// The pause the settings ask for.
    wanted: bool,
    /// The setup hold is on.
    held: bool,
    /// The VPN hold (X-vpn-bind): why the crawl's interface is down.
    vpn: Option<Down>,
    since: i64,
    /// The last intensity recorded, so a repeat writes no event.
    intensity: Intensity,
    priorities: HashMap<SourceId, Priority>,
    /// Sources whose plugin was stopped since this start (turned off or
    /// purged): one runs again only from the next start
    /// ([`SourceView::stopped`]).
    stopped: std::collections::HashSet<SourceId>,
}

struct Inner {
    monitor: Monitor,
    dht: Option<Arc<DhtSource>>,
    store: Arc<Mutex<Store>>,
    epoch: Instant,
    /// Unix seconds at `epoch`.
    epoch_unix: i64,
    /// Serializes pause changes, so each is applied and recorded once.
    toggle: tokio::sync::Mutex<()>,
    state: Mutex<State>,
    samples: Mutex<Samples>,
    /// For each source whose plugin keeps the credentials it was built
    /// with (`SourcePlugin::pins_credentials`), its credentials as stored
    /// at this start ([`sealed_credentials`]).
    sealed_at_start: HashMap<SourceId, Sealed>,
}

/// A source's credentials as stored: each name its policy declares, with
/// its sealed value, or `None` when none is stored. Every write seals
/// afresh with a new random nonce, so any write since changes it, even
/// one of the same value. It holds ciphertext only, never a secret or a
/// hash of one, and is never logged or returned.
type Sealed = Vec<(&'static str, Option<Vec<u8>>)>;

/// `status`'s declared credentials as stored now (blocking: reads the
/// store).
fn sealed_credentials(store: &Store, status: &SourceStatus) -> Result<Sealed, Error> {
    status
        .policy
        .credentials
        .iter()
        .map(|c| Ok((c.name, store.source_secret(status.manifest.id, c.name)?)))
        .collect()
}

/// A cloneable handle on the running pipeline's controls.
#[derive(Clone)]
pub struct Control {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Control {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Control").finish_non_exhaustive()
    }
}

impl Control {
    /// Takes over a started pipeline, whose pool and DHT already have
    /// `paused` (`PoolConfig::paused`, the node's `Config::paused`), and
    /// starts the sampler. A pipeline held for setup started its pool
    /// paused whatever `paused` says; this lifts the hold when setup
    /// completes, then applies the setting. `store` is a connection for
    /// events and source settings, apart from the writer's.
    pub async fn start(
        monitor: Monitor,
        dht: Option<Arc<DhtSource>>,
        store: Arc<Mutex<Store>>,
        paused: bool,
        intensity: Intensity,
    ) -> Result<Control, Error> {
        // A DHT whose stored state kept it from starting is off.
        let dht = dht.filter(|d| {
            let id = d.manifest().id;
            monitor
                .sources()
                .iter()
                .any(|s| s.plugin == id && s.enabled)
        });
        // A pause that outlived a restart dates from the pause itself.
        let started_at = monitor.started_at();
        let since = {
            let store = store.clone();
            tokio::task::spawn_blocking(move || {
                let last = store
                    .lock()
                    .expect("store lock")
                    .last_event(&[event::PAUSE, event::RESUME])?;
                Ok::<_, Error>(
                    last.filter(|e| paused && e.kind == event::PAUSE)
                        .map_or(started_at, |e| e.at),
                )
            })
            .await
            .map_err(Error::Join)??
        };
        let priorities = monitor
            .sources()
            .iter()
            .map(|s| (s.id, s.priority))
            .collect();
        let hold = monitor
            .setup_done()
            .filter(|rx| crate::setup_hold::held(Some(rx)))
            .cloned();
        let held = hold.is_some();
        let vpn_guard = monitor.vpn().cloned();
        let vpn = vpn_guard.as_ref().and_then(|g| vpn_down(g.state()));
        // Held, the DHT starts paused too, whenever its plugin starts.
        if let (true, Some(dht)) = (held, &dht) {
            dht.set_paused(true);
        }
        // Set up between the pipeline's start (which paused the pool for
        // the hold) and now: the pool takes the setting's value here.
        // Likewise for an interface that came up since (X-vpn-bind); one
        // that's down keeps the pool paused.
        if (monitor.setup_done().is_some() || vpn_guard.is_some())
            && !held
            && !paused
            && vpn.is_none()
        {
            monitor.pool().set_paused(false).await;
        }
        // An interface that went down since the pipeline started (X-vpn-bind):
        // the pool and the DHT may still be running, and the state below
        // already reads paused, so no later change would pause them.
        if vpn.is_some() {
            monitor.pool().set_paused(true).await;
            if let Some(dht) = &dht {
                dht.set_paused(true);
            }
        }
        // The scrape scheduler, which started as the pool did.
        if let Some(health) = monitor.health() {
            health.set_paused(paused || held || vpn.is_some());
        }
        // What a pinning plugin was built with: the start's credentials.
        // This relies on nothing writing a credential between the plugin's
        // build and here. That holds by construction: credentials are
        // written only through `Control` (`update_credentials`, and a
        // purge's `finish_purge`), and no `Control` exists until this
        // returns. Keep it so: a writer outside `Control` that ran before
        // this would leave the source running on an older key with
        // `config_pending` false.
        let pinning: Vec<SourceStatus> = monitor
            .sources()
            .into_iter()
            .filter(|s| monitor.pins_credentials(s.id))
            .collect();
        let sealed_at_start = {
            let store = store.clone();
            tokio::task::spawn_blocking(move || {
                let store = store.lock().expect("store lock");
                pinning
                    .iter()
                    .map(|s| Ok((s.id, sealed_credentials(&store, s)?)))
                    .collect::<Result<HashMap<_, _>, Error>>()
            })
            .await
            .map_err(Error::Join)??
        };
        let control = Control {
            inner: Arc::new(Inner {
                monitor,
                dht,
                store,
                epoch: Instant::now(),
                epoch_unix: unix_now(),
                toggle: tokio::sync::Mutex::new(()),
                state: Mutex::new(State {
                    paused: paused || held || vpn.is_some(),
                    wanted: paused,
                    held,
                    vpn,
                    since,
                    intensity,
                    priorities,
                    stopped: Default::default(),
                }),
                samples: Mutex::default(),
                sealed_at_start,
            }),
        };
        control.sample_now();
        tokio::spawn(sampler(Arc::downgrade(&control.inner)));
        if let Some(guard) = vpn_guard {
            if let Some(why) = vpn {
                lodestar_log::log_event!(crate::log_events::VPN_DOWN, reason = why.code());
            }
            let inner = Arc::downgrade(&control.inner);
            tokio::spawn(follow_vpn(inner, guard.subscribe()));
        }
        if let Some(hold) = hold {
            let inner = Arc::downgrade(&control.inner);
            tokio::spawn(async move {
                crate::setup_hold::released(hold).await;
                if let Some(inner) = inner.upgrade() {
                    Control { inner }.release_setup_hold().await;
                }
            });
        }
        Ok(control)
    }

    /// Lifts the setup hold and applies the setting's pause (LEGAL-2).
    async fn release_setup_hold(&self) {
        let _one = self.inner.toggle.lock().await;
        let paused = {
            let mut st = self.state();
            st.held = false;
            st.wanted || st.vpn.is_some()
        };
        self.apply_effective(paused).await;
    }

    /// The VPN hold (X-vpn-bind): paused while the interface is down
    /// (`Some`), and back to what the setting and the setup hold say once
    /// it's up.
    async fn apply_vpn(&self, down: Option<Down>) {
        let _one = self.inner.toggle.lock().await;
        let (was, paused) = {
            let mut st = self.state();
            let was = std::mem::replace(&mut st.vpn, down);
            (was, st.wanted || st.held || down.is_some())
        };
        match (was, down) {
            (None, Some(why)) => {
                lodestar_log::log_event!(crate::log_events::VPN_DOWN, reason = why.code());
            }
            (Some(_), None) => lodestar_log::log_event!(crate::log_events::VPN_UP),
            _ => {}
        }
        self.apply_effective(paused).await;
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner.state.lock().expect("control state lock")
    }

    fn now_t(&self) -> u64 {
        self.inner.epoch.elapsed().as_secs()
    }

    /// Applies the crawler settings as they are *now*: `current` is read
    /// under the same lock every change goes through, so after any number
    /// of concurrent saves the last one to finish applies the newest
    /// value, and the process never stays out of step with the registry.
    /// Each change is recorded once ([`crate::event`]).
    pub async fn sync(&self, current: impl FnOnce() -> (bool, Intensity)) {
        let _one = self.inner.toggle.lock().await;
        let (paused, intensity) = current();
        self.apply_paused(paused).await;
        self.apply_intensity(intensity).await;
    }

    /// Pauses or resumes harvesting and fetching, and records it.
    /// Idempotent: `false` (and nothing recorded) when it already was.
    pub async fn set_paused(&self, paused: bool) -> bool {
        let _one = self.inner.toggle.lock().await;
        self.apply_paused(paused).await
    }

    /// Records an intensity change (the node takes it from the settings
    /// registry). `false` when it's the one recorded last.
    pub async fn note_intensity(&self, intensity: Intensity) -> bool {
        let _one = self.inner.toggle.lock().await;
        self.apply_intensity(intensity).await
    }

    /// With `toggle` held: records the setting's pause and applies it,
    /// unless the setup hold keeps the crawler paused anyway.
    async fn apply_paused(&self, wanted: bool) -> bool {
        let paused = {
            let mut st = self.state();
            st.wanted = wanted;
            wanted || st.held || st.vpn.is_some()
        };
        self.apply_effective(paused).await
    }

    /// With `toggle` held.
    async fn apply_effective(&self, paused: bool) -> bool {
        if self.state().paused == paused {
            return false;
        }
        // Pausing stops the pool and the scrapes first, so they ask the DHT
        // nothing more.
        // Resuming starts the DHT first: the node forwards the change ahead
        // of any later peer request on the same command channel, so the
        // pool's requeued lookups never reach a still-paused actor and wait
        // out a refusal back-off. The scrapes come last, for the same
        // reason.
        if paused {
            if let Some(health) = self.inner.monitor.health() {
                health.set_paused(true);
            }
            self.inner.monitor.pool().set_paused(true).await;
        }
        if let Some(dht) = &self.inner.dht {
            dht.set_paused(paused);
        }
        if !paused {
            self.inner.monitor.pool().set_paused(false).await;
            if let Some(health) = self.inner.monitor.health() {
                health.set_paused(false);
            }
        }
        {
            let mut st = self.state();
            st.paused = paused;
            st.since = unix_now();
        }
        if !paused {
            let now = self.now_t();
            self.inner.samples.lock().expect("samples lock").rates_from = now;
        }
        lodestar_log::log_event!(
            crate::log_events::CRAWLER_TOGGLED,
            state = if paused { "paused" } else { "resumed" }
        );
        let kind = if paused { event::PAUSE } else { event::RESUME };
        // The pause is applied either way; a lost event costs Insights a
        // gap annotation, not the user their pause.
        if let Err(e) = self.record(kind, String::new()).await {
            lodestar_log::log_event!(
                crate::log_events::EVENT_UNRECORDED,
                what = "pause",
                error = crate::log_events::error(&e)
            );
        }
        true
    }

    /// With `toggle` held.
    async fn apply_intensity(&self, intensity: Intensity) -> bool {
        {
            let mut st = self.state();
            if st.intensity == intensity {
                return false;
            }
            st.intensity = intensity;
        }
        if let Err(e) = self
            .record(event::INTENSITY, intensity_name(intensity).into())
            .await
        {
            lodestar_log::log_event!(
                crate::log_events::EVENT_UNRECORDED,
                what = "intensity",
                error = crate::log_events::error(&e)
            );
        }
        true
    }

    async fn record(&self, kind: u32, detail: String) -> Result<(), Error> {
        let store = self.inner.store.clone();
        tokio::task::spawn_blocking(move || {
            store.lock().expect("store lock").write(&WriteBatch {
                events: &[Event {
                    at: unix_now(),
                    kind,
                    detail,
                }],
                ..WriteBatch::default()
            })
        })
        .await
        .map_err(Error::Join)??;
        Ok(())
    }

    /// The interface the crawl is limited to (X-vpn-bind), as it was set
    /// at this start; `None` for any route.
    pub fn vpn_interface(&self) -> Option<String> {
        self.inner
            .monitor
            .vpn()
            .map(|g| g.interface().name().to_owned())
    }

    pub fn status(&self) -> CrawlerStatus {
        let (paused, since, waiting_for_setup, vpn) = {
            let st = self.state();
            (st.paused, st.since, st.held, st.vpn)
        };
        let vpn = self.inner.monitor.vpn().map(|_| VpnStatus {
            down: vpn.map(Down::code),
        });
        let p = self.inner.monitor.pool_stats();
        let get = |a: &std::sync::atomic::AtomicU64| a.load(std::sync::atomic::Ordering::Relaxed);
        CrawlerStatus {
            paused,
            waiting_for_setup,
            since,
            vpn,
            dht: self
                .inner
                .dht
                .as_ref()
                .and_then(|d| d.stats())
                .map(|s| DhtStatus {
                    bootstrapped: s.routing_nodes > 0,
                    routing_nodes: s.routing_nodes,
                    outstanding: s.outstanding,
                }),
            fetching: get(&p.active),
            queued: get(&p.waiting),
            lookups: get(&p.lookups),
        }
    }

    /// Keys harvested and info dicts fetched per hour, over the last
    /// [`RATE_WINDOW_SECS`]; `None` until enough has been sampled, and
    /// while paused (a gap, not a zero: §10.9).
    pub fn rates(&self) -> (Option<f64>, Option<f64>) {
        if self.state().paused {
            return (None, None);
        }
        let s = self.inner.samples.lock().expect("samples lock");
        (s.per_hour(|x| x.received), s.per_hour(|x| x.fetched))
    }

    pub fn network(&self) -> NetworkCheck {
        let s = self.inner.samples.lock().expect("samples lock");
        let start = s.bootstrapped_at.map(|b| b.max(s.window_from));
        NetworkCheck {
            external: s.external,
            reach: s.reachability(self.inner.dht.is_some()),
            window_started_at: start.map(|t| self.inner.epoch_unix + t as i64),
        }
    }

    /// Starts the reachability window again (after changing a port
    /// forward, say). `Err(seconds)` to wait when asked too often.
    pub fn restart_network_check(&self) -> Result<NetworkCheck, u64> {
        let now = self.now_t();
        {
            let mut s = self.inner.samples.lock().expect("samples lock");
            if let Some(last) = s.last_restart
                && now < last + RESTART_EVERY_SECS
            {
                return Err(last + RESTART_EVERY_SECS - now);
            }
            s.last_restart = Some(now);
            // The ring stays: the rates read it too.
            s.window_from = now;
            s.bootstrapped_at = None;
        }
        self.sample_now();
        Ok(self.network())
    }

    /// Reads the counters into the ring.
    fn sample_now(&self) {
        sample(&self.inner);
    }

    /// The highest torrent id stored (blocking: one index probe).
    pub fn max_torrent_id(&self) -> Result<i64, Error> {
        Ok(self.inner.store.lock().expect("store lock").max_id()?)
    }

    /// Every source of this build with its stored state, priority and
    /// health (blocking: reads the store).
    pub fn sources(&self) -> Result<Vec<SourceView>, Error> {
        let statuses = self.inner.monitor.sources();
        let hour = unix_now().div_euclid(3600);
        let (rows, cohorts, gates, unverified) = {
            let store = self.inner.store.lock().expect("store lock");
            let gates = statuses
                .iter()
                .map(|s| {
                    let need = consent::need_in_with(&store, &s.manifest, s.policy.credentials)?;
                    let names = store.source_secret_names(s.manifest.id)?;
                    let settings = saved_settings(&store, s.manifest.id, false)?;
                    let pending = store.source_purge_started(s.manifest.id)?.is_some();
                    let config = if s.config_editable {
                        store.source_setting(s.manifest.id, SourceSetting::Config)?
                    } else {
                        None
                    };
                    // A pinning plugin runs on the start's credentials, so
                    // any saved since wait for the next start. (A source
                    // stopped since, as a purge does, is left out below.)
                    let rekeyed = match self.inner.sealed_at_start.get(&s.id) {
                        Some(at_start) => sealed_credentials(&store, s)? != *at_start,
                        None => false,
                    };
                    Ok((s.id, (need, names, settings, pending, config, rekeyed)))
                })
                .collect::<Result<HashMap<_, _>, Error>>()?;
            let unverified: HashMap<SourceId, u64> = store
                .unverified_source_counts(lodestar_store::unverified::Network::Bt)?
                .into_iter()
                .collect();
            (
                store.sources()?,
                store.cohorts(hour - 23, hour + 1)?,
                gates,
                unverified,
            )
        };
        let (priorities, stopped) = {
            let state = self.state();
            (state.priorities.clone(), state.stopped.clone())
        };
        let started_at = self.inner.monitor.started_at();
        let proxy_env = crate::egress::proxy_env_set();
        Ok(statuses
            .into_iter()
            .map(|status| {
                let row = rows.iter().find(|r| r.id == status.id);
                let (need, credentials, settings, purge_pending, saved_config, rekeyed) =
                    gates.get(&status.id).cloned().unwrap_or_default();
                // Compared in the plugin's saved form. Settings it refuses
                // are built as its defaults at the start, so they aren't
                // pending either.
                let config_pending = saved_config.as_ref().is_some_and(|saved| {
                    let monitor = &self.inner.monitor;
                    match monitor.check_config(status.id, saved) {
                        Some(Ok(form)) => monitor.running_config(status.id) != Some(form),
                        _ => false,
                    }
                }) || (rekeyed && !stopped.contains(&status.id));
                let egress_warnings = egress_warnings(
                    &settings.egress,
                    status.egress.as_ref(),
                    proxy_env,
                    status.auto_dns,
                );
                let count = |stage: Stage| -> i64 {
                    cohorts
                        .iter()
                        .filter(|c| c.source == status.id && c.stage == stage as u8)
                        .map(|c| c.count)
                        .sum()
                };
                SourceView {
                    // A source with no state row is off: nothing records
                    // it as turned on.
                    state: row.map_or(SourceState::Disabled, |r| r.state),
                    version: row.map_or_else(String::new, |r| r.version.clone()),
                    priority: priorities
                        .get(&status.id)
                        .copied()
                        .unwrap_or(status.priority),
                    harvested_24h: count(Stage::Harvested),
                    stored_24h: count(Stage::Stored),
                    unverified: unverified.get(&status.id).copied().unwrap_or(0),
                    last_run: status.enabled.then_some(started_at),
                    need,
                    consent_version: consent::version(&status.manifest),
                    addresses: self
                        .inner
                        .monitor
                        .saved_addresses(status.id, saved_config.as_deref())
                        .unwrap_or_else(|| consent::addresses(&status.manifest)),
                    credentials,
                    credentials_removed: Vec::new(),
                    settings,
                    egress_warnings,
                    purge_pending,
                    config_pending,
                    stopped: stopped.contains(&status.id),
                    // As the plugin's own check reads it back: what a
                    // start would build from, and nothing the check refuses.
                    config: saved_config.and_then(|saved| {
                        match self.inner.monitor.check_config(status.id, &saved) {
                            Some(Ok(form)) => Some(form),
                            _ => None,
                        }
                    }),
                    status,
                }
            })
            .collect())
    }

    /// Enables or disables a source and sets its priority. The priority
    /// applies at once. Disabling stops its plugin at once
    /// ([`stop_disabled`](Self::stop_disabled)); enabling it takes effect
    /// at the next start. Enabling checks the source's class condition (§18.7,
    /// [`consent::need`]) against the store under the store's lock, and
    /// writes a new acknowledgement and the state in one transaction:
    /// - External, Restricted and Overlay need `change.consent` and
    ///   `change.consent_version` naming the class and the current version
    ///   unless an acknowledgement of that version is stored; Restricted
    ///   and Overlay also need `change.password_confirmed`, every time
    ///   they're enabled.
    /// - Account needs its declared required credentials stored
    ///   ([`Control::update_credentials`], [`consent::need_with`]) and
    ///   `change.password_confirmed`, every time.
    ///
    /// A source whose settings name its address needs one saved, or sent
    /// with the enable ([`NO_ADDRESS_REASON`]).
    ///
    /// A class whose approved dialog this build doesn't ship
    /// ([`consent_text_approved`]: External today) is refused before
    /// anything else is checked, credentials included, as an invalid
    /// `enabled` naming [`CONSENT_GATE_REASON`].
    pub async fn update_source(
        &self,
        id: SourceId,
        change: SourceChange,
    ) -> Result<SourceView, SourceError> {
        let manifest = self.manifest(id)?;
        let priority = change.priority;
        // The plugin checks its settings before anything is read or
        // written; what's saved is its own form of them. A refusal names
        // the rule, never a value.
        let config = match &change.config {
            None => None,
            Some(json) if json.len() > MAX_CONFIG_BYTES => {
                return Err(SourceError::Invalid {
                    field: "config",
                    reason: format!("the settings are over {} KiB", MAX_CONFIG_BYTES / 1024),
                });
            }
            Some(json) => Some(
                self.inner
                    .monitor
                    .check_config(id, json)
                    .ok_or(SourceError::Unknown)?
                    .map_err(|r| SourceError::Invalid {
                        field: "config",
                        reason: r.0.to_string(),
                    })?,
            ),
        };
        let this = self.clone();
        let rt = tokio::runtime::Handle::current();
        let (disabled, dropped) = tokio::task::spawn_blocking(move || {
            let mut store = this.inner.store.lock().expect("store lock");
            // A source with no state row can't be switched on or off:
            // there's nothing to record the change in. Refused before
            // anything is written.
            let current = store
                .sources()?
                .into_iter()
                .find(|r| r.id == id)
                .ok_or(SourceError::Unknown)?
                .state;
            this.check_shown(&store, &manifest, id, change.shown.as_deref())?;
            let names = store.source_secret_names(manifest.id)?;
            let dropped =
                this.outdated_credentials(&store, &manifest, id, &change, config.as_deref())?;
            let held = Held {
                names: &names,
                dropped: &dropped,
            };
            let mut ack = None;
            let state = match change.enabled {
                Some(true) if current != SourceState::Enabled => {
                    let stored = store
                        .source_consent(manifest.id)?
                        .as_deref()
                        .and_then(Ack::decode);
                    // Settings sent with the enable are the ones saved.
                    let saved = match &config {
                        Some(json) => Some(json.clone()),
                        None => store.source_setting(manifest.id, SourceSetting::Config)?,
                    };
                    let addresses = this.inner.monitor.saved_addresses(id, saved.as_deref());
                    ack = enable_decision(
                        consent_text_approved(manifest.consent),
                        store.source_purge_started(manifest.id)?.is_some(),
                        addresses.is_some_and(|a| a.is_empty()),
                        &manifest,
                        this.policy(id)?.credentials,
                        stored.as_ref(),
                        held,
                        &change,
                    )?;
                    if manifest.consent == Consent::Account && change.shown.is_none() {
                        return Err(SourceError::Invalid {
                            field: "endpoints",
                            reason: NOT_SHOWN_REASON.into(),
                        });
                    }
                    Some(SourceState::Enabled)
                }
                Some(false) if current == SourceState::Enabled => Some(SourceState::Disabled),
                _ => None,
            };
            // A route keeps a source's traffic on the VPN: changing it
            // needs the password, whatever the source's class.
            if change.egress.is_some() && !change.password_confirmed {
                return Err(SourceError::PasswordRequired);
            }
            let mut settings = settings_changes(&change, &this.policy(id)?)?;
            if let Some(json) = config {
                // Applies at the next start, when the plugin is built from
                // it: a list with an address the stored acknowledgement
                // doesn't hold switches the source off there until it's
                // acknowledged again (`consent::need_in`).
                settings.push((SourceSetting::Config, json));
            }
            if let Some(p) = change.priority {
                let key = format!("{PRIORITY_KEY}{}", manifest.id);
                let value = format!("\"{}\"", priority_name(p));
                store.set_settings_text(&[(key.as_str(), value.as_str())])?;
            }
            // One that's on and loses what its class needs goes off in the
            // same write, as when the credential itself is removed.
            let lapsed = state.is_none()
                && current == SourceState::Enabled
                && !dropped.is_empty()
                && this.lapses(&store, &manifest, id, held)?;
            let state = if lapsed {
                Some(SourceState::Disabled)
            } else {
                state
            };
            let off = state.filter(|s| *s != SourceState::Enabled);
            if !settings.is_empty() || off.is_some() {
                let changes: Vec<(SourceSetting, Option<&str>)> = settings
                    .iter()
                    .map(|(k, v)| (*k, Some(v.as_str())))
                    .collect();
                let remove: Vec<&str> = dropped.iter().map(String::as_str).collect();
                store.change_source(
                    id,
                    &SourceWrites {
                        settings: &changes,
                        secrets_remove: &remove,
                        state: off,
                        ..SourceWrites::default()
                    },
                )?;
            }
            if let Some(state) = state {
                if state == SourceState::Enabled {
                    store.enable_source(id, ack.as_deref())?;
                }
                if lapsed {
                    lodestar_log::log_event!(
                        crate::log_events::SOURCE_STATE_CHANGED,
                        plugin = manifest.id,
                        state = crate::log_events::state(state),
                        reason = REASON_CREDENTIALS_REMOVED
                    );
                } else {
                    lodestar_log::log_event!(
                        crate::log_events::SOURCE_STATE_CHANGED,
                        plugin = manifest.id,
                        state = crate::log_events::state(state)
                    );
                }
            }
            // Spawned here, right after the commit, so the stop runs even
            // if the caller goes away while this waits.
            Ok::<_, SourceError>((
                (state == Some(SourceState::Disabled)).then(|| this.stop_disabled(&rt, id)),
                dropped,
            ))
        })
        .await
        .map_err(|e| SourceError::Store(Error::Join(e)))??;
        if let Some(stop) = disabled {
            let _ = stop.await;
        }
        if let Some(p) = priority {
            self.state().priorities.insert(id, p);
            self.inner.monitor.pool().set_weight(id, p.weight()).await;
        }
        let mut view = self.view(id).await?;
        view.credentials_removed = dropped;
        Ok(view)
    }

    /// The names of the stored credentials that `change` would leave beside
    /// an address they weren't saved for, so it removes them: each is only
    /// ever sent where it was saved for, as an integration's secret is
    /// (X-sec-S7-15).
    /// - **The proxy login,** when the saved route is a SOCKS5 proxy (or
    ///   can't be read) and the new one isn't the same host and port. One
    ///   saved while the route was direct belongs to the proxy chosen next.
    /// - **The credentials the plugin declares,** when its settings name its
    ///   address and `config` (as it will be saved) names another. Ones
    ///   saved before any address belong to the first one. They go too when
    ///   the route has another proxy, one more or one less, and what the
    ///   source sends isn't encrypted ([`Monitor::sends_in_clear`]): the
    ///   proxy can read it.
    fn outdated_credentials(
        &self,
        store: &Store,
        manifest: &lodestar_sources::Manifest,
        id: SourceId,
        change: &SourceChange,
        config: Option<&str>,
    ) -> Result<Vec<String>, SourceError> {
        let mut names: Vec<&str> = Vec::new();
        let declared = self.policy(id)?.credentials.iter().map(|c| c.name);
        let saved_config = store.source_setting(manifest.id, SourceSetting::Config)?;
        if let Some(new) = &change.egress {
            // None saved is a direct route.
            let saved = match store.source_setting(manifest.id, SourceSetting::Egress)? {
                None => Some(EgressSetting::Direct),
                Some(text) => EgressSetting::decode(&text),
            };
            if !keeps_proxy_login(saved.as_ref(), new) {
                names.extend([consent::SOCKS5_USERNAME, consent::SOCKS5_PASSWORD]);
            }
            if !same_proxy(saved.as_ref(), new)
                && self
                    .inner
                    .monitor
                    .sends_in_clear(id, saved_config.as_deref())
            {
                names.extend(declared.clone());
            }
        }
        if let (Some(saved), Some(new)) = (&saved_config, config)
            && self.address_moves(id, saved, new)
        {
            names.extend(declared);
        }
        let mut stored = store.source_secret_names(manifest.id)?;
        stored.retain(|n| names.contains(&n.as_str()));
        Ok(stored)
    }

    /// Whether settings `new` name another address than the `saved` ones.
    /// Saved ones that name none (they can't be read) count as another, and
    /// so does any change for a plugin that doesn't say what they name.
    fn address_moves(&self, id: SourceId, saved: &str, new: &str) -> bool {
        let of = |config| self.inner.monitor.saved_addresses(id, Some(config));
        match (of(saved), of(new)) {
            (Some(a), Some(b)) => a != b,
            _ => saved != new,
        }
    }

    /// Whether source `id`, on, no longer meets its class's condition with
    /// the credentials a change leaves it.
    fn lapses(
        &self,
        store: &Store,
        manifest: &lodestar_sources::Manifest,
        id: SourceId,
        held: Held<'_>,
    ) -> Result<bool, SourceError> {
        let ack = store
            .source_consent(manifest.id)?
            .as_deref()
            .and_then(Ack::decode);
        let spec = self.policy(id)?.credentials;
        Ok(consent::need_with(manifest, spec, ack.as_ref(), &held.left()).is_some())
    }

    /// Hands source `id` an address together with the credential for it,
    /// and `row`, which names who did (a companion's hand-over): one
    /// transaction, so a credential is never saved beside an address it
    /// isn't for, whatever stops this. Its other declared credentials go
    /// when the address is another one. Whether the source is on doesn't
    /// change. `expected` is its saved settings as the caller read them:
    /// if they've changed since, nothing is written and this is `false`.
    pub async fn hand_over_source(
        &self,
        id: SourceId,
        sealer: &SourceCredentials,
        expected: Option<String>,
        config: String,
        (name, value): (&'static str, Secret),
        row: (&'static str, String),
    ) -> Result<bool, SourceError> {
        let manifest = self.manifest(id)?;
        let spec = self.policy(id)?.credentials;
        consent::check_declared(spec, name).map_err(SourceError::Credential)?;
        consent::check_value(name, &value).map_err(SourceError::Credential)?;
        let config = self
            .inner
            .monitor
            .check_config(id, &config)
            .ok_or(SourceError::Unknown)?
            .map_err(|r| SourceError::Invalid {
                field: "config",
                reason: r.0.to_string(),
            })?;
        let this = self.clone();
        let sealer = sealer.clone();
        tokio::task::spawn_blocking(move || {
            // Sealed before the store's lock is taken: it may create the
            // key file.
            let sealed = sealer
                .seal(manifest.id, name, &value)
                .map_err(|_| SourceError::Sealing)?;
            let mut store = this.inner.store.lock().expect("store lock");
            let saved = store.source_setting(manifest.id, SourceSetting::Config)?;
            if saved != expected {
                return Ok(false);
            }
            let moves = saved.is_some_and(|s| this.address_moves(id, &s, &config));
            let remove: Vec<&str> = spec
                .iter()
                .map(|c| c.name)
                .filter(|n| moves && *n != name)
                .collect();
            store.change_source(
                id,
                &SourceWrites {
                    settings: &[(SourceSetting::Config, Some(&config))],
                    secrets_set: &[(name, &sealed)],
                    secrets_remove: &remove,
                    row: Some((row.0, &row.1)),
                    ..SourceWrites::default()
                },
            )?;
            Ok(true)
        })
        .await
        .map_err(|e| SourceError::Store(Error::Join(e)))?
    }

    /// Stores or removes a source's credentials, sealed by `sealer` under
    /// the source's own context. Removing what an enabled Account source
    /// needs disables it in the same write. A name is stored only when the
    /// plugin declares it (`Policy::credentials`) or it's a SOCKS5 one
    /// ([`consent::check_declared`]); removing any name is allowed. Values
    /// are never returned, logged or put in an error.
    pub async fn update_credentials(
        &self,
        id: SourceId,
        sealer: &SourceCredentials,
        changes: Vec<CredentialChange>,
    ) -> Result<SourceView, SourceError> {
        self.update_credentials_shown(id, sealer, changes, None)
            .await
    }

    /// [`update_credentials`](Self::update_credentials), by someone who was
    /// shown the source's addresses as `shown`: nothing is stored when
    /// they've changed since ([`SourceError::AddressesChanged`]), so a
    /// credential never lands beside an address it wasn't meant for.
    pub async fn update_credentials_shown(
        &self,
        id: SourceId,
        sealer: &SourceCredentials,
        changes: Vec<CredentialChange>,
        shown: Option<Vec<String>>,
    ) -> Result<SourceView, SourceError> {
        let manifest = self.manifest(id)?;
        let spec = self.policy(id)?.credentials;
        for (name, value) in &changes {
            consent::check_name(name).map_err(SourceError::Credential)?;
            if let Some(v) = value {
                // Only a name the plugin declares, or a SOCKS5 one, is
                // stored; any name may be removed (X-consent-gate-lift r2).
                consent::check_declared(spec, name).map_err(SourceError::Credential)?;
                consent::check_value(name, v).map_err(SourceError::Credential)?;
            }
        }
        let this = self.clone();
        let sealer = sealer.clone();
        let rt = tokio::runtime::Handle::current();
        let disabled = tokio::task::spawn_blocking(move || {
            // Sealed before the store's lock is taken: it may create the
            // key file.
            let mut set = Vec::new();
            let mut remove = Vec::new();
            for (name, value) in &changes {
                match value {
                    Some(v) => set.push((
                        name.as_str(),
                        sealer
                            .seal(manifest.id, name, v)
                            .map_err(|_| SourceError::Sealing)?,
                    )),
                    None => remove.push(name.as_str()),
                }
            }
            let mut store = this.inner.store.lock().expect("store lock");
            this.check_shown(&store, &manifest, id, shown.as_deref())?;
            let mut names: std::collections::BTreeSet<String> = store
                .source_secret_names(manifest.id)?
                .into_iter()
                .collect();
            for (n, _) in &set {
                names.insert((*n).to_string());
            }
            for n in &remove {
                names.remove(*n);
            }
            if names.len() > consent::MAX_CREDENTIALS {
                return Err(SourceError::Credential(CredentialRefusal::TooMany));
            }
            let current = store
                .sources()?
                .into_iter()
                .find(|r| r.id == id)
                .map(|r| r.state);
            let names: Vec<String> = names.into_iter().collect();
            let ack = store
                .source_consent(manifest.id)?
                .as_deref()
                .and_then(Ack::decode);
            let lapses = current == Some(SourceState::Enabled)
                && consent::need_with(&manifest, spec, ack.as_ref(), &names).is_some();
            let state = lapses.then_some(SourceState::Disabled);
            let set: Vec<(&str, &[u8])> = set.iter().map(|(n, v)| (*n, v.as_slice())).collect();
            store.update_source_secrets(id, &set, &remove, state)?;
            if let Some(state) = state {
                lodestar_log::log_event!(
                    crate::log_events::SOURCE_STATE_CHANGED,
                    plugin = manifest.id,
                    state = crate::log_events::state(state)
                );
            }
            // As in `update_source`: spawned right after the commit.
            Ok::<_, SourceError>(lapses.then(|| this.stop_disabled(&rt, id)))
        })
        .await
        .map_err(|e| SourceError::Store(Error::Join(e)))??;
        if let Some(stop) = disabled {
            let _ = stop.await;
        }
        self.view(id).await
    }

    /// Whether `shown`, if given, is what [`SourceView::addresses`] says
    /// now, read under the lock the change is written under.
    fn check_shown(
        &self,
        store: &Store,
        manifest: &lodestar_sources::Manifest,
        id: SourceId,
        shown: Option<&[String]>,
    ) -> Result<(), SourceError> {
        let Some(shown) = shown else { return Ok(()) };
        let saved = store.source_setting(manifest.id, SourceSetting::Config)?;
        let now = self
            .inner
            .monitor
            .saved_addresses(id, saved.as_deref())
            .unwrap_or_else(|| consent::addresses(manifest));
        if now == shown {
            Ok(())
        } else {
            Err(SourceError::AddressesChanged)
        }
    }

    /// Stops source `id`'s plugin now that it's Disabled, as
    /// [`begin_purge`](Self::begin_purge) does but with no purge
    /// (X-tcache-recheck): its stop, up to the plugin stop timeout, then
    /// an abort, and its keys dropped from the fetch pool. The store
    /// already says Disabled, so a key it emits meanwhile isn't written
    /// (SRC-14b). Enabling it again isn't blocked by this: it runs from
    /// the next start, as every enable does.
    ///
    /// Spawned on `rt`, not awaited in place, so a dropped request can't
    /// leave a Disabled source running. Called from the blocking pool
    /// right after the write commits.
    fn stop_disabled(
        &self,
        rt: &tokio::runtime::Handle,
        id: SourceId,
    ) -> tokio::task::JoinHandle<usize> {
        let this = self.clone();
        rt.spawn(async move { this.stop_now(id).await })
    }

    /// Stops `id`'s plugin and remembers it stopped, for the view.
    async fn stop_now(&self, id: SourceId) -> usize {
        self.state().stopped.insert(id);
        self.inner.monitor.stop_source(id).await
    }

    /// Starts purging source `id` (§18.1, SRC-14b), or starts it over: the
    /// first part of a purge job. Needs the admin password (the caller
    /// checked it: `password_confirmed`). Disables the source and records
    /// the purge in the store, so nothing it finds is written from here,
    /// then stops its plugin and drops its keys from the fetch pool.
    /// Returns the keys dropped.
    pub async fn begin_purge(
        &self,
        id: SourceId,
        password_confirmed: bool,
    ) -> Result<u64, SourceError> {
        let manifest = self.manifest(id)?;
        if !password_confirmed {
            return Err(SourceError::PasswordRequired);
        }
        let store = self.inner.store.clone();
        tokio::task::spawn_blocking(move || {
            store
                .lock()
                .expect("store lock")
                .begin_source_purge(id, unix_now())
        })
        .await
        .map_err(|e| SourceError::Store(Error::Join(e)))??;
        lodestar_log::log_event!(
            crate::log_events::SOURCE_STATE_CHANGED,
            plugin = manifest.id,
            state = crate::log_events::state(SourceState::Disabled)
        );
        Ok(self.stop_now(id).await as u64)
    }

    /// One step of the purge: at most `MAX_PURGE_STEP` rows, in one
    /// transaction (`Store::purge_source`). A step that marked torrents for
    /// deriving again (a purged enrichment match, ENR-G, or Adult that only
    /// the purged source gave, X-purge-rederive) has the running writer's
    /// backfill start another pass, so the record and the index change
    /// without waiting for a restart.
    pub async fn purge_step(
        &self,
        id: SourceId,
        from: lodestar_store::unverified::PurgeCursor,
    ) -> Result<lodestar_store::unverified::PurgeStep, SourceError> {
        let store = self.inner.store.clone();
        // The always-adult sources, so a torrent only the purged one made
        // Adult is derived again (X-purge-rederive).
        let adult = crate::source_adult::AdultSources::of(
            self.inner
                .monitor
                .sources()
                .iter()
                .map(|s| (s.id, &s.manifest)),
        );
        let step = tokio::task::spawn_blocking(move || {
            let mut store = store.lock().expect("store lock");
            // Set for this step only: the connection is shared, and its
            // other writes keep the behaviour they had.
            store.set_adult_mark(adult.store_mark());
            let step = store.purge_source(id, from, lodestar_store::unverified::MAX_PURGE_STEP);
            store.set_adult_mark(lodestar_store::AdultMark::default());
            step
        })
        .await
        .map_err(|e| SourceError::Store(Error::Join(e)))?
        .map_err(SourceError::from)?;
        if step.rederive {
            self.inner
                .monitor
                .reenrich
                .store(true, std::sync::atomic::Ordering::Release);
        }
        Ok(step)
    }

    /// Ends the purge once every step is done: the source Purged and its
    /// consent record, credentials and settings dropped, in one
    /// transaction, then every snapshot scrubbed of them (the snapshot
    /// purge's pass). Returns the snapshots the pass changed, and what it
    /// left: every problem it met (a snapshot it couldn't read or write
    /// now, one of an unknown schema, a file it couldn't delete), and each
    /// snapshot the next pass goes on with.
    pub async fn finish_purge(&self, id: SourceId) -> Result<(u64, u64), SourceError> {
        let manifest = self.manifest(id)?;
        let store = self.inner.store.clone();
        let (scrubbed, left) = tokio::task::spawn_blocking(move || {
            let now = unix_now();
            let reopen = {
                let mut store = store.lock().expect("store lock");
                store.finish_source_purge(id, now)?;
                store.reopen_args()
            };
            // On a connection of its own, so the shared one (the Sources
            // routes, the credential lookups) isn't held for the pass.
            let Some((path, config)) = reopen else {
                return Ok((0, 0));
            };
            let mut own = Store::open(&path, config)?;
            // Filter hits age out on the writer's own tick, not here.
            let report = own.purge_snapshots_once(now, i64::MIN);
            Ok::<_, SourceError>((report.purged.len() as u64, report.unfinished() as u64))
        })
        .await
        .map_err(|e| SourceError::Store(Error::Join(e)))??;
        lodestar_log::log_event!(
            crate::log_events::SOURCE_STATE_CHANGED,
            plugin = manifest.id,
            state = crate::log_events::state(SourceState::Purged)
        );
        Ok((scrubbed, left))
    }

    fn policy(&self, id: SourceId) -> Result<lodestar_sources::Policy, SourceError> {
        self.inner
            .monitor
            .sources()
            .into_iter()
            .find(|s| s.id == id)
            .map(|s| s.policy)
            .ok_or(SourceError::Unknown)
    }

    fn manifest(&self, id: SourceId) -> Result<lodestar_sources::Manifest, SourceError> {
        self.inner
            .monitor
            .sources()
            .into_iter()
            .find(|s| s.id == id)
            .map(|s| s.manifest)
            .ok_or(SourceError::Unknown)
    }

    async fn view(&self, id: SourceId) -> Result<SourceView, SourceError> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.sources())
            .await
            .map_err(|e| SourceError::Store(Error::Join(e)))??
            .into_iter()
            .find(|v| v.status.id == id)
            .ok_or(SourceError::Unknown)
    }

    /// The store the control writes through (for the credential store).
    pub fn store(&self) -> Arc<Mutex<Store>> {
        self.inner.store.clone()
    }
}

/// Whether a login saved for a source's proxy stays when its route goes
/// from `saved` (`None`: it can't be read) to `new`: only for the same
/// proxy, whoever resolves names through it. A direct route has no proxy,
/// so a login beside one was saved for the next.
fn keeps_proxy_login(saved: Option<&EgressSetting>, new: &EgressSetting) -> bool {
    matches!(saved, Some(EgressSetting::Direct)) || same_proxy(saved, new)
}

/// Whether the routes `saved` (`None`: it can't be read) and `new` go
/// through the same proxy, or both through none.
fn same_proxy(saved: Option<&EgressSetting>, new: &EgressSetting) -> bool {
    match (saved, new) {
        (Some(EgressSetting::Direct), EgressSetting::Direct) => true,
        (Some(EgressSetting::Socks5(a)), EgressSetting::Socks5(b)) => {
            a.host.eq_ignore_ascii_case(&b.host) && a.port == b.port
        }
        _ => false,
    }
}

/// The settings `change` writes, encoded and checked against the
/// plugin's `policy`.
fn settings_changes(
    change: &SourceChange,
    policy: &lodestar_sources::Policy,
) -> Result<Vec<(SourceSetting, String)>, SourceError> {
    let mut out = Vec::new();
    if let Some(e) = &change.egress {
        if let EgressSetting::Socks5(p) = e
            && (!proxy_host_ok(&p.host) || p.port == 0)
        {
            return Err(SourceError::Invalid {
                field: "egress.proxy",
                reason: "the proxy isn't a host and port".into(),
            });
        }
        out.push((SourceSetting::Egress, e.encode()));
    }
    if let Some(w) = &change.schedule {
        if w.len() > MAX_WINDOWS {
            return Err(SourceError::Invalid {
                field: "schedule",
                reason: format!("a schedule holds at most {MAX_WINDOWS} windows"),
            });
        }
        out.push((SourceSetting::Schedule, encode_schedule(w)));
    }
    if let Some(n) = change.agents {
        let max = policy.max_agents.max(1);
        if n == 0 || n > max {
            return Err(SourceError::Invalid {
                field: "agents",
                reason: if max == 1 {
                    "this source runs one agent; it can't be changed".into()
                } else {
                    format!("this source runs 1 to {max} agents")
                },
            });
        }
        out.push((SourceSetting::Agents, n.to_string()));
    }
    Ok(out)
}

fn sample(inner: &Inner) {
    let get = |a: &std::sync::atomic::AtomicU64| a.load(std::sync::atomic::Ordering::Relaxed);
    let s = Sample {
        t: inner.epoch.elapsed().as_secs(),
        received: get(&inner.monitor.intake_stats().received),
        fetched: get(&inner.monitor.pool_stats().fetched),
        dht: inner
            .dht
            .as_ref()
            .and_then(|d| d.stats())
            .map(|s| DhtSample::from(&s)),
    };
    inner.samples.lock().expect("samples lock").push(s);
}

/// Samples the counters until the control is dropped. The external
/// address comes from the node's snapshot, when it runs.
async fn sampler(inner: Weak<Inner>) {
    loop {
        tokio::time::sleep(SAMPLE_EVERY).await;
        let Some(inner) = inner.upgrade() else { break };
        sample(&inner);
        let node = inner
            .dht
            .as_ref()
            .and_then(|d| d.node_handle().lock().expect("dht handle lock").clone());
        if let Some(node) = node
            && let Some(snap) = node.snapshot().await
        {
            let t = inner.epoch.elapsed().as_secs();
            let mut s = inner.samples.lock().expect("samples lock");
            s.external = snap.external;
            s.unsolicited_at = snap
                .unsolicited_sources
                .iter()
                .map(|age| t.saturating_sub(age.as_secs()))
                .collect();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(t: u64, received: u64, dht: Option<(u64, u64, u64)>) -> Sample {
        Sample {
            t,
            received,
            fetched: received / 2,
            dht: dht.map(|(queries_in, unsolicited, routing_nodes)| DhtSample {
                queries_in,
                unsolicited,
                routing_nodes,
            }),
        }
    }

    #[test]
    fn the_gate_passes_every_class_but_external() {
        for (class, allowed) in [
            (Consent::None, true),
            (Consent::Restricted, true),
            (Consent::Overlay, true),
            // The Legal Notice says it can't be turned on yet.
            (Consent::External, false),
            (Consent::Account, true),
        ] {
            assert_eq!(consent_text_approved(class), allowed, "{class:?}");
        }
        // Every class the gate passes that shows a dialog asks for the
        // password each time, and either stores credentials or has an
        // acknowledgement of a versioned text.
        for class in ALL {
            if consent_text_approved(class) && class != Consent::None {
                assert!(consent::needs_password(class), "{class:?}");
                if consent::needs_credentials(class) {
                    continue;
                }
                assert!(consent::needs_ack(class), "{class:?}");
                assert!(consent::text_version(class) > 0, "{class:?}");
            }
        }
        // The message names no address and no version.
        assert!(!CONSENT_GATE_REASON.contains("://"));
        for reason in [CONSENT_GATE_REASON, NO_ADDRESS_REASON, NOT_SHOWN_REASON] {
            assert!(!reason.ends_with('.'), "the API adds the stop");
        }
    }

    const ALL: [Consent; 5] = [
        Consent::None,
        Consent::External,
        Consent::Account,
        Consent::Restricted,
        Consent::Overlay,
    ];

    fn matrix_manifest(consent: Consent) -> lodestar_sources::Manifest {
        use lodestar_sources::{Endpoint, Kind, Network, Risk};
        lodestar_sources::Manifest {
            id: "probe",
            name: "Probe",
            version: "1",
            kinds: &[Kind::Discovery],
            networks: &[Network::Bt],
            endpoints: &[Endpoint {
                protocol: "https",
                host: "a.example",
            }],
            risk: Risk::High,
            consent,
            default_priority: Priority::Normal,
            enabled_by_default: false,
            always_adult: false,
            finds_private: false,
        }
    }

    /// What's recorded or sent as an acknowledgement in the matrix.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Acked {
        Nothing,
        /// Accepted, of exactly the current text version and addresses.
        Current,
        /// Accepted, of the text version before this one.
        Stale,
        /// Of the current version, but declined.
        Declined,
        /// Of the current version, but naming another class.
        OtherClass,
    }

    const ACKED: [Acked; 5] = [
        Acked::Nothing,
        Acked::Current,
        Acked::Stale,
        Acked::Declined,
        Acked::OtherClass,
    ];

    fn ack_of(m: &lodestar_sources::Manifest, a: Acked) -> Option<Ack> {
        let now = Ack::of(m);
        let tv = consent::text_version(m.consent);
        Some(match a {
            Acked::Nothing => return None,
            Acked::Current => now,
            Acked::Stale => Ack {
                version: now.version.replacen(
                    &format!("t{tv}"),
                    &format!("t{}", tv.wrapping_sub(1)),
                    1,
                ),
                ..now
            },
            Acked::Declined => Ack {
                accepted: false,
                ..now
            },
            Acked::OtherClass => Ack {
                class: if m.consent == Consent::Overlay {
                    Consent::Restricted
                } else {
                    Consent::Overlay
                },
                ..now
            },
        })
    }

    /// The enable decision over class × gate × stored acknowledgement ×
    /// sent acknowledgement × password × credentials (X-consent-gate-lift).
    /// The expected answer is written out independently below, and is
    /// "refused" unless one of its allow rules matches.
    #[test]
    fn the_enable_matrix_refuses_by_default() {
        const SPEC: &[consent::CredentialSpec] = &[consent::CredentialSpec {
            name: "api_key",
            label: "API key",
            kind: consent::CredentialKind::Secret,
            required: true,
        }];
        let creds: [&[&str]; 4] = [
            &[],
            &[consent::SOCKS5_USERNAME, consent::SOCKS5_PASSWORD],
            &["other"],
            &["api_key"],
        ];
        let mut allowed_count = 0;
        let mut cases = 0;
        for class in ALL {
            let m = matrix_manifest(class);
            for approved in [false, true] {
                for stored in ACKED {
                    for sent in ACKED {
                        for password in [false, true] {
                            for names in creds {
                                for (purge, no_address) in
                                    [(false, false), (true, false), (false, true), (true, true)]
                                {
                                    cases += 1;
                                    let stored_ack = ack_of(&m, stored);
                                    let sent_ack = ack_of(&m, sent);
                                    let change = SourceChange {
                                        enabled: Some(true),
                                        consent: sent_ack.as_ref().map(|a| a.class),
                                        // A declined record can't be sent:
                                        // the API takes an acceptance.
                                        consent_version: sent_ack
                                            .as_ref()
                                            .filter(|a| a.accepted)
                                            .map(|a| a.version.clone()),
                                        password_confirmed: password,
                                        ..SourceChange::default()
                                    };
                                    let names: Vec<String> =
                                        names.iter().map(|n| n.to_string()).collect();
                                    let got = enable_decision(
                                        approved,
                                        purge,
                                        no_address,
                                        &m,
                                        SPEC,
                                        stored_ack.as_ref(),
                                        Held {
                                            names: &names,
                                            dropped: &[],
                                        },
                                        &change,
                                    );
                                    // The oracle.
                                    let acked = matches!(stored, Acked::Current)
                                        || matches!(sent, Acked::Current);
                                    let allowed = approved
                                        && !purge
                                        && !no_address
                                        && match class {
                                            Consent::None => true,
                                            Consent::External => acked,
                                            Consent::Restricted | Consent::Overlay => {
                                                acked && password
                                            }
                                            Consent::Account => {
                                                names.iter().any(|n| n == "api_key") && password
                                            }
                                        };
                                    let case = format!(
                                        "{class:?} approved={approved} stored={stored:?} \
                                         sent={sent:?} password={password} \
                                         creds={names:?} purge={purge} \
                                         no_address={no_address}: {got:?}"
                                    );
                                    if allowed {
                                        allowed_count += 1;
                                        let record = got.as_ref().expect(&case).clone();
                                        // A new record is written only when
                                        // none stored covers it, and it's
                                        // exactly the current one.
                                        if matches!(stored, Acked::Current)
                                            || !consent::needs_ack(class)
                                        {
                                            assert_eq!(record, None, "{case}");
                                        } else {
                                            assert_eq!(
                                                record,
                                                Some(Ack::of(&m).encode()),
                                                "{case}"
                                            );
                                        }
                                    } else {
                                        assert!(got.is_err(), "{case}");
                                    }
                                    if !approved {
                                        assert!(
                                            matches!(&got, Err(SourceError::Invalid { field: "enabled", reason }) if reason == CONSENT_GATE_REASON),
                                            "{case}"
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(cases, 5 * 2 * 5 * 5 * 2 * 4 * 4);
        assert!(allowed_count > 0);
        // With this build's gate, External is never let through, whatever
        // is stored or sent.
        {
            let class = Consent::External;
            let m = matrix_manifest(class);
            for names in creds {
                let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
                let r = enable_decision(
                    consent_text_approved(class),
                    false,
                    false,
                    &m,
                    SPEC,
                    Some(&Ack::of(&m)),
                    Held {
                        names: &names,
                        dropped: &[],
                    },
                    &SourceChange {
                        enabled: Some(true),
                        consent: Some(class),
                        consent_version: Some(consent::version(&m)),
                        password_confirmed: true,
                        ..SourceChange::default()
                    },
                );
                assert!(
                    matches!(&r, Err(SourceError::Invalid { field: "enabled", reason }) if reason == CONSENT_GATE_REASON),
                    "{class:?} {names:?}: {r:?}"
                );
            }
        }
    }

    const NOTHING: Held<'static> = Held {
        names: &[],
        dropped: &[],
    };

    /// A credential the same change removes doesn't turn its source on,
    /// with the gate open.
    #[test]
    fn a_credential_the_change_removes_doesnt_count_for_the_enable() {
        let m = matrix_manifest(Consent::Account);
        let names = ["api_key".to_owned(), consent::SOCKS5_USERNAME.to_owned()];
        let change = SourceChange {
            enabled: Some(true),
            password_confirmed: true,
            ..SourceChange::default()
        };
        for (dropped, on) in [(&names[1..], true), (&names[..1], false)] {
            let held = Held {
                names: &names,
                dropped,
            };
            let r = enable_decision(true, false, false, &m, &[], None, held, &change);
            match on {
                true => assert!(matches!(r, Ok(None)), "{r:?}"),
                false => assert!(matches!(r, Err(SourceError::CredentialsRequired)), "{r:?}"),
            }
        }
    }

    /// A raised text version re-closes the gate for that class: a record
    /// of the version before it covers nothing, so the source asks for the
    /// new one, and accepting it opens the gate again.
    #[test]
    fn a_text_version_bump_closes_the_gate_until_the_new_one_is_accepted() {
        for class in [Consent::External, Consent::Restricted, Consent::Overlay] {
            let m = matrix_manifest(class);
            let old = ack_of(&m, Acked::Stale).unwrap();
            let bare = SourceChange {
                enabled: Some(true),
                password_confirmed: true,
                ..SourceChange::default()
            };
            let r = enable_decision(true, false, false, &m, &[], Some(&old), NOTHING, &bare);
            assert!(
                matches!(&r, Err(SourceError::ConsentRequired { class: c, version }) if *c == class && *version == consent::version(&m)),
                "{class:?}: {r:?}"
            );
            // Sending the old version doesn't do either.
            let r = enable_decision(
                true,
                false,
                false,
                &m,
                &[],
                Some(&old),
                NOTHING,
                &SourceChange {
                    consent: Some(class),
                    consent_version: Some(old.version.clone()),
                    ..bare.clone()
                },
            );
            assert!(
                matches!(r, Err(SourceError::ConsentRequired { .. })),
                "{class:?}"
            );
            let r = enable_decision(
                true,
                false,
                false,
                &m,
                &[],
                Some(&old),
                NOTHING,
                &SourceChange {
                    consent: Some(class),
                    consent_version: Some(consent::version(&m)),
                    ..bare
                },
            );
            assert_eq!(r.unwrap(), Some(Ack::of(&m).encode()), "{class:?}");
        }
    }

    #[test]
    fn a_start_names_why_it_switches_a_source_off() {
        // The class check comes first: an unapproved class is logged as
        // that, whatever else it lacks.
        for need in [
            None,
            Some(Need::Credentials),
            Some(Need::Endpoints),
            Some(Need::Consent),
        ] {
            assert_eq!(off_reason(false, need), Some("consent_text_unapproved"));
        }
        for need in [Need::Credentials, Need::Endpoints, Need::Consent] {
            assert_eq!(off_reason(true, Some(need)), Some("consent_lapsed"));
        }
        assert_eq!(off_reason(true, None), None, "it stays on");
        assert_eq!(REASON_TEXT_UNAPPROVED, "consent_text_unapproved");
        assert_eq!(REASON_LAPSED, "consent_lapsed");
    }

    #[test]
    fn rates_need_a_minute_and_use_the_last_five() {
        let mut ring = Samples::default();
        assert_eq!(ring.per_hour(|x| x.received), None, "nothing sampled");
        ring.push(s(0, 0, None));
        ring.push(s(50, 100, None));
        assert_eq!(ring.per_hour(|x| x.received), None, "under a minute");
        ring.push(s(60, 120, None));
        assert_eq!(ring.per_hour(|x| x.received), Some(7200.0));
        // Nothing new is a real zero, not a gap (a pause is: `rates`).
        let mut idle = Samples::default();
        idle.push(s(0, 5, None));
        idle.push(s(90, 5, None));
        assert_eq!(idle.per_hour(|x| x.received), Some(0.0));
        // Only the last 300 s count.
        for t in (70..=1000).step_by(10) {
            ring.push(s(t, 120 + (t - 60), None));
        }
        assert_eq!(ring.per_hour(|x| x.received), Some(3600.0));
        assert_eq!(ring.per_hour(|x| x.fetched), Some(1800.0));
        assert!(ring.ring.len() <= KEEP, "the ring is bounded");

        // After a resume the window starts there: no rate for a minute,
        // then one that the paused stretch doesn't drag down.
        let mut r = Samples::default();
        for t in (0..=300).step_by(10) {
            r.push(s(t, 100, None));
        }
        r.rates_from = 300;
        assert_eq!(r.per_hour(|x| x.received), None);
        for t in (310..=360).step_by(10) {
            r.push(s(t, 100 + (t - 300), None));
        }
        assert_eq!(r.per_hour(|x| x.received), Some(3600.0));
    }

    #[test]
    fn reachability_waits_for_the_window_then_decides() {
        let mut r = Samples::default();
        assert_eq!(r.reachability(false).reason, ReachReason::DhtOff);
        r.push(s(0, 0, Some((0, 0, 0))));
        assert_eq!(r.reachability(true).reason, ReachReason::Bootstrapping);
        r.push(s(10, 0, Some((3, 0, 8))));
        // Evidence before the window ends is shown, the verdict isn't.
        r.push(s(60, 0, Some((10, 2, 30))));
        let early = r.reachability(true);
        assert_eq!(
            (early.reachable, early.reason),
            (None, ReachReason::Measuring)
        );
        assert_eq!((early.inbound, early.unsolicited), (Some(7), Some(2)));
        r.push(s(130, 0, Some((20, 2, 30))));
        // Two networks aren't enough...
        r.unsolicited_at = vec![40, 60];
        let few = r.reachability(true);
        assert_eq!(
            (few.reachable, few.reason, few.sources),
            (Some(false), ReachReason::FewUnsolicitedSources, Some(2))
        );
        // ...and one from before the window doesn't count.
        r.unsolicited_at.push(5);
        assert_eq!(r.reachability(true).sources, Some(2));
        r.unsolicited_at.push(120);
        let open = r.reachability(true);
        assert_eq!(open.reachable, Some(true));
        assert_eq!(open.reason, ReachReason::UnsolicitedQueries);
        assert_eq!(open.measured_secs, 120);

        // Queries only from nodes we asked: closed.
        let mut c = Samples::default();
        c.push(s(0, 0, Some((0, 0, 5))));
        c.push(s(200, 0, Some((400, 0, 50))));
        let closed = c.reachability(true);
        assert_eq!(closed.reachable, Some(false));
        assert_eq!(closed.reason, ReachReason::NoUnsolicitedQueries);
        assert_eq!(closed.inbound, Some(400));

        // Old evidence ages out of the window.
        let mut a = Samples::default();
        a.push(s(0, 0, Some((0, 0, 5))));
        a.push(s(10, 0, Some((1, 1, 5))));
        a.unsolicited_at = vec![10, 10, 10];
        assert_eq!(a.reachability(true).reason, ReachReason::Measuring);
        for t in (20..=700).step_by(10) {
            a.push(s(t, 0, Some((1, 1, 5))));
        }
        assert_eq!(a.reachability(true).reachable, Some(false));

        // Restarting the check keeps the samples the rates read.
        let mut k = Samples::default();
        for t in (0..=120).step_by(10) {
            k.push(s(t, t * 10, Some((t, 0, 5))));
        }
        let before = k.per_hour(|x| x.received);
        k.window_from = 120;
        k.bootstrapped_at = None;
        k.push(s(130, 1300, Some((130, 0, 5))));
        assert!(before.is_some() && k.per_hour(|x| x.received).is_some());
        assert_eq!(k.reachability(true).reason, ReachReason::Measuring);
    }

    #[test]
    fn consent_and_names() {
        for p in [
            Priority::Low,
            Priority::Normal,
            Priority::High,
            Priority::Max,
        ] {
            assert_eq!(parse_priority(priority_name(p)), Some(p));
        }
        assert_eq!(parse_priority("urgent"), None);
        assert_eq!(
            serde_json_str("\"high\"").and_then(parse_priority),
            Some(Priority::High)
        );
        assert_eq!(serde_json_str("high"), None);
        assert_eq!(intensity_name(Intensity::Aggressive), "aggressive");
    }

    #[test]
    fn egress_settings_round_trip_and_refuse_junk() {
        let socks = |host: &str, dns| {
            EgressSetting::Socks5(ProxySpec {
                host: host.into(),
                port: 1080,
                dns,
            })
        };
        for e in [
            EgressSetting::Direct,
            socks("10.8.0.1", None),
            socks("fd00::1", Some(SocksDns::Proxy)),
            socks("gluetun", Some(SocksDns::Local)),
            // Mapped forms of usable addresses stay usable.
            socks("::ffff:127.0.0.1", None),
            socks("::ffff:192.168.1.10", None),
        ] {
            assert_eq!(EgressSetting::decode(&e.encode()), Some(e));
        }
        for bad in [
            "",
            "vpn",
            "direct extra",
            "socks5 h 0 auto",
            "socks5 h 1080",
            "socks5 h 1080 auto x",
            "socks5 h 1080 dns",
            "socks5 a/b 1080 auto",
            "socks5 u@h 1080 auto",
            "socks5 -h 1080 auto",
            "socks5 127.1 1080 auto",
            "socks5 0x7f000001 1080 auto",
            "socks5 0.0.0.0 1080 auto",
            "socks5 :: 1080 auto",
            "socks5 239.1.1.1 1080 auto",
            "socks5 ::ffff:0.0.0.0 1080 auto",
            "socks5 ::ffff:224.0.0.1 1080 auto",
            "interface wg0",
        ] {
            assert_eq!(EgressSetting::decode(bad), None, "{bad}");
        }
    }

    #[test]
    fn schedules_round_trip_within_bounds() {
        let w = vec![Window::new(60, 420), Window::new(1410, 15)];
        assert_eq!(decode_schedule(&encode_schedule(&w)), Some(w));
        assert_eq!(decode_schedule(""), Some(Vec::new()));
        assert_eq!(decode_schedule("60-1440"), None);
        assert_eq!(decode_schedule("60"), None);
        assert_eq!(decode_schedule(&["1-2"; MAX_WINDOWS + 1].join(",")), None);
    }

    #[test]
    fn settings_changes_check_agents_and_proxies() {
        let strict = lodestar_sources::Policy::STRICT;
        let wide = lodestar_sources::Policy {
            max_agents: 4,
            ..strict
        };
        let agents = |n| SourceChange {
            agents: Some(n),
            ..SourceChange::default()
        };
        assert!(settings_changes(&agents(1), &strict).is_ok());
        for (n, p) in [(2, &strict), (0, &wide), (5, &wide)] {
            assert!(
                matches!(
                    settings_changes(&agents(n), p),
                    Err(SourceError::Invalid {
                        field: "agents",
                        ..
                    })
                ),
                "{n}"
            );
        }
        assert_eq!(
            settings_changes(&agents(4), &wide).unwrap(),
            [(SourceSetting::Agents, "4".to_string())]
        );
        let bad = SourceChange {
            egress: Some(EgressSetting::Socks5(ProxySpec {
                host: "a b".into(),
                port: 1,
                dns: None,
            })),
            ..SourceChange::default()
        };
        assert!(matches!(
            settings_changes(&bad, &strict),
            Err(SourceError::Invalid {
                field: "egress.proxy",
                ..
            })
        ));
    }

    #[test]
    fn egress_warnings_follow_what_is_saved() {
        use SocksDns::{Local, Proxy};
        let socks = |host: &str, dns| {
            Ok(EgressSetting::Socks5(ProxySpec {
                host: host.into(),
                port: 1080,
                dns,
            }))
        };
        let direct: SavedEgress = Ok(EgressSetting::Direct);
        assert_eq!(
            egress_warnings(&direct, None, true, Proxy),
            [WARN_PROXY_ENV]
        );
        assert!(egress_warnings(&direct, None, false, Proxy).is_empty());
        // Unreadable: refused, never direct, so no proxy-variable warning.
        assert_eq!(
            egress_warnings(&Err(Unreadable), None, true, Proxy),
            [WARN_SETTING_UNREADABLE]
        );
        // A LAN literal: the trade is named whenever the proxy resolves
        // names, chosen or by `auto`; not when Lodestar does.
        for env in [true, false] {
            for (dns, auto, warned) in [
                (Some(Proxy), Local, true),
                (None, Proxy, true),
                (None, Local, false),
                (Some(Local), Proxy, false),
            ] {
                let got = egress_warnings(&socks("192.168.1.5", dns), None, env, auto);
                assert_eq!(got == [WARN_LAN_PROXY_DNS], warned, "{dns:?} {auto:?}");
                assert_eq!(got.is_empty(), !warned);
            }
        }
        // A public proxy, or a name not yet resolved: nothing to say.
        assert!(egress_warnings(&socks("198.51.100.7", None), None, false, Proxy).is_empty());
        let named = socks("gluetun", None);
        assert!(egress_warnings(&named, None, false, Proxy).is_empty());
        // Running on the saved setting: judged by where the name resolved.
        let live = |setting: SavedEgress| crate::EgressLive {
            status: lodestar_sources::EgressStatus {
                plugin: "p".into(),
                route: lodestar_sources::RouteKind::Socks5,
                state: lodestar_sources::RouteState::Up,
                counters: Default::default(),
                notice: None,
            },
            route: Some(lodestar_sources::Egress::Socks5 {
                proxy: "172.18.0.5:1080".parse().unwrap(),
                dns: Proxy,
            }),
            setting,
        };
        assert_eq!(
            egress_warnings(&named, Some(&live(named.clone())), false, Proxy),
            [WARN_LAN_PROXY_DNS]
        );
        // The user changed it since the start: the saved setting wins, so
        // the warning goes away at once, not at the next restart.
        let fixed = socks("gluetun", Some(Local));
        assert!(egress_warnings(&fixed, Some(&live(named.clone())), false, Proxy).is_empty());
        assert!(egress_warnings(&direct, Some(&live(named)), false, Proxy).is_empty());
    }
}
