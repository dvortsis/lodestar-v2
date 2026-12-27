//! Per-plugin egress and the kill switch (§18.4, §18.7, §5): the one
//! factory every source plugin's HTTP client comes from.
//!
//! - **Routes.** A plugin's traffic goes direct, from a chosen local
//!   address, through a named network interface, or through a SOCKS5
//!   proxy ([`Egress`]). The client is built for that route alone, so
//!   there is nothing to fall back to.
//! - **Kill switch.** For any route but direct, every request first checks
//!   the route is up (the address is assigned, the interface exists and is
//!   up, the proxy accepts connections) and is refused when it isn't. A
//!   request in flight when the route goes down is abandoned. The state is
//!   observable per plugin ([`PluginEgress::status`]) with counters
//!   ([`EgressCounters`]). It's always on for a non-direct route: choosing
//!   a route is the opt-in (§18.4's "optional kill-switch").
//! - **Endpoint policy (§12).** Every request is checked against the SSRF
//!   guard's [`NetPolicy`] after DNS resolution, and against the plugin's
//!   host list when it has one ([`Endpoints`]). [`Fetch`] never follows
//!   redirects (SRC-0), so each hop is a new request, checked again;
//!   [`send_following`] bounds the hops.
//! - **Streamed bodies** ([`Fetch::fetch_stream`], SRC-12b) take the same
//!   checks, and the kill switch's in-flight abort goes on covering the
//!   body after the headers. Their timeout and byte cap are the plugin's,
//!   held to `net`'s own ceiling.
//! - **WebSocket** sessions ([`WsConnect`], NOS-2b) take the same route,
//!   endpoint policy, source state and kill switch: the connection is
//!   NOS-2a's routed TCP connect, and an open session stays under the
//!   switch ([`crate::ws`]).
//! - **Credentials** for a SOCKS5 proxy come from [`EgressCredentials`]
//!   (the per-source credential store, SRC-4) and never appear in a log,
//!   an error or a `Debug` string.
//!
//! The host spawns [`PluginEgress::monitor`] per plugin so a route that
//! goes down mid-request is noticed while the request is in flight;
//! without it the check before each request still refuses new ones.

use std::borrow::Cow;
use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

pub use lodestar_integrations::net::SocksDns;
use lodestar_integrations::net::{
    self, AddrClass, Exchange, GuardedClient, KillSwitch, ListenerRefusal, NetError, NetPolicy,
    Resolve, Route, Socks5Route, SocksAuth, SystemResolver, TcpRouteError,
};
use lodestar_network_policy::host_model::{HostModel, IpInterface};
use lodestar_network_policy::iface::{self, Down, Interface, Link};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::http::{
    BodyStream, Client, Fetch, HttpError, MAX_BODY, Method, Request, Response, StreamLimits,
    StreamResponse, host_key,
};
use crate::manifest::Endpoint;
use crate::plugin::BoxFuture;
use crate::ws::{self, Roots, RouteWatch, WsConnect, WsError, WsLimits, WsStream, WsTarget};

/// How a plugin's traffic leaves the machine.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Egress {
    #[default]
    Direct,
    /// From this local address (a VPN interface's address). On Windows that
    /// pins the interface; on Linux prefer [`Egress::Interface`].
    BindAddress(IpAddr),
    /// Through this network interface (Linux only; elsewhere the plugin's
    /// egress stays down with [`DownReason::Unsupported`]).
    Interface(String),
    /// Through a SOCKS5 proxy at a literal address. Its credentials, if
    /// any, come from [`EgressCredentials`].
    Socks5 { proxy: SocketAddr, dns: SocksDns },
}

impl Egress {
    pub fn kind(&self) -> RouteKind {
        match self {
            Egress::Direct => RouteKind::Direct,
            Egress::BindAddress(_) => RouteKind::BindAddress,
            Egress::Interface(_) => RouteKind::Interface,
            Egress::Socks5 { .. } => RouteKind::Socks5,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteKind {
    Direct,
    BindAddress,
    Interface,
    Socks5,
}

/// A SOCKS5 proxy as the user named it: a host (a DNS name, or an IP
/// literal without brackets) and a port, and who resolves names (`None`:
/// [`default_dns`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxySpec {
    pub host: String,
    pub port: u16,
    pub dns: Option<SocksDns>,
}

/// Whether `ip` is on the user's own network: a private or loopback
/// address (link-local too). A proxy there is the user's own
/// infrastructure.
pub fn on_lan(ip: IpAddr) -> bool {
    matches!(
        net::classify(ip),
        AddrClass::Private | AddrClass::Loopback | AddrClass::LinkLocal
    )
}

/// Whether a proxy can be at `ip`: not the unspecified address (which
/// connects to this machine), multicast or broadcast. An IPv4-mapped IPv6
/// address (`::ffff:0.0.0.0`) is judged as the IPv4 address it carries,
/// which is where a connection to it goes.
pub fn usable_proxy(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        IpAddr::V4(_) => ip,
    };
    !ip.is_unspecified() && !ip.is_multicast() && ip != IpAddr::V4(std::net::Ipv4Addr::BROADCAST)
}

/// Who resolves names when the user didn't say: Lodestar resolves each
/// name (`socks5`) for every plugin. The lookup leaves outside the
/// tunnel; choose `proxy` to keep it inside.
pub fn default_dns(_endpoints: &Endpoints) -> SocksDns {
    SocksDns::Local
}

/// Who resolves names on a SOCKS5 route for `endpoints`, given the user's
/// choice (`None`: [`default_dns`]). A plugin with a plain `http` origin
/// always resolves through the guard, whatever was chosen.
pub fn route_dns(chosen: Option<SocksDns>, endpoints: &Endpoints) -> SocksDns {
    if endpoints.has_plain_http() {
        return SocksDns::Local;
    }
    chosen.unwrap_or_else(|| default_dns(endpoints))
}

/// The per-source credential store's interface for egress (SRC-4 builds
/// the store). It's asked once, when the plugin's client is built.
pub trait EgressCredentials: Send + Sync {
    /// The SOCKS5 user name and password stored for `source`, or `None`
    /// when the proxy needs none.
    fn socks5<'a>(
        &'a self,
        source: &'a str,
    ) -> BoxFuture<'a, Result<Option<SocksAuth>, CredentialError>>;

    /// Whether `source`'s stored state is Enabled, read now. A client the
    /// factory built refuses every request while it isn't, or while this
    /// can't be read (X-tcache-recheck): defence in depth behind stopping
    /// the plugin when it's switched off.
    fn source_enabled<'a>(
        &'a self,
        source: &'a str,
    ) -> BoxFuture<'a, Result<bool, CredentialError>>;
}

/// The store couldn't produce a credential. Carries nothing secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CredentialError;

impl fmt::Display for CredentialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the stored credentials couldn't be read")
    }
}

impl std::error::Error for CredentialError {}

/// No stored credentials: every SOCKS5 proxy is used without
/// authentication.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoCredentials;

impl EgressCredentials for NoCredentials {
    fn socks5<'a>(
        &'a self,
        _: &'a str,
    ) -> BoxFuture<'a, Result<Option<SocksAuth>, CredentialError>> {
        Box::pin(async { Ok(None) })
    }

    /// No store of source states: every source counts as enabled. Only
    /// for tests and tools; the host's factory uses the store's
    /// (`consent::SourceCredentials`).
    fn source_enabled<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<bool, CredentialError>> {
        Box::pin(async { Ok(true) })
    }
}

/// Where a plugin may send requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    policy: NetPolicy,
    /// The origins the plugin may reach; `None` for any host.
    origins: Option<Vec<Origin>>,
    /// The hosts are the manifest's own ([`Endpoints::manifest`]), not ones
    /// the user entered.
    pinned: bool,
}

/// One entry of an [`Endpoints`] list: a scheme, a host ([`host_key`]) and
/// a port, the scheme's default when the URL names none. A request must
/// match all three, so another service on the same host (another port)
/// or the same host over the other scheme isn't reachable through it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Origin {
    scheme: &'static str,
    host: String,
    port: u16,
}

impl Origin {
    /// The origin of an `http`, `https` or `wss` URL; `None` for any
    /// other URL. A `wss` origin is keyed on the same host as `https`
    /// (port 443 by default), but only matches `wss`.
    fn of(url: &str) -> Option<Origin> {
        let parsed = url::Url::parse(url).ok()?;
        let scheme = match parsed.scheme() {
            "http" => "http",
            "https" => "https",
            "wss" => {
                let target = ws::parse_url(url).ok()?;
                return Some(Origin {
                    scheme: "wss",
                    host: host_key(target.https.as_str())?,
                    port: target.port,
                });
            }
            _ => return None,
        };
        Some(Origin {
            scheme,
            host: host_key(url)?,
            port: parsed.port_or_known_default()?,
        })
    }
}

impl Endpoints {
    /// A plugin's built-in public endpoints: public addresses only, and
    /// only the `http`/`https`/`wss` hosts its manifest declares (exactly,
    /// no subdomains), each over the scheme it's declared with, on that
    /// scheme's default port.
    pub fn manifest(endpoints: &[Endpoint]) -> Endpoints {
        let origins = endpoints
            .iter()
            .filter_map(|e| {
                let scheme = ["http", "https", "wss"]
                    .into_iter()
                    .find(|s| e.protocol.eq_ignore_ascii_case(s))?;
                Origin::of(&format!("{scheme}://{}/", e.host))
            })
            .collect();
        Endpoints {
            policy: NetPolicy::notification(false),
            origins: Some(origins),
            pinned: true,
        }
    }

    /// A URL the user entered (an indexer, a download client): the SSRF
    /// guard's policy for that kind of endpoint, any host.
    pub fn user_entered(policy: NetPolicy) -> Endpoints {
        Endpoints {
            policy,
            origins: None,
            pinned: false,
        }
    }

    /// Narrows these endpoints to the origins of the given URLs: each
    /// one's scheme, host and port (the scheme's default when it names
    /// none). A URL that isn't `http`, `https` or `wss` adds nothing.
    pub fn only_origins<S: AsRef<str>>(mut self, urls: &[S]) -> Endpoints {
        self.origins = Some(urls.iter().filter_map(|u| Origin::of(u.as_ref())).collect());
        self
    }

    /// Whether a request to `url` (or a WebSocket session, for a `wss`
    /// URL) passes these endpoints' DNS-free checks: the guard's URL rules
    /// and the origin list. What [`PluginEgress`] checks first; a resolved
    /// address can still be refused after.
    pub fn permits(&self, url: &str) -> bool {
        match url::Url::parse(url) {
            Ok(u) if u.scheme() == "wss" => self.check_ws(url).is_ok(),
            _ => self.check(url).is_ok(),
        }
    }

    pub fn policy(&self) -> NetPolicy {
        self.policy
    }

    /// The hosts are the manifest's own, not ones the user entered.
    pub fn pinned(&self) -> bool {
        self.pinned
    }

    /// Whether a plain `http` origin is reachable: one is listed, or any
    /// host is (no list).
    pub fn has_plain_http(&self) -> bool {
        self.origins
            .as_ref()
            .is_none_or(|o| o.iter().any(|o| o.scheme == "http"))
    }

    /// Checks a request's URL before anything is resolved or connected:
    /// the guard's DNS-free checks and the host list.
    fn check(&self, url: &str) -> Result<(), NetError> {
        let parsed = url::Url::parse(url).map_err(|_| NetError::InvalidUrl("it doesn't parse"))?;
        net::check_url(&parsed, self.policy)?;
        self.check_origin(url)
    }

    /// Checks a WebSocket URL before anything is resolved or connected:
    /// `wss://` only, then the guard's DNS-free checks on the same origin
    /// over `https`, and the host list (a `wss` entry). The target to
    /// connect to when it passes.
    fn check_ws(&self, url: &str) -> Result<WsTarget, NetError> {
        let target = ws::parse_url(url).map_err(NetError::InvalidUrl)?;
        net::check_url(&target.https, self.policy)?;
        self.check_origin(url)?;
        Ok(target)
    }

    fn check_origin(&self, url: &str) -> Result<(), NetError> {
        if let Some(origins) = &self.origins {
            let origin = Origin::of(url).ok_or(NetError::InvalidUrl("it has no host"))?;
            if !origins.contains(&origin) {
                return Err(NetError::InvalidUrl(
                    "the address isn't one of the plugin's endpoints",
                ));
            }
        }
        Ok(())
    }
}

/// Why a plugin's egress is down. Names no address, URL or credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownReason {
    /// This platform can't use the route (an interface by name off Linux).
    Unsupported,
    /// The interface name isn't a valid name.
    InvalidInterface,
    /// No interface has that name.
    InterfaceMissing,
    /// The interface exists but isn't up.
    InterfaceDown,
    /// The bind address isn't assigned to this machine.
    AddressUnavailable,
    /// The SOCKS5 proxy doesn't accept connections.
    ProxyUnreachable,
    /// The proxy's credentials couldn't be read.
    CredentialsUnavailable,
    /// The HTTP client couldn't be built.
    ClientUnavailable,
    /// A bind address off Windows, where it doesn't pin the interface.
    BindAddressUnsupported,
    /// The SOCKS5 proxy's name didn't resolve (to a usable address:
    /// [`usable_proxy`]) when the plugin started.
    ProxyUnresolved,
    /// The source's saved egress setting couldn't be read (a rollback, a
    /// newer route, a damaged row): it's refused rather than read as
    /// direct, which would leave the VPN.
    SettingUnreadable,
    /// Windows: a bind address's route is down while weak-host send or
    /// forwarding is on, or while those settings can't be read
    /// ([`bind_host_model`]). Its label is the [`HostModel`]'s own code,
    /// as for the crawl interface.
    HostModel(HostModel),
}

impl fmt::Display for DownReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            DownReason::Unsupported => net::INTERFACE_UNSUPPORTED,
            DownReason::InvalidInterface => "the interface name isn't valid",
            DownReason::InterfaceMissing => "the network interface doesn't exist",
            DownReason::InterfaceDown => "the network interface is down",
            DownReason::AddressUnavailable => "the bind address isn't assigned to this machine",
            DownReason::ProxyUnreachable => "the SOCKS5 proxy isn't reachable",
            DownReason::CredentialsUnavailable => "the proxy's credentials couldn't be read",
            DownReason::ClientUnavailable => "the HTTP client couldn't be built",
            DownReason::SettingUnreadable => {
                "the source's saved network setting couldn't be read; set its network route again"
            }
            DownReason::ProxyUnresolved => {
                "the SOCKS5 proxy's name didn't resolve to a usable address when the source started; restart Lodestar once it does"
            }
            DownReason::BindAddressUnsupported => {
                "a bind address keeps traffic on the VPN only on Windows; choose the interface by name"
            }
            DownReason::HostModel(HostModel::WeakHostSend | HostModel::Forwarding) => {
                "a Windows network setting (weak-host send or forwarding) could let source traffic leave outside the VPN"
            }
            DownReason::HostModel(HostModel::Unreadable) => {
                "Lodestar couldn't read Windows' network settings"
            }
        })
    }
}

/// The kill switch's view of a plugin's route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteState {
    /// Not checked yet.
    Unchecked,
    Up,
    /// Requests are refused.
    Down(DownReason),
}

/// Counters for one plugin's egress, monotonic since the client was built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EgressCounters {
    /// Requests that got an HTTP answer.
    pub answered: u64,
    /// Requests refused before sending because the route was down.
    pub kill_switch_refusals: u64,
    /// Requests abandoned in flight because the route went down.
    pub kill_switch_aborts: u64,
    /// Requests refused by the endpoint policy (SSRF guard or host list).
    pub policy_refusals: u64,
    /// Requests that failed in transport (connect, TLS, timeout, size).
    pub transport_failures: u64,
    /// Times the route went from up (or unchecked) to down.
    pub trips: u64,
}

/// A plugin's egress status, for the Sources API and `/metrics`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgressStatus {
    pub plugin: String,
    pub route: RouteKind,
    pub state: RouteState,
    pub counters: EgressCounters,
    /// What the user should know about this route's privacy, if anything.
    pub notice: Option<&'static str>,
}

/// The notice for routes whose DNS lookups don't take the route.
pub const DNS_OUTSIDE_ROUTE: &str = "DNS lookups use the system resolver, outside the chosen route";

fn notice(egress: &Egress) -> Option<&'static str> {
    match egress {
        Egress::Direct
        | Egress::Socks5 {
            dns: SocksDns::Proxy,
            ..
        } => None,
        Egress::BindAddress(_)
        | Egress::Interface(_)
        | Egress::Socks5 {
            dns: SocksDns::Local,
            ..
        } => Some(DNS_OUTSIDE_ROUTE),
    }
}

/// The longest request timeout a plugin gets.
pub const MAX_TIMEOUT: Duration = Duration::from_secs(120);
/// The shortest.
pub const MIN_TIMEOUT: Duration = Duration::from_secs(1);
/// The default, connect included (connecting is capped at 10 s within it).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a SOCKS5 probe waits for the proxy to accept.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a good SOCKS5 probe is trusted. Address and interface checks
/// are cheap and run before every request.
const SOCKS_PROBE_TTL: Duration = Duration::from_secs(10);
/// How many redirects [`send_following`] follows.
pub const MAX_REDIRECTS: usize = 5;
/// While the route is down, the first refusal before sending comes back
/// after this long, and each refusal in a row doubles it, up to
/// [`DOWN_DELAY_MAX`]. A refusal comes back sooner when the route comes
/// up. This paces a plugin's retry loop while the kill switch is down
/// (SRC-14b), which a host's back-off can't: the host isn't at fault.
pub const DOWN_DELAY_MIN: Duration = Duration::from_secs(1);
/// The longest a client waits for its source's stored state before each
/// request ([`EgressCredentials::source_enabled`]); no answer in time is
/// a refusal.
pub const STATE_WAIT: Duration = Duration::from_secs(2);
/// The longest a refusal waits before it comes back.
pub const DOWN_DELAY_MAX: Duration = Duration::from_secs(30);

/// How long the refusal that follows `streak` refusals in a row waits.
pub fn down_delay(streak: u32) -> Duration {
    DOWN_DELAY_MIN
        .saturating_mul(1u32 << streak.min(16))
        .min(DOWN_DELAY_MAX)
}

/// Builds every plugin's HTTP client.
#[derive(Clone)]
pub struct EgressFactory {
    resolver: Arc<dyn Resolve>,
    credentials: Arc<dyn EgressCredentials>,
    timeout: Duration,
    /// What WebSocket sessions' TLS trusts.
    roots: Roots,
    /// Where a bind address's probe reads Windows' IP interface table.
    host_model: HostModelRead,
    /// How an interface's probe reads its link.
    link_check: LinkCheck,
}

impl fmt::Debug for EgressFactory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EgressFactory")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl EgressFactory {
    pub fn new(credentials: Arc<dyn EgressCredentials>) -> EgressFactory {
        EgressFactory::with_resolver(credentials, Arc::new(SystemResolver))
    }

    /// A factory resolving names through `resolver` (tests script it).
    pub fn with_resolver(
        credentials: Arc<dyn EgressCredentials>,
        resolver: Arc<dyn Resolve>,
    ) -> EgressFactory {
        EgressFactory {
            resolver,
            credentials,
            timeout: DEFAULT_TIMEOUT,
            roots: Roots::Platform,
            host_model: read_host_model,
            link_check: iface::check,
        }
    }

    /// The certificates WebSocket sessions trust: by default chosen by
    /// the plugin's route ([`Roots::Platform`]); tests name their own CA.
    pub fn with_roots(mut self, roots: Roots) -> EgressFactory {
        self.roots = roots;
        self
    }

    /// Where a bind address's probe reads Windows' IP interface table:
    /// tests give it fixed rows.
    #[cfg(all(test, windows))]
    fn with_host_model(mut self, read: HostModelRead) -> EgressFactory {
        self.host_model = read;
        self
    }

    /// How an interface's probe reads its link: tests give a fixed one.
    #[cfg(all(test, target_os = "linux"))]
    fn with_link_check(mut self, check: LinkCheck) -> EgressFactory {
        self.link_check = check;
        self
    }

    /// The per-request timeout, clamped to [`MIN_TIMEOUT`]..=[`MAX_TIMEOUT`].
    pub fn with_timeout(mut self, timeout: Duration) -> EgressFactory {
        self.timeout = timeout.clamp(MIN_TIMEOUT, MAX_TIMEOUT);
        self
    }

    /// The client for `plugin`. It never fails: a route that can't be used
    /// gives a client whose kill switch is down for good, so the reason is
    /// visible in its status and every request is refused.
    pub async fn build(
        &self,
        plugin: impl Into<Cow<'static, str>>,
        egress: &Egress,
        endpoints: Endpoints,
    ) -> PluginEgress {
        let plugin = plugin.into();
        let routed;
        let egress = match egress {
            Egress::Socks5 { proxy, dns } => {
                routed = Egress::Socks5 {
                    proxy: *proxy,
                    dns: route_dns(Some(*dns), &endpoints),
                };
                &routed
            }
            other => other,
        };
        if !matches!(egress, Egress::Direct) {
            // A routed client's roots are read from the OS store once, on a
            // blocking thread rather than this one.
            lodestar_integrations::tls::load_roots().await;
        }
        let probe = match egress {
            Egress::Direct => Probe::Direct,
            Egress::BindAddress(ip) => Probe::Bind {
                ip: *ip,
                host_model: self.host_model,
            },
            Egress::Interface(name) => Probe::Interface {
                name: name.clone(),
                link_check: self.link_check,
            },
            Egress::Socks5 { proxy, .. } => Probe::Socks(*proxy),
        };
        let policy = endpoints.policy;
        let route = self.route(&plugin, egress).await;
        let client = route
            .as_ref()
            .map_err(|r| *r)
            .and_then(|route| self.client(route, policy));
        let mut built =
            PluginEgress::new(plugin, egress.kind(), client, Arc::new(probe), endpoints);
        built.notice = notice(egress);
        built.states = Some(Arc::clone(&self.credentials));
        if let (Ok(route), Ok(_)) = (route, &built.client) {
            built.tcp = Some(TcpEgress {
                resolver: Arc::clone(&self.resolver),
                route,
                roots: self.roots.clone(),
            });
        }
        built
    }

    /// The client for `plugin` through the SOCKS5 proxy `spec` names. A
    /// name is resolved once, now, through the factory's resolver (the
    /// first answer); when it doesn't resolve, the client is down for good
    /// with [`DownReason::ProxyUnresolved`]. Also returns the route it
    /// built, for the plugin's status.
    pub async fn build_socks5(
        &self,
        plugin: impl Into<Cow<'static, str>>,
        spec: &ProxySpec,
        endpoints: Endpoints,
    ) -> (PluginEgress, Option<Egress>) {
        let ip = match spec.host.parse::<IpAddr>() {
            Ok(ip) => Some(ip).filter(|ip| usable_proxy(*ip)),
            Err(_) => tokio::time::timeout(PROBE_TIMEOUT, self.resolver.resolve(&spec.host))
                .await
                .ok()
                .and_then(Result::ok)
                .and_then(|ips| ips.into_iter().find(|ip| usable_proxy(*ip))),
        };
        let Some(ip) = ip else {
            let down = self.unavailable(
                plugin,
                RouteKind::Socks5,
                DownReason::ProxyUnresolved,
                endpoints,
            );
            return (down, None);
        };
        let egress = Egress::Socks5 {
            proxy: SocketAddr::new(ip, spec.port),
            dns: route_dns(spec.dns, &endpoints),
        };
        (self.build(plugin, &egress, endpoints).await, Some(egress))
    }

    /// A client for `plugin` whose route couldn't even be described (a
    /// proxy name that didn't resolve): its kill switch is down for good
    /// with `reason`, so every request is refused.
    pub fn unavailable(
        &self,
        plugin: impl Into<Cow<'static, str>>,
        route: RouteKind,
        reason: DownReason,
        endpoints: Endpoints,
    ) -> PluginEgress {
        PluginEgress::new(
            plugin,
            route,
            Err(reason),
            Arc::new(Probe::Direct),
            endpoints,
        )
    }

    /// The route `egress` describes, with the proxy's credentials.
    async fn route(&self, plugin: &str, egress: &Egress) -> Result<Route, DownReason> {
        Ok(match egress {
            Egress::Direct => Route::Direct,
            // Off Windows (weak host model: Linux, macOS, BSD) the routing
            // table, not the bound address, picks the interface, so a downed
            // VPN interface that keeps its address would leak.
            Egress::BindAddress(_) if cfg!(not(windows)) => {
                return Err(DownReason::BindAddressUnsupported);
            }
            Egress::BindAddress(ip) => Route::BindAddress(*ip),
            Egress::Interface(name) => Route::Interface(name.clone()),
            Egress::Socks5 { proxy, dns } => {
                let auth = self
                    .credentials
                    .socks5(plugin)
                    .await
                    .map_err(|_| DownReason::CredentialsUnavailable)?;
                Route::Socks5(Socks5Route {
                    proxy: *proxy,
                    dns: *dns,
                    auth,
                })
            }
        })
    }

    fn client(&self, route: &Route, policy: NetPolicy) -> Result<GuardedClient, DownReason> {
        GuardedClient::with_route(policy, self.timeout, Arc::clone(&self.resolver), route)
            .map_err(route_down)
    }
}

/// Why a route can't be used, as the kill switch reports it.
fn route_down(e: net::RouteError) -> DownReason {
    match e {
        net::RouteError::Unsupported(_) => DownReason::Unsupported,
        net::RouteError::InvalidInterface => DownReason::InvalidInterface,
        net::RouteError::InvalidCredentials => DownReason::CredentialsUnavailable,
        net::RouteError::Build => DownReason::ClientUnavailable,
    }
}

/// What a plugin's WebSocket sessions connect with: the route its HTTP
/// client was built for, and the factory's resolver and roots.
struct TcpEgress {
    resolver: Arc<dyn Resolve>,
    route: Route,
    roots: Roots,
}

/// How the kill switch checks a route.
trait RouteProbe: Send + Sync {
    fn probe(&self) -> BoxFuture<'_, Result<(), DownReason>>;
    /// How long a good answer is trusted before the next request probes
    /// again. `None`: never re-probed (direct).
    fn ttl(&self) -> Option<Duration>;
}

/// Reads Windows' IP interface table, both families.
type HostModelRead = fn() -> io::Result<Vec<IpInterface>>;

/// Windows' IP interface table
/// ([`lodestar_network_policy::host_model::read`]). Off Windows a bind
/// address is refused before any probe ([`DownReason::BindAddressUnsupported`]),
/// so nothing reads it there.
#[cfg(windows)]
fn read_host_model() -> io::Result<Vec<IpInterface>> {
    lodestar_network_policy::host_model::read()
}

#[cfg(not(windows))]
fn read_host_model() -> io::Result<Vec<IpInterface>> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Whether Windows' host model, as `rows` give it, keeps a socket bound
/// to `ip` on that address's interface: down while a connected interface
/// of `ip`'s family has weak-host send or forwarding on, or while the
/// table couldn't be read. The same rule as the crawl interface's
/// ([`lodestar_network_policy::host_model::judge`]).
#[cfg(any(windows, test))]
fn bind_host_model(ip: IpAddr, rows: &io::Result<Vec<IpInterface>>) -> Result<(), DownReason> {
    let link = lodestar_network_policy::iface::Link {
        index: None,
        addrs: vec![ip],
    };
    lodestar_network_policy::host_model::judge(&link, rows).map_err(DownReason::HostModel)
}

enum Probe {
    Direct,
    /// A bind address, and where its probe reads the host model.
    Bind {
        ip: IpAddr,
        host_model: HostModelRead,
    },
    /// An interface, and how its probe reads the link.
    Interface {
        name: String,
        link_check: LinkCheck,
    },
    Socks(SocketAddr),
}

impl RouteProbe for Probe {
    fn probe(&self) -> BoxFuture<'_, Result<(), DownReason>> {
        Box::pin(async move {
            match self {
                Probe::Direct => Ok(()),
                Probe::Bind { ip, host_model } => {
                    // Binding succeeds only for an address assigned here.
                    std::net::UdpSocket::bind(SocketAddr::new(*ip, 0))
                        .map(drop)
                        .map_err(|_| DownReason::AddressUnavailable)?;
                    // Windows: down unless the host model allows the
                    // route ([`bind_host_model`]).
                    #[cfg(windows)]
                    bind_host_model(*ip, &host_model())?;
                    #[cfg(not(windows))]
                    let _ = host_model;
                    Ok(())
                }
                Probe::Interface { name, link_check } => interface_up(name, *link_check),
                Probe::Socks(proxy) => {
                    match tokio::time::timeout(PROBE_TIMEOUT, tokio::net::TcpStream::connect(proxy))
                        .await
                    {
                        Ok(Ok(_)) => Ok(()),
                        _ => Err(DownReason::ProxyUnreachable),
                    }
                }
            }
        })
    }

    fn ttl(&self) -> Option<Duration> {
        match self {
            Probe::Direct => None,
            Probe::Socks(_) => Some(SOCKS_PROBE_TTL),
            Probe::Bind { .. } | Probe::Interface { .. } => Some(Duration::ZERO),
        }
    }
}

/// Reads an interface's link at call time: [`iface::check`] (tests give a fixed
/// link).
type LinkCheck = fn(&Interface) -> Result<Link, Down>;

/// Whether the interface is usable, by the crawl interface's own check
/// ([`iface::check`]): it exists, its link is up (`IFF_UP`, an
/// operational state that isn't down, a carrier where the kernel reports
/// one), and it has a usable address. An interface with no usable
/// address reads down, as the crawl's interface does. A WireGuard tunnel
/// with no live peer still reads up: the kernel can't tell. The name is
/// checked first, so it's one path segment.
#[cfg(target_os = "linux")]
fn interface_up(name: &str, link_check: LinkCheck) -> Result<(), DownReason> {
    net::check_interface_name(name).map_err(|_| DownReason::InvalidInterface)?;
    let iface = Interface::parse(name).map_err(|_| DownReason::InvalidInterface)?;
    link_check(&iface).map(drop).map_err(|why| match why {
        Down::Missing => DownReason::InterfaceMissing,
        Down::Unsupported => DownReason::Unsupported,
        Down::Down | Down::NoAddress | Down::BindFailed | Down::HostModel(_) => {
            DownReason::InterfaceDown
        }
    })
}

#[cfg(not(target_os = "linux"))]
fn interface_up(_: &str, _: LinkCheck) -> Result<(), DownReason> {
    Err(DownReason::Unsupported)
}

#[derive(Debug, Default)]
struct Counters {
    answered: AtomicU64,
    kill_switch_refusals: AtomicU64,
    kill_switch_aborts: AtomicU64,
    policy_refusals: AtomicU64,
    transport_failures: AtomicU64,
    trips: AtomicU64,
}

impl Counters {
    fn bump(c: &AtomicU64) {
        c.fetch_add(1, Ordering::Relaxed);
    }

    fn snapshot(&self) -> EgressCounters {
        let l = |c: &AtomicU64| c.load(Ordering::Relaxed);
        EgressCounters {
            answered: l(&self.answered),
            kill_switch_refusals: l(&self.kill_switch_refusals),
            kill_switch_aborts: l(&self.kill_switch_aborts),
            policy_refusals: l(&self.policy_refusals),
            transport_failures: l(&self.transport_failures),
            trips: l(&self.trips),
        }
    }
}

/// One plugin's HTTP client: its route, kill switch and endpoint policy.
/// It's the plugin's [`Fetch`]; put it in the plugin's
/// [`Kit`](crate::Kit).
pub struct PluginEgress {
    /// The plugin's id, or a companion's name made at run time.
    plugin: Cow<'static, str>,
    route: RouteKind,
    client: Result<GuardedClient, DownReason>,
    probe: Arc<dyn RouteProbe>,
    endpoints: Endpoints,
    state: watch::Sender<RouteState>,
    /// When the route last probed good.
    probed_up: Mutex<Option<Instant>>,
    probing: tokio::sync::Mutex<()>,
    notice: Option<&'static str>,
    /// Shared with the bodies of streamed answers still being read.
    counters: Arc<Counters>,
    /// Refusals before sending since the route last let a request
    /// through, for [`down_delay`].
    down_streak: AtomicU32,
    /// Refusals by the loopback gate since a request was last answered,
    /// for [`down_delay`].
    not_ready_streak: AtomicU32,
    /// Why the listener at the plugin's address was last refused, since a
    /// request was last answered: each start of it is logged once.
    listener_refused: Mutex<Option<ListenerRefusal>>,
    /// Where the source's stored state is read before each request
    /// ([`EgressCredentials::source_enabled`]); set by the factory.
    states: Option<Arc<dyn EgressCredentials>>,
    /// What WebSocket sessions connect with; set by the factory when the
    /// route could be built. Without it every session is refused.
    tcp: Option<TcpEgress>,
    /// The WebSocket TLS connector, kept once built.
    tls: OnceLock<tokio_rustls::TlsConnector>,
}

impl fmt::Debug for PluginEgress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PluginEgress")
            .field("plugin", &self.plugin)
            .field("route", &self.route)
            .field("state", &*self.state.borrow())
            .finish_non_exhaustive()
    }
}

impl PluginEgress {
    fn new(
        plugin: impl Into<Cow<'static, str>>,
        route: RouteKind,
        client: Result<GuardedClient, DownReason>,
        probe: Arc<dyn RouteProbe>,
        endpoints: Endpoints,
    ) -> PluginEgress {
        let egress = PluginEgress {
            plugin: plugin.into(),
            route,
            client,
            probe,
            endpoints,
            state: watch::Sender::new(RouteState::Unchecked),
            probed_up: Mutex::new(None),
            probing: tokio::sync::Mutex::new(()),
            notice: None,
            counters: Arc::default(),
            down_streak: Default::default(),
            not_ready_streak: Default::default(),
            listener_refused: Mutex::default(),
            states: None,
            tcp: None,
            tls: OnceLock::new(),
        };
        match egress.client {
            Err(reason) => egress.publish(RouteState::Down(reason)),
            // A direct route has nothing to check.
            Ok(_) if egress.probe.ttl().is_none() => egress.publish(RouteState::Up),
            Ok(_) => {}
        }
        egress
    }

    pub fn status(&self) -> EgressStatus {
        EgressStatus {
            plugin: self.plugin.to_string(),
            route: self.route,
            state: *self.state.borrow(),
            counters: self.counters.snapshot(),
            notice: self.notice,
        }
    }

    /// Live kill-switch state.
    pub fn watch(&self) -> watch::Receiver<RouteState> {
        self.state.subscribe()
    }

    fn publish(&self, next: RouteState) {
        self.state.send_if_modified(|cur| {
            if *cur == next {
                return false;
            }
            if matches!(next, RouteState::Down(_)) && !matches!(*cur, RouteState::Down(_)) {
                Counters::bump(&self.counters.trips);
            }
            *cur = next;
            true
        });
    }

    /// Probes the route now and publishes the result.
    pub async fn check_now(&self) -> RouteState {
        // One probe at a time, so a slow good answer can't overwrite a
        // newer bad one.
        let _probing = self.probing.lock().await;
        let next = match self.client {
            Err(reason) => RouteState::Down(reason),
            Ok(_) => match self.probe.probe().await {
                Ok(()) => RouteState::Up,
                Err(reason) => RouteState::Down(reason),
            },
        };
        *self.probed_up.lock().unwrap_or_else(|e| e.into_inner()) =
            (next == RouteState::Up).then(Instant::now);
        self.publish(next);
        next
    }

    /// Probes the route every `every` until dropped, so a route that goes
    /// down abandons the requests in flight. The host spawns one per
    /// plugin with a non-direct route.
    pub async fn monitor(&self, every: Duration) {
        let mut tick = tokio::time::interval(every.max(Duration::from_millis(10)));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            self.check_now().await;
        }
    }

    /// The client, when the route is up: a fresh probe unless the last
    /// good one is recent enough.
    async fn gate(&self) -> Result<&GuardedClient, DownReason> {
        let client = self.client.as_ref().map_err(|r| *r)?;
        let Some(ttl) = self.probe.ttl() else {
            return Ok(client);
        };
        let fresh = self
            .probed_up
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|at| at.elapsed() < ttl);
        let state = if fresh && *self.state.borrow() == RouteState::Up {
            RouteState::Up
        } else {
            self.check_now().await
        };
        match state {
            RouteState::Up => Ok(client),
            RouteState::Down(reason) => Err(reason),
            RouteState::Unchecked => Err(DownReason::ClientUnavailable),
        }
    }

    /// The endpoint policy and the kill switch, before anything is sent:
    /// the client to send with, or the refusal (paced while the route is
    /// down). `pace_by` ends the pacing early: a streamed request's
    /// refusal comes back within its plugin's timeout, as the kill
    /// switch's answer, before the kit's own deadline would fire.
    async fn admit(
        &self,
        req: &Request,
        pace_by: Option<Instant>,
    ) -> Result<&GuardedClient, HttpError> {
        if let Err(e) = self.endpoints.check(&req.url) {
            Counters::bump(&self.counters.policy_refusals);
            return Err(refused(&e));
        }
        self.admit_route(pace_by).await
    }

    /// The kill switch and the source's state, once the endpoint policy
    /// let a request (or a WebSocket session) through.
    async fn admit_route(&self, pace_by: Option<Instant>) -> Result<&GuardedClient, HttpError> {
        match self.gate().await {
            Ok(c) => {
                self.down_streak.store(0, Ordering::Relaxed);
                self.source_on(pace_by).await?;
                Ok(c)
            }
            Err(reason) => {
                Counters::bump(&self.counters.kill_switch_refusals);
                // Paced, so a plugin that retries at once can't spin
                // while the route is down; cut short when it comes up.
                // Shutdown relies on the plugin dropping this future (its
                // `select!` on the shutdown signal): one that doesn't waits
                // up to `DOWN_DELAY_MAX` (30 s) here and is aborted at the
                // plugin stop timeout (15 s) instead.
                // Saturating, and a lost update between concurrent
                // refusals only shortens one wait.
                let streak = self.down_streak.load(Ordering::Relaxed);
                self.down_streak
                    .store(streak.saturating_add(1), Ordering::Relaxed);
                let mut up = self.state.subscribe();
                let paced = Instant::now() + down_delay(streak);
                let until = pace_by.map_or(paced, |by| by.min(paced));
                tokio::select! {
                    () = tokio::time::sleep_until(until) => {}
                    _ = up.wait_for(|s| *s == RouteState::Up) => {}
                }
                Err(HttpError::EgressDown(reason.to_string()))
            }
        }
    }

    /// The source's stored state, after the kill switch let the request
    /// through: a source that's off, or a state that can't be read, sends
    /// nothing. The refusal is paced by [`DOWN_DELAY_MIN`] (or `pace_by`,
    /// sooner), so a plugin that retries at once can't spin on the store.
    async fn source_on(&self, pace_by: Option<Instant>) -> Result<(), HttpError> {
        let Some(states) = &self.states else {
            return Ok(());
        };
        // Bounded: this runs after the plugin's own send-time check, so a
        // store that's slow to answer must not widen the gap between that
        // check and the send. No answer in time sends nothing.
        let answer = tokio::time::timeout(STATE_WAIT, states.source_enabled(&self.plugin)).await;
        if matches!(answer, Ok(Ok(true))) {
            return Ok(());
        }
        Counters::bump(&self.counters.policy_refusals);
        let paced = Instant::now() + DOWN_DELAY_MIN;
        tokio::time::sleep_until(pace_by.map_or(paced, |by| by.min(paced))).await;
        Err(HttpError::NoEgress)
    }

    async fn send(&self, req: &Request) -> Result<Response, HttpError> {
        let client = self.admit(req, None).await?;
        let mut down = self.state.subscribe();
        let exchange = client.exchange(
            req.method.as_str(),
            &req.url,
            &req.headers,
            req.body.clone(),
            MAX_BODY,
        );
        let result = tokio::select! {
            r = exchange => r,
            Ok(state) = down.wait_for(|s| matches!(s, RouteState::Down(_))) => {
                let reason = match *state {
                    RouteState::Down(r) => r,
                    _ => DownReason::ClientUnavailable,
                };
                Counters::bump(&self.counters.kill_switch_aborts);
                return Err(HttpError::EgressDown(format!("went down in flight: {reason}")));
            }
        };
        match result {
            Ok(Exchange {
                status,
                headers,
                body,
            }) => {
                Counters::bump(&self.counters.answered);
                self.answered();
                Ok(Response {
                    status,
                    headers,
                    body,
                })
            }
            Err(e) => Err(self.failed(e, None).await),
        }
    }

    /// A request got through: the refusals before it are over.
    fn answered(&self) {
        self.not_ready_streak.store(0, Ordering::Relaxed);
        *self.refused() = None;
    }

    fn refused(&self) -> std::sync::MutexGuard<'_, Option<ListenerRefusal>> {
        // Every update is a single assignment.
        self.listener_refused
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// The listener at the plugin's address was refused, so nothing was
    /// sent. Logged when it starts, or the reason changes, not at each try.
    fn listener(&self, why: ListenerRefusal) -> HttpError {
        Counters::bump(&self.counters.policy_refusals);
        let before = self.refused().replace(why);
        if before != Some(why) {
            // A log label is one of the code's own words: a plugin's id is.
            let plugin = match self.plugin {
                Cow::Borrowed(id) => id,
                Cow::Owned(_) => "companion",
            };
            lodestar_integrations::log_events::source_listener_refused(plugin, why);
        }
        HttpError::Listener(why)
    }

    /// What a failed exchange means. A refusal by the policy is the
    /// policy's; a failed connection may mean the route just went down,
    /// so it re-probes: the status then says so, and a route outage is
    /// the kill switch's error, not the host's (which would back it off).
    ///
    /// A refusal by the loopback gate (a companion Lodestar runs that
    /// isn't ready) is paced as a kill switch refusal is, by its own
    /// streak, and cut short by `pace_by`.
    async fn failed(&self, e: NetError, pace_by: Option<Instant>) -> HttpError {
        match e {
            NetError::Blocked(_) | NetError::InvalidUrl(_) => {
                Counters::bump(&self.counters.policy_refusals);
                refused(&e)
            }
            NetError::NotReady => {
                Counters::bump(&self.counters.policy_refusals);
                let streak = self.not_ready_streak.load(Ordering::Relaxed);
                self.not_ready_streak
                    .store(streak.saturating_add(1), Ordering::Relaxed);
                let paced = Instant::now() + down_delay(streak);
                tokio::time::sleep_until(pace_by.map_or(paced, |by| by.min(paced))).await;
                HttpError::NotReady(lodestar_integrations::net::NOT_READY.into())
            }
            // On a SOCKS5 route the refused listener is the proxy, not the
            // source: it stays a failure of the connection.
            NetError::Listener(why) if self.route != RouteKind::Socks5 => self.listener(why),
            e => {
                if matches!(
                    e,
                    NetError::Connect | NetError::Certificate | NetError::Timeout
                ) && self.probe.ttl().is_some()
                    && let RouteState::Down(reason) = self.check_now().await
                {
                    Counters::bump(&self.counters.kill_switch_aborts);
                    return HttpError::EgressDown(format!("went down in flight: {reason}"));
                }
                Counters::bump(&self.counters.transport_failures);
                HttpError::Transport(e.to_string())
            }
        }
    }

    /// As [`send`](Self::send), with the body streamed: the same endpoint
    /// policy, kill switch and in-flight abort, which goes on covering the
    /// body after the headers ([`EgressBody`]). The transport is given the
    /// plugin's timeout and byte cap in place of [`MAX_BODY`] and the
    /// factory's timeout; `net` holds both to its own ceiling as well.
    async fn send_stream(
        &self,
        req: &Request,
        limits: StreamLimits,
    ) -> Result<StreamResponse, HttpError> {
        let limits = limits.clamped();
        // Half the timeout: well inside the kit's deadline, which starts
        // a moment earlier.
        let pace_by = Instant::now() + limits.timeout / 2;
        let client = self.admit(req, Some(pace_by)).await?;
        let mut down = self.state.subscribe();
        let exchange = client.exchange_stream(
            req.method.as_str(),
            &req.url,
            &req.headers,
            req.body.clone(),
            limits.max_bytes,
            limits.timeout,
        );
        // The headers' idle wait starts here, once admitted: a refusal
        // while the route is down (paced up to `DOWN_DELAY_MAX`) is the
        // kill switch's answer, never a stall the host is blamed for.
        let headers_by = Instant::now() + limits.idle;
        let result = tokio::select! {
            r = exchange => r,
            Ok(state) = down.wait_for(|s| matches!(s, RouteState::Down(_))) => {
                let reason = match *state {
                    RouteState::Down(r) => r,
                    _ => DownReason::ClientUnavailable,
                };
                Counters::bump(&self.counters.kill_switch_aborts);
                return Err(HttpError::EgressDown(format!("went down in flight: {reason}")));
            }
            () = tokio::time::sleep_until(headers_by) => {
                Counters::bump(&self.counters.transport_failures);
                return Err(HttpError::Transport(crate::http::STALLED.into()));
            }
        };
        match result {
            Ok(net::StreamExchange {
                status,
                headers,
                body,
            }) => {
                Counters::bump(&self.counters.answered);
                self.answered();
                Ok(StreamResponse {
                    status,
                    headers,
                    body: Box::new(EgressBody::new(
                        body,
                        down,
                        Arc::clone(&self.probe),
                        Arc::clone(&self.counters),
                    )),
                })
            }
            Err(e) => Err(self.failed(e, Some(pace_by)).await),
        }
    }
}

/// How often a streamed body re-probes its route by itself, at the
/// least: a body can stay open for up to an hour, so it doesn't rely on
/// [`PluginEgress::monitor`] or another request to notice a route that
/// went down. A route's own probe TTL is used when that's longer.
pub const BODY_REPROBE: Duration = Duration::from_secs(2);

/// A streamed answer's body, still under its plugin's kill switch: a
/// route that goes down while the body is being read abandons it with
/// [`HttpError::EgressDown`], as it would a buffered body. The body sees
/// a published outage at once, and on a checked route also probes the
/// route itself every [`BODY_REPROBE`] (or the probe's TTL) while it
/// waits for a chunk. A connection that fails part way on a checked
/// route is re-probed too, so a route outage reads as the kill switch's
/// and not the host's. (The body's probes don't publish a new state: the
/// monitor, or the plugin's next request, does.) Fused: after the end,
/// an error or an abort it never reads again.
struct EgressBody {
    /// Dropped the moment the body ends, fails or is aborted, so the
    /// connection on a route that went down closes at once.
    body: Option<net::StreamBody>,
    down: watch::Receiver<RouteState>,
    probe: Arc<dyn RouteProbe>,
    counters: Arc<Counters>,
    next_probe: Instant,
    /// The error every later read returns, or `Some(None)` once ended.
    done: Option<Option<HttpError>>,
}

impl EgressBody {
    fn new(
        body: net::StreamBody,
        down: watch::Receiver<RouteState>,
        probe: Arc<dyn RouteProbe>,
        counters: Arc<Counters>,
    ) -> EgressBody {
        EgressBody {
            next_probe: Instant::now() + reprobe_every(&*probe),
            body: Some(body),
            down,
            probe,
            counters,
            done: None,
        }
    }

    async fn next(&mut self) -> Result<Option<Vec<u8>>, HttpError> {
        match &self.done {
            Some(None) => return Ok(None),
            Some(Some(e)) => return Err(e.clone()),
            None => {}
        }
        let r = self.read().await;
        if !matches!(r, Ok(Some(_))) {
            self.body = None;
        }
        match &r {
            Ok(Some(_)) => {}
            Ok(None) => self.done = Some(None),
            Err(e) => self.done = Some(Some(e.clone())),
        }
        r
    }

    async fn read(&mut self) -> Result<Option<Vec<u8>>, HttpError> {
        let checked = self.probe.ttl().is_some();
        let every = reprobe_every(&*self.probe);
        let EgressBody {
            body,
            down,
            probe,
            counters,
            next_probe,
            ..
        } = self;
        let Some(body) = body.as_mut() else {
            return Ok(None);
        };
        let chunk = body.chunk();
        tokio::pin!(chunk);
        let read = loop {
            let step = tokio::select! {
                biased;
                reason = went_down(down) => Step::Down(reason),
                () = tokio::time::sleep_until(*next_probe), if checked => Step::Probe,
                r = &mut chunk => Step::Read(r),
            };
            match step {
                Step::Down(reason) => {
                    Counters::bump(&counters.kill_switch_aborts);
                    return Err(HttpError::EgressDown(format!(
                        "went down in flight: {reason}"
                    )));
                }
                Step::Probe => {
                    if let Err(reason) = probe.probe().await {
                        Counters::bump(&counters.kill_switch_aborts);
                        return Err(HttpError::EgressDown(format!(
                            "went down in flight: {reason}"
                        )));
                    }
                    *next_probe = Instant::now() + every;
                }
                Step::Read(r) => break r,
            }
        };
        match read {
            Ok(chunk) => Ok(chunk),
            Err(e) => {
                if matches!(
                    e,
                    NetError::Connect | NetError::Certificate | NetError::Timeout | NetError::Http
                ) && checked
                    && let Err(reason) = probe.probe().await
                {
                    Counters::bump(&counters.kill_switch_aborts);
                    return Err(HttpError::EgressDown(format!(
                        "went down in flight: {reason}"
                    )));
                }
                Counters::bump(&counters.transport_failures);
                Err(HttpError::Transport(e.to_string()))
            }
        }
    }
}

/// What a streamed body's wait ended on.
enum Step {
    Down(DownReason),
    Probe,
    Read(Result<Option<Vec<u8>>, NetError>),
}

/// Resolves when the route is published as down, with why. If the state
/// can no longer change (the egress is gone, so nothing watches the route
/// any more), that counts as down too: it fails closed rather than
/// leaving the body without its abort.
async fn went_down(rx: &mut watch::Receiver<RouteState>) -> DownReason {
    match rx.wait_for(|s| matches!(s, RouteState::Down(_))).await {
        Ok(state) => match *state {
            RouteState::Down(r) => r,
            _ => DownReason::ClientUnavailable,
        },
        Err(_) => DownReason::ClientUnavailable,
    }
}

fn reprobe_every(probe: &dyn RouteProbe) -> Duration {
    probe.ttl().unwrap_or(BODY_REPROBE).max(BODY_REPROBE)
}

impl BodyStream for EgressBody {
    fn next_chunk(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, HttpError>> {
        Box::pin(self.next())
    }
}

/// A refusal by the endpoint policy. The text names the address class or
/// the rule, never the URL.
fn refused(e: &NetError) -> HttpError {
    HttpError::Transport(format!("refused by the endpoint policy: {e}"))
}

impl Fetch for PluginEgress {
    fn fetch<'a>(&'a self, req: &'a Request) -> BoxFuture<'a, Result<Response, HttpError>> {
        Box::pin(self.send(req))
    }

    fn fetch_stream<'a>(
        &'a self,
        req: &'a Request,
        limits: StreamLimits,
    ) -> BoxFuture<'a, Result<StreamResponse, HttpError>> {
        Box::pin(self.send_stream(req, limits))
    }
}

impl PluginEgress {
    /// The WebSocket TLS connector for this plugin's roots and route.
    fn tls(&self, tcp: &TcpEgress) -> Result<tokio_rustls::TlsConnector, WsError> {
        // Only a connector that built is kept: a failure (the verifier
        // not starting) is tried again next time.
        if let Some(c) = self.tls.get() {
            return Ok(c.clone());
        }
        let c = ws::tls_connector(&tcp.roots, &tcp.route)?;
        Ok(self.tls.get_or_init(|| c).clone())
    }

    /// Opens a WebSocket session (NOS-2b): the endpoint policy (a `wss`
    /// URL, on the host list), the kill switch and the source's state, as
    /// for a request; then NOS-2a's routed connect under the switch, TLS
    /// with the platform's verifier, and the upgrade, all within the
    /// connect timeout. The open session stays under the switch.
    async fn open_ws(&self, url: &str, limits: WsLimits) -> Result<Box<dyn WsStream>, WsError> {
        let limits = limits.clamped();
        let target = self.endpoints.check_ws(url).map_err(|e| {
            Counters::bump(&self.counters.policy_refusals);
            WsError::Connect(refused(&e))
        })?;
        let started = Instant::now();
        let deadline = started + limits.connect;
        // Half the connect timeout, as for a streamed request: a paced
        // refusal comes back well inside the plugin's own deadline.
        let pace_by = started + limits.connect / 2;
        // A trip from here on (down and up again) ends the attempt.
        let trips = self.counters.trips.load(Ordering::Relaxed);
        self.admit_route(Some(pace_by))
            .await
            .map_err(WsError::Connect)?;
        let Some(tcp) = &self.tcp else {
            return Err(WsError::Connect(HttpError::NoEgress));
        };
        let tls = self.tls(tcp)?;
        let mut watch = EgressWatch::new(
            self.state.subscribe(),
            Arc::clone(&self.probe),
            Arc::clone(&self.counters),
        );
        watch.trips = trips;
        let opened = {
            let open = self.connect_ws(tcp, &tls, &target, limits, deadline, pace_by);
            tokio::select! {
                biased;
                reason = watch.wait() => Err(WsError::Connect(HttpError::EgressDown(reason))),
                () = tokio::time::sleep_until(deadline) => {
                    Counters::bump(&self.counters.transport_failures);
                    Err(WsError::Connect(HttpError::Transport(
                        "timed out connecting".into(),
                    )))
                }
                r = open => r,
            }
        };
        let ws = opened?;
        Counters::bump(&self.counters.answered);
        self.answered();
        Ok(Box::new(ws::Socket::new(ws, limits, Box::new(watch))))
    }

    async fn connect_ws(
        &self,
        tcp: &TcpEgress,
        tls: &tokio_rustls::TlsConnector,
        target: &WsTarget,
        limits: WsLimits,
        deadline: Instant,
        pace_by: Instant,
    ) -> Result<tokio_tungstenite::WebSocketStream<ws::BoxIo>, WsError> {
        let switch = RouteSwitch(self.state.subscribe());
        let budget = deadline
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(1));
        let stream = match net::connect_tcp_routed(
            &*tcp.resolver,
            &target.host,
            target.port,
            self.endpoints.policy,
            &tcp.route,
            Some(&switch),
            budget,
        )
        .await
        {
            Ok(stream) => stream,
            Err(e) => return Err(WsError::Connect(self.tcp_failed(e, pace_by).await)),
        };
        // Small frames (pings, requests) shouldn't wait for Nagle.
        let _ = stream.set_nodelay(true);
        let Ok(name) = rustls::pki_types::ServerName::try_from(target.host.clone()) else {
            Counters::bump(&self.counters.policy_refusals);
            return Err(WsError::Connect(HttpError::BadUrl));
        };
        let stream = match tls.connect(name, stream).await {
            Ok(stream) => stream,
            Err(e) => {
                let why = ws::tls_failed(&e);
                return Err(WsError::Connect(self.lost(why).await));
            }
        };
        match ws::handshake(Box::new(stream), target, limits).await {
            Ok(ws) => Ok(ws),
            Err(e) => {
                if matches!(e, WsError::Handshake(Some(_))) {
                    Counters::bump(&self.counters.answered);
                } else {
                    Counters::bump(&self.counters.transport_failures);
                }
                Err(e)
            }
        }
    }

    /// What a failed routed connect means: the guard's refusals and a
    /// failed connection as for a request ([`Self::failed`]); the kill
    /// switch's and the route's own as the switch's.
    async fn tcp_failed(&self, e: TcpRouteError, pace_by: Instant) -> HttpError {
        match e {
            TcpRouteError::Net(e) => self.failed(e, Some(pace_by)).await,
            TcpRouteError::KillSwitch => {
                Counters::bump(&self.counters.kill_switch_aborts);
                let reason = match *self.state.borrow() {
                    RouteState::Down(r) => r,
                    _ => DownReason::ClientUnavailable,
                };
                HttpError::EgressDown(format!("went down in flight: {reason}"))
            }
            TcpRouteError::Route(e) => {
                Counters::bump(&self.counters.kill_switch_refusals);
                HttpError::EgressDown(route_down(e).to_string())
            }
            TcpRouteError::Socks(e) => {
                self.lost(HttpError::Transport(format!("SOCKS5: {e}")))
                    .await
            }
        }
    }

    /// A connection that failed after it was admitted: on a checked route
    /// it re-probes, so a route that just went down reads as the kill
    /// switch's error and not the server's.
    async fn lost(&self, why: HttpError) -> HttpError {
        if self.probe.ttl().is_some()
            && let RouteState::Down(reason) = self.check_now().await
        {
            Counters::bump(&self.counters.kill_switch_aborts);
            return HttpError::EgressDown(format!("went down in flight: {reason}"));
        }
        Counters::bump(&self.counters.transport_failures);
        why
    }
}

impl WsConnect for PluginEgress {
    fn connect<'a>(
        &'a self,
        url: &'a str,
        limits: WsLimits,
    ) -> BoxFuture<'a, Result<Box<dyn WsStream>, WsError>> {
        Box::pin(self.open_ws(url, limits))
    }
}

/// The kill switch as NOS-2a's routed connect takes it: up only while the
/// route is published up. A closed channel is down, so a lost switch
/// fails closed.
struct RouteSwitch(watch::Receiver<RouteState>);

impl KillSwitch for RouteSwitch {
    fn is_up(&self) -> bool {
        self.0.has_changed().is_ok() && *self.0.borrow() == RouteState::Up
    }

    fn went_down(&self) -> BoxFuture<'_, ()> {
        let mut rx = self.0.clone();
        Box::pin(async move {
            let _ = rx.wait_for(|s| *s != RouteState::Up).await;
        })
    }
}

/// An open WebSocket session's hold on its plugin's kill switch, as
/// [`EgressBody`]'s for a streamed body: a published outage ends the
/// session at once, and on a checked route it also probes the route
/// itself every [`BODY_REPROBE`] (or the probe's TTL) while the session
/// is waited on. A probe in progress survives the wait being dropped (a
/// frame arrived first), so steady traffic can't starve it. A route that
/// went down and came back while nobody waited ends the session too: the
/// egress's trip count moved.
struct EgressWatch {
    down: watch::Receiver<RouteState>,
    probe: Arc<dyn RouteProbe>,
    counters: Arc<Counters>,
    /// The egress's trip count when the session was admitted.
    trips: u64,
    next_probe: Instant,
    probing: Option<BoxFuture<'static, Result<(), DownReason>>>,
    /// Why the route went down, once seen: every later wait ends at once.
    gone: Option<String>,
}

impl EgressWatch {
    fn new(
        down: watch::Receiver<RouteState>,
        probe: Arc<dyn RouteProbe>,
        counters: Arc<Counters>,
    ) -> EgressWatch {
        EgressWatch {
            trips: counters.trips.load(Ordering::Relaxed),
            next_probe: Instant::now() + reprobe_every(&*probe),
            down,
            probe,
            counters,
            probing: None,
            gone: None,
        }
    }

    /// Resolves once the route is down, with why. Cancel-safe.
    async fn wait(&mut self) -> String {
        if let Some(reason) = &self.gone {
            return reason.clone();
        }
        let checked = self.probe.ttl().is_some();
        let every = reprobe_every(&*self.probe);
        let reason = loop {
            let EgressWatch {
                down,
                probe,
                counters,
                trips,
                next_probe,
                probing,
                ..
            } = &mut *self;
            let lost = route_lost(down, counters, *trips);
            match probing.as_mut() {
                Some(running) => {
                    tokio::select! {
                        biased;
                        r = lost => break r,
                        r = running => {
                            *probing = None;
                            match r {
                                Err(r) => break r.to_string(),
                                Ok(()) => *next_probe = Instant::now() + every,
                            }
                        }
                    }
                }
                None if checked => {
                    tokio::select! {
                        biased;
                        r = lost => break r,
                        () = tokio::time::sleep_until(*next_probe) => {
                            let probe = Arc::clone(probe);
                            *probing = Some(Box::pin(async move { probe.probe().await }));
                        }
                    }
                }
                None => break lost.await,
            }
        };
        Counters::bump(&self.counters.kill_switch_aborts);
        let reason = format!("went down in flight: {reason}");
        self.gone = Some(reason.clone());
        reason
    }
}

/// Resolves once the route is published down, has tripped since `trips`
/// (it went down and came back while nobody looked), or can no longer be
/// watched (the egress is gone): fails closed. Cancel-safe.
async fn route_lost(
    rx: &mut watch::Receiver<RouteState>,
    counters: &Counters,
    trips: u64,
) -> String {
    loop {
        if let RouteState::Down(r) = *rx.borrow_and_update() {
            return r.to_string();
        }
        if counters.trips.load(Ordering::Relaxed) != trips {
            return "the route went down and came back".into();
        }
        if rx.changed().await.is_err() {
            return DownReason::ClientUnavailable.to_string();
        }
    }
}

impl RouteWatch for EgressWatch {
    fn down(&mut self) -> BoxFuture<'_, String> {
        Box::pin(self.wait())
    }
}

/// The headers a redirect to another origin keeps: content negotiation and
/// the body's description, none of which can carry a credential. Every
/// other header goes (an allow list, so a credential header under a name
/// nobody listed can't leak).
const CROSS_ORIGIN_HEADERS: [&str; 5] = [
    "accept",
    "accept-language",
    "content-type",
    "content-length",
    "user-agent",
];

/// Sends `req` through the plugin's [`Client`], following at most
/// [`MAX_REDIRECTS`] redirects. Each hop is a new request: paced for its
/// host and checked by the plugin's egress and endpoint policy like the
/// first. 307 and 308 keep the method and body; 301, 302 and 303 become a
/// `GET` without a body (`HEAD` stays `HEAD`). A redirect from `https` to
/// `http` is refused, and when a hop changes origin every header the
/// request set is dropped except `CROSS_ORIGIN_HEADERS`, so no
/// credential (`Authorization`, `Cookie`, `X-Api-Key`, StashDB's `ApiKey`,
/// or one a later plugin names) follows it to another party.
pub async fn send_following<F: Fetch>(
    client: &Client<F>,
    mut req: Request,
) -> Result<Response, HttpError> {
    for _ in 0..=MAX_REDIRECTS {
        let resp = client.send(&req).await?;
        if !matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
            return Ok(resp);
        }
        let Some(location) = resp.header("location") else {
            return Ok(resp);
        };
        let from = url::Url::parse(&req.url).map_err(|_| HttpError::BadUrl)?;
        let to = from
            .join(location)
            .map_err(|_| HttpError::Transport("a redirect had an unusable location".into()))?;
        if !matches!(to.scheme(), "http" | "https") {
            return Err(HttpError::Transport("a redirect left http(s)".into()));
        }
        if from.scheme() == "https" && to.scheme() != "https" {
            return Err(HttpError::Transport(
                "a redirect from https to http was refused".into(),
            ));
        }
        if to.origin() != from.origin() {
            req.headers.retain(|(name, _)| {
                CROSS_ORIGIN_HEADERS
                    .iter()
                    .any(|h| name.eq_ignore_ascii_case(h))
            });
        }
        if matches!(resp.status, 301..=303) && req.method != Method::Head {
            req.method = Method::Get;
            req.body.clear();
            req.headers.retain(|(name, _)| {
                !name.eq_ignore_ascii_case("content-type")
                    && !name.eq_ignore_ascii_case("content-length")
            });
        }
        req.url = to.into();
    }
    Err(HttpError::Transport("too many redirects".into()))
}

#[cfg(test)]
#[path = "egress_tests.rs"]
mod tests;

/// The WebSocket half (NOS-2b); the rest is in `egress_tests.rs`, and the
/// whole path against a real TLS server in `tests/ws.rs`.
#[cfg(test)]
mod ws_tests {
    use super::*;

    struct Fails;

    impl RouteProbe for Fails {
        fn probe(&self) -> BoxFuture<'_, Result<(), DownReason>> {
            Box::pin(async { Err(DownReason::InterfaceDown) })
        }

        fn ttl(&self) -> Option<Duration> {
            Some(Duration::ZERO)
        }
    }

    /// A probe that takes 5 s and counts the probes that finished.
    struct Slow(Arc<AtomicU32>);

    impl RouteProbe for Slow {
        fn probe(&self) -> BoxFuture<'_, Result<(), DownReason>> {
            Box::pin(async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        }

        fn ttl(&self) -> Option<Duration> {
            Some(Duration::ZERO)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_probes_its_route_and_sees_it_go_down() {
        let (_tx, rx) = watch::channel(RouteState::Up);
        let counters = Arc::new(Counters::default());
        let mut w = EgressWatch::new(rx, Arc::new(Fails), Arc::clone(&counters));
        let start = Instant::now();
        let reason = w.wait().await;
        assert_eq!(Instant::now() - start, BODY_REPROBE);
        assert!(reason.contains("interface is down"), "{reason}");
        assert_eq!(counters.snapshot().kill_switch_aborts, 1);
        // Seen once, counted once.
        assert_eq!(w.wait().await, reason);
        assert_eq!(counters.snapshot().kill_switch_aborts, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_published_outage_or_a_lost_switch_ends_the_wait() {
        let (tx, rx) = watch::channel(RouteState::Up);
        let mut w = EgressWatch::new(rx, Arc::new(Probe::Direct), Arc::default());
        let down = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            tx.send(RouteState::Down(DownReason::ProxyUnreachable))
                .unwrap();
        };
        let (reason, ()) = tokio::join!(w.wait(), down);
        assert!(reason.contains("proxy isn't reachable"), "{reason}");
        let (tx, rx) = watch::channel(RouteState::Up);
        let mut w = EgressWatch::new(rx, Arc::new(Probe::Direct), Arc::default());
        drop(tx);
        assert!(w.wait().await.contains("went down"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_probe_in_progress_survives_a_dropped_wait() {
        let (_tx, rx) = watch::channel(RouteState::Up);
        let done = Arc::new(AtomicU32::new(0));
        let mut w = EgressWatch::new(rx, Arc::new(Slow(Arc::clone(&done))), Arc::default());
        let start = Instant::now();
        // A frame every second drops the wait; the probe started at
        // BODY_REPROBE still finishes 5 s later.
        while done.load(Ordering::SeqCst) == 0 {
            let _ = tokio::time::timeout(Duration::from_secs(1), w.wait()).await;
            assert!(Instant::now() - start <= Duration::from_secs(10));
        }
        assert_eq!(
            Instant::now() - start,
            BODY_REPROBE + Duration::from_secs(5)
        );
    }

    #[tokio::test]
    async fn the_routed_connect_sees_the_switch_as_published() {
        let (tx, rx) = watch::channel(RouteState::Unchecked);
        let switch = RouteSwitch(rx);
        assert!(!switch.is_up());
        tx.send(RouteState::Up).unwrap();
        assert!(switch.is_up());
        tx.send(RouteState::Down(DownReason::InterfaceDown))
            .unwrap();
        assert!(!switch.is_up());
        switch.went_down().await;
        tx.send(RouteState::Up).unwrap();
        drop(tx);
        assert!(!switch.is_up(), "a lost switch is down");
        switch.went_down().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_route_that_went_down_and_came_back_ends_the_wait() {
        let (_tx, rx) = watch::channel(RouteState::Up);
        let counters = Arc::new(Counters::default());
        let mut w = EgressWatch::new(rx, Arc::new(Probe::Direct), Arc::clone(&counters));
        // Down and up again while nobody waited: only the trip count shows it.
        Counters::bump(&counters.trips);
        let reason = tokio::time::timeout(Duration::from_secs(1), w.wait())
            .await
            .expect("the flap went unseen");
        assert!(reason.contains("came back"), "{reason}");
    }

    #[tokio::test]
    async fn the_route_going_down_mid_handshake_ends_the_connect() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("wss://127.0.0.1:{}/", listener.local_addr().unwrap().port());
        let client = GuardedClient::with_route(
            NetPolicy::download_client(),
            Duration::from_secs(15),
            Arc::new(SystemResolver),
            &Route::Direct,
        )
        .unwrap();
        let mut egress = PluginEgress::new(
            "p",
            RouteKind::Direct,
            Ok(client),
            Arc::new(Probe::Direct),
            Endpoints::user_entered(NetPolicy::download_client()).only_origins(&[&url]),
        );
        egress.tcp = Some(TcpEgress {
            resolver: Arc::new(SystemResolver),
            route: Route::Direct,
            roots: Roots::Platform,
        });
        // The server accepts and never answers the TLS hello; once it has
        // the connection, the route goes down.
        let down = async {
            let (_tcp, _) = listener.accept().await.unwrap();
            egress.publish(RouteState::Down(DownReason::InterfaceDown));
            std::future::pending::<()>().await;
        };
        let limits = WsLimits::default();
        let r = tokio::time::timeout(Duration::from_secs(20), async {
            tokio::select! {
                r = egress.open_ws(&url, limits) => r,
                () = down => unreachable!(),
            }
        })
        .await
        .expect("the connect outlived the route");
        assert!(
            matches!(r, Err(WsError::Connect(HttpError::EgressDown(_)))),
            "{:?}",
            r.err()
        );
        assert!(egress.status().counters.kill_switch_aborts >= 1);
    }

    #[test]
    fn websocket_urls_take_their_own_entries_on_the_host_list() {
        let e = Endpoints::user_entered(NetPolicy::download_client())
            .only_origins(&["wss://Relay.LAN:7447/sub", "https://web.lan/"]);
        assert!(e.check_ws("wss://relay.lan:7447/x?y=1").is_ok());
        assert!(e.permits("WSS://relay.lan:7447/"));
        for url in [
            "wss://relay.lan/",
            "wss://relay.lan:7448/",
            "wss://web.lan/",
            "ws://relay.lan:7447/",
            "wss://u:p@relay.lan:7447/",
        ] {
            assert!(!e.permits(url), "{url}");
        }
        // A wss entry lets no HTTP through, and an https entry no wss.
        assert!(!e.permits("https://relay.lan:7447/"));
        assert!(e.permits("https://web.lan/"));
        // A manifest declares wss hosts on port 443, public only.
        let e = Endpoints::manifest(&[Endpoint {
            protocol: "wss",
            host: "relay.example",
        }]);
        assert!(e.permits("wss://relay.example/"));
        assert!(e.permits("wss://relay.example:443/"));
        assert!(!e.permits("wss://relay.example:7447/"));
        assert!(!e.permits("https://relay.example/"));
        let open = Endpoints::user_entered(NetPolicy::notification(false));
        assert!(matches!(
            open.check_ws("wss://127.0.0.1/"),
            Err(NetError::Blocked(_))
        ));
        assert!(matches!(
            open.check_ws("wss://[::1]:7447/"),
            Err(NetError::Blocked(_))
        ));
    }
}
