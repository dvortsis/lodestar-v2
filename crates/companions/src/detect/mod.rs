//! Finding companions and checking their health (plan
//! 2026-11-06-v06-companions §4 CMP-8a, Q12; architecture §18.9, §18.10).
//!
//! **Where detection looks (Q12), and nowhere else:**
//! - loopback (`127.0.0.1`, then `::1`) on each catalogue port. Only a bare
//!   probe ever looks for a companion on `::1`, and once `127.0.0.1` has
//!   answered on a port, that port's requests go nowhere else
//!   ([`CompanionHttp`]);
//! - each catalogue container name on Docker's network, on the same ports;
//! - one URL you enter.
//!
//! Never a range, a subnet or a port sweep: [`probe_targets`] builds the
//! fixed list from the catalogue, and a test pins it.
//!
//! **Every probe goes through [`CompanionHttp`]**, this crate's
//! [`GuardedHttp`] over the SSRF guard (`lodestar_integrations::net`,
//! architecture §12.2). It never follows a redirect, resolves each name once
//! per connection, and holds every request to its [`Limits`]: one timeout
//! for the whole exchange, body included, and a byte cap.
//!
//! **Answers are untrusted.** The adapters ([`qbittorrent`], [`prowlarr`],
//! [`gluetun`]) read only the status and a capped body, match fixed markers,
//! and hand back [`Detected`] and [`HealthStatus`]: a target Lodestar chose,
//! a [`crate::Version`] in its strict grammar, or a status from a closed
//! set. No text a companion sent reaches anything Lodestar stores, shows or
//! logs. Detection never sends a credential.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use lodestar_integrations::BoxFuture as NetFuture;
use lodestar_integrations::net::{
    GuardedClient, ListenerRefusal, NetError, NetPolicy, PeerCheck, Resolve, SystemResolver,
    read_limited,
};
use lodestar_integrations::secret::Secret;
use lodestar_sources_feeds::json::{self, Walk};
use reqwest::Url;
use reqwest::header::{HeaderValue as ReqHeaderValue, SET_COOKIE, USER_AGENT};

use crate::adapter::{
    AdapterError, BoxFuture, CookieName, Detect, Detected, EnteredUrl, GuardedHttp, Health,
    HealthStatus, Limits, Method, ProbeRequest, ProbeResponse, RequestPath, TIMEOUT_MAX, Target,
    cookie_value_ok,
};
use crate::catalogue::{Catalogue, Entry, Exposure, Proto};
use crate::flaresolverr;
use crate::inputs::CompanionId;
use crate::loopback::{self, Approved, Listener, Listening, PeerGuard, PeerRead, Verdict};
use crate::supervise::bind::Bindings;

pub mod gluetun;
pub mod prowlarr;
pub mod qbittorrent;

/// The `User-Agent` every probe sends, as CMP-1's downloads do: it names
/// Lodestar's companion manager and nothing about this install.
const PROBE_USER_AGENT: &str = "Lodestar-Companions";

/// The companions [`auto_detect`] probes for. FlareSolverr has adapters
/// too, but is opt-in (owner §2.47, Q21): only
/// [`crate::flaresolverr::find`] probes it, once you switch it on.
const ADAPTERS: [&str; 3] = [qbittorrent::ID, prowlarr::ID, gluetun::ID];

/// The detection adapter for a catalogue entry, if there is one.
pub fn detector(id: &CompanionId) -> Option<Box<dyn Detect>> {
    match id.as_str() {
        qbittorrent::ID => Some(Box::new(qbittorrent::QBittorrent::new(id.clone()))),
        prowlarr::ID => Some(Box::new(prowlarr::Prowlarr::new(id.clone()))),
        gluetun::ID => Some(Box::new(gluetun::Gluetun::new(id.clone()))),
        flaresolverr::ID => Some(Box::new(flaresolverr::FlareSolverr::new(id.clone()))),
        _ => None,
    }
}

/// The health adapter for a catalogue entry, if there is one.
pub fn health(id: &CompanionId) -> Option<Box<dyn Health>> {
    match id.as_str() {
        qbittorrent::ID => Some(Box::new(qbittorrent::QBittorrent::new(id.clone()))),
        prowlarr::ID => Some(Box::new(prowlarr::Prowlarr::new(id.clone()))),
        gluetun::ID => Some(Box::new(gluetun::Gluetun::new(id.clone()))),
        flaresolverr::ID => Some(Box::new(flaresolverr::FlareSolverr::new(id.clone()))),
        _ => None,
    }
}

/// Where Lodestar runs, which decides whether container names are probed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Runtime {
    /// A native install. Docker's names resolve only inside a Docker
    /// network, so a single-label lookup here would go to the LAN's
    /// broadcast name services (LLMNR, NetBIOS, mDNS), where any host can
    /// answer. Container names aren't probed.
    Native,
    /// Inside a container, where Docker's embedded DNS answers the names.
    Container,
}

/// The fixed targets auto-detection probes for one entry (Q12): loopback
/// on each internal TCP port, then, in a container, the entry's container
/// name on the same ports. A peer-to-peer port isn't an HTTP service, so
/// it's never probed.
pub fn probe_targets(entry: &Entry, runtime: Runtime) -> Vec<Target> {
    let ports: Vec<_> = entry
        .ports
        .iter()
        .filter(|p| p.proto == Proto::Tcp && p.exposure == Exposure::Internal)
        .map(|p| p.number)
        .collect();
    let mut targets: Vec<Target> = ports.iter().map(|p| Target::Loopback(*p)).collect();
    if let (Runtime::Container, Some(c)) = (runtime, &entry.container) {
        targets.extend(
            ports
                .iter()
                .map(|p| Target::Container(c.name().clone(), *p)),
        );
    }
    targets
}

/// Every probe auto-detection makes: [`probe_targets`] for each entry this
/// module has an adapter for, in catalogue order.
pub fn auto_probes(catalogue: &Catalogue, runtime: Runtime) -> Vec<(&CompanionId, Target)> {
    catalogue
        .entries()
        .iter()
        .filter(|e| ADAPTERS.contains(&e.id.as_str()))
        .flat_map(move |e| {
            probe_targets(e, runtime)
                .into_iter()
                .map(move |t| (&e.id, t))
        })
        .collect()
}

/// Runs [`auto_probes`] one at a time and returns what was found. A probe
/// that fails is skipped: each companion is reported at most once, at the
/// first target that answered as it. At most six probes of up to two
/// requests each, each within [`Limits::PROBE`]: a minute at worst, so a
/// caller runs it off the request path.
pub async fn auto_detect(
    http: &dyn GuardedHttp,
    catalogue: &Catalogue,
    runtime: Runtime,
) -> Vec<(CompanionId, Detected)> {
    let mut found: Vec<(CompanionId, Detected)> = Vec::new();
    for (id, target) in auto_probes(catalogue, runtime) {
        if found.iter().any(|(f, _)| f == id) {
            continue;
        }
        let Some(adapter) = detector(id) else {
            continue;
        };
        if let Ok(Some(d)) = adapter.detect(http, &target).await {
            found.push((id.clone(), d));
        }
    }
    found
}

/// One GET to `path` on `target`, within [`Limits::PROBE`].
pub(crate) async fn get(
    http: &dyn GuardedHttp,
    target: &Target,
    path: &'static str,
) -> Result<ProbeResponse, AdapterError> {
    let path = RequestPath::parse(path).map_err(|_| AdapterError::Protocol("request path"))?;
    http.send(ProbeRequest::new(target, path, Limits::PROBE))
        .await
}

/// What a failed probe means for detection: nothing listening is "not
/// here", and so is nothing answering in time at a fixed target (on
/// Windows a refused loopback connection takes about 2 s per address
/// family). Anything else, and any failure at a URL you entered, is the
/// caller's to see.
pub(crate) fn not_found_or(
    e: AdapterError,
    target: &Target,
) -> Result<Option<Detected>, AdapterError> {
    match (e, target) {
        (AdapterError::Unreachable | AdapterError::NotThisCompanion, _) => Ok(None),
        (AdapterError::Timeout, Target::Loopback(_) | Target::Container(..)) => Ok(None),
        (e, _) => Err(e),
    }
}

/// What a failed probe means for health: refused before anything was read
/// is unreachable; an answer that broke a rule is unhealthy.
pub(crate) fn health_of(e: AdapterError) -> HealthStatus {
    match e {
        AdapterError::Timeout
        | AdapterError::Unreachable
        | AdapterError::NotReady
        | AdapterError::Starting
        | AdapterError::Blocked => HealthStatus::Unreachable,
        _ => HealthStatus::Unhealthy,
    }
}

/// The caps for the small JSON answers the adapters read (`/ping`,
/// `/v1/vpn/status`): a flat object, a handful of keys, a short value.
const JSON_LIMITS: json::Limits = json::Limits {
    max_depth: 4,
    max_values: 64,
    max_array: 16,
    max_text: 32,
};

/// The string `status` of a JSON object, read with the bounded reader
/// (`lodestar_sources_feeds::json`). `None` for a body that isn't UTF-8 or
/// one JSON object, has no `status` string or has it twice, has a key
/// with an escape (so `st\u0061tus` can't hide a second one), or whose
/// value passes [`JSON_LIMITS`]. Other keys are passed over.
///
/// Crate-private: the value is a companion's text, and only the adapters'
/// closed enums leave this module.
pub(crate) fn status_field(body: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(body).ok()?;
    let mut j = json::Reader::new(s, JSON_LIMITS);
    if j.peek() != Some(b'{') {
        return None;
    }
    let mut status: Option<Option<String>> = None;
    j.object(|j, key| {
        if key.contains('\\') {
            return Err(json::Stop::Malformed);
        }
        if key == "status" && status.is_none() && j.peek() == Some(b'"') {
            status = Some(j.text()?.ok());
        } else {
            if key == "status" {
                status = Some(None);
            }
            j.skip()?;
        }
        Ok(())
    })
    .ok()?;
    j.end().ok()?;
    status.flatten()
}

/// A resolver for the fixed container targets: a container name must
/// resolve to Docker's network (a private address) or loopback, never to a
/// public address a DNS search domain might hand back: only to addresses
/// the guard's local-only policy allows ([`NetPolicy::local_only`]), which
/// the fixed client also enforces at connect time.
struct LocalOnly(Arc<dyn Resolve>);

impl Resolve for LocalOnly {
    fn resolve<'a>(&'a self, host: &'a str) -> NetFuture<'a, io::Result<Vec<IpAddr>>> {
        Box::pin(async move {
            let addrs = self.0.resolve(host).await?;
            let local = NetPolicy::download_client().local_only();
            if addrs.iter().all(|ip| local.check(*ip).is_ok()) {
                Ok(addrs)
            } else {
                Err(io::Error::other("not a local address"))
            }
        })
    }
}

/// The resolver for entered URLs: `localhost` is `127.0.0.1` alone, never
/// `::1`, which the system resolver may hand back first (Windows does), so
/// a companion you named as `localhost` is asked where Lodestar's own
/// companions listen. Every other name goes to the system.
struct LocalhostIsV4(Arc<dyn Resolve>);

impl Resolve for LocalhostIsV4 {
    fn resolve<'a>(&'a self, host: &'a str) -> NetFuture<'a, io::Result<Vec<IpAddr>>> {
        Box::pin(async move {
            if is_localhost(host) {
                return Ok(vec![IpAddr::from([127, 0, 0, 1])]);
            }
            self.0.resolve(host).await
        })
    }
}

/// The resolver for what an entered URL sends under the local-only rule:
/// a name's local addresses only, so a companion on a network where its
/// name also has a public address is reached at the local one. An answer
/// with an address the download-client policy refuses outright, or with no
/// local address, is passed on whole for the guard to refuse.
///
/// A name other than `localhost` never resolves to an address of this
/// machine here (loopback, or an address on its interfaces): this machine
/// is reached by `localhost` or an address, whose listeners
/// [`CompanionHttp`] checks. A name with only such addresses fails to
/// resolve.
struct KeepLocal(Arc<dyn Resolve>, Arc<SharedGuard>);

impl Resolve for KeepLocal {
    fn resolve<'a>(&'a self, host: &'a str) -> NetFuture<'a, io::Result<Vec<IpAddr>>> {
        Box::pin(async move {
            let mut addrs = self.0.resolve(host).await?;
            if !is_localhost(host) {
                let here = self.1.host();
                addrs.retain(|ip| !loopback::is_local(*ip, &here));
                if addrs.is_empty() {
                    return Err(io::Error::other("a name for loopback"));
                }
            }
            let base = NetPolicy::download_client();
            if addrs.iter().any(|ip| base.check(*ip).is_err()) {
                return Ok(addrs);
            }
            let local = base.local_only();
            let kept: Vec<IpAddr> = addrs
                .iter()
                .copied()
                .filter(|ip| local.check(*ip).is_ok())
                .collect();
            Ok(if kept.is_empty() { addrs } else { kept })
        })
    }
}

/// `localhost`, in any case, with or without the root's trailing dot.
fn is_localhost(host: &str) -> bool {
    host.strip_suffix('.')
        .unwrap_or(host)
        .eq_ignore_ascii_case("localhost")
}

/// The [`GuardedHttp`] that `crates/lodestar` hands the adapters (CMP-5g).
///
/// - **Policy:** the SSRF guard's download-client mode: public and private
///   addresses and loopback; never link-local, metadata or reserved. A
///   URL you enter may name a companion on this machine
///   (`http://localhost:8080`, CMP-11's Windows qBittorrent). Loopback and
///   container targets are fixed by this crate; a container name must also
///   resolve to a private or loopback address, as the guard's local-only
///   policy counts them, at resolution and at connect time. A URL you
///   entered is checked by the guard at connect time, its literal before
///   any connection.
/// - **Entered URLs follow the local-only rule** (X-sec-S7-01-04): a
///   request that carries anything (a header, a body or a query) without
///   TLS goes only to the addresses of its name that are local, as
///   resolved and connected, and is refused when there are none. With
///   TLS, or a bare probe, any address the policy allows.
/// - **No redirects:** a 3xx comes back as its status, and its `Location`
///   is never read.
/// - **Bounds:** the request's [`Limits`] cover the whole exchange, from
///   connecting to the last body byte; one byte past the cap fails with
///   [`AdapterError::TooLarge`].
/// - **Nothing kept:** no cookie jar, no proxy, no `Referer`; only the
///   request's own headers and [`PROBE_USER_AGENT`]. The one session cookie
///   a request names is handed back in the answer, for the adapter to send
///   itself (CMP-8b's qBittorrent sign-in).
/// - **One loopback address a port:** a loopback target is tried on
///   `127.0.0.1`, and on `::1` only when nothing listens there and the
///   request is a bare probe (a `GET` with no header, no body and no
///   query).
///   - Once `127.0.0.1` has answered on a port, every later request to
///     that port goes to it alone, for as long as this value lives.
///   - A port a bare probe found on `::1` is remembered as that until
///     `127.0.0.1` answers. Every later request still asks `127.0.0.1`
///     first, and an answer there takes the port for good. While nothing
///     listens there, a request that carries a cookie, a key or a body
///     goes on to `::1`, the address the probe found the companion on.
///   - Before any probe, a request that carries anything stops at
///     `127.0.0.1`.
///   - The memory is this value's own: another `CompanionHttp` starts
///     with none.
/// - **A companion Lodestar runs** (X-cmp-supervisor-bind): a port the
///   supervisor holds a child on ([`Bindings`]) is asked on `127.0.0.1`
///   alone, never on `::1`, and a request that carries anything goes out
///   only while that child is running and was found ready in its current
///   run. Otherwise it's refused before any connection: as
///   [`AdapterError::Starting`] while a start is under way
///   ([`Bindings::starting`]), and as [`AdapterError::NotReady`] otherwise
///   (X-companion-starting-steps).
///   Bare probes still go (they find it ready), to `127.0.0.1` alone; one
///   that finds nothing there gets the same answer.
/// - **`localhost` in a URL you entered** is `127.0.0.1` alone.
/// - **A loopback listener Lodestar doesn't run** (Q19's guided path, and a
///   companion detected or entered on this machine): a request that
///   carries anything goes to a loopback address only when every listener
///   that takes connections there runs under a trusted account: Lodestar's
///   own, the host's administrator (`root` or LocalSystem), or the one
///   approved for that port ([`Approved`]; see [`crate::loopback`]). They
///   are read ahead of any connection, for each loopback address the
///   request may go to: `127.0.0.1` and `::1` for a loopback target, and
///   the loopback address an entered `http` URL names (`localhost` or an
///   address). Another name carries nothing to a loopback address
///   ([`KeepLocal`]). Over TLS, the certificate tells who answers.
///   - Another account, or a companion Lodestar runs on another port:
///     refused with [`LISTENER_UNTRUSTED`].
///   - An account that can't be read, or listeners that can't be: refused
///     with [`LISTENER_UNVERIFIED`].
///   - Nothing listening there: [`AdapterError::Unreachable`], with no
///     connection made.
///
///   Bare probes go to any listener, so detection finds a companion.
///   A managed port keeps the rule above.
pub struct CompanionHttp {
    /// The loopback and container targets, for what carries something:
    /// each new connection's server side is judged ([`SharedGuard`]).
    fixed: GuardedClient,
    /// The same for bare probes, which reach any listener.
    fixed_bare: GuardedClient,
    /// Entered URLs, for what carries something over TLS.
    entered: GuardedClient,
    /// Entered URLs, for bare probes.
    entered_bare: GuardedClient,
    /// `entered` under the local-only policy, keeping only a name's local
    /// addresses: for what carries something without TLS.
    entered_local: GuardedClient,
    /// The ports of companions Lodestar runs, when this client serves the
    /// supervisor too.
    bindings: Option<Arc<Bindings>>,
    /// The loopback address each port's requests go to: `false` once
    /// `127.0.0.1` has answered (for good), `true` while only `::1` has.
    /// At most one entry a port.
    loopback: Mutex<HashMap<u16, bool>>,
    /// The account approved for each port's listeners.
    approved: Option<Arc<Approved>>,
    /// The resolver entered names go through, to tell a name for loopback.
    names: Arc<dyn Resolve>,
    /// Who listens on a port ([`loopback::listening`]).
    seen: Seen,
    /// The check each new connection that may carry something takes, once
    /// connected and ahead of anything being sent.
    guard: Arc<SharedGuard>,
}

/// The [`PeerGuard`] a [`CompanionHttp`]'s connections take, kept in one
/// place so the builder methods reach every client's.
#[derive(Debug)]
struct SharedGuard(RwLock<PeerGuard>);

impl SharedGuard {
    fn get(&self) -> PeerGuard {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn update(&self, f: impl FnOnce(PeerGuard) -> PeerGuard) {
        let mut g = self.0.write().unwrap_or_else(PoisonError::into_inner);
        *g = f(g.clone());
    }

    fn host(&self) -> Vec<IpAddr> {
        self.get().host()
    }
}

impl PeerCheck for SharedGuard {
    fn check(
        &self,
        local: SocketAddr,
        peer: SocketAddr,
        since: std::time::SystemTime,
    ) -> NetFuture<'_, Result<(), ListenerRefusal>> {
        let guard = self.get();
        Box::pin(async move { guard.check(local, peer, since).await })
    }

    fn is_local(&self, ip: IpAddr) -> bool {
        loopback::is_local(ip, &self.host())
    }

    fn listener(&self, addr: SocketAddr) -> NetFuture<'_, Result<(), ListenerRefusal>> {
        let guard = self.get();
        Box::pin(async move { guard.listener(addr).await })
    }

    fn connected(
        &self,
        local: SocketAddr,
        peer: SocketAddr,
        since: std::time::SystemTime,
    ) -> NetFuture<'_, Result<(), ListenerRefusal>> {
        let guard = self.get();
        Box::pin(async move { guard.connected(local, peer, since).await })
    }
}

/// Who listens on a port, as [`loopback::listening`] answers.
type Seen = Arc<dyn Fn(u16) -> Option<Listening> + Send + Sync>;

/// The refusal for a loopback listener that isn't trusted
/// ([`loopback::Verdict::Untrusted`]).
pub const LISTENER_UNTRUSTED: &str = "listener_untrusted";
/// The refusal for an entered `http` name, other than `localhost`, that
/// answers only with loopback addresses: enter it as `localhost`.
pub const LOOPBACK_NAME: &str = "loopback_name";
/// The refusal for a loopback listener that can't be told
/// ([`loopback::Verdict::Unverified`]).
pub const LISTENER_UNVERIFIED: &str = "listener_unverified";

/// What a request must pass at each loopback address for it to connect
/// there: read once, outside the request's own deadline.
enum Gate {
    /// It carries nothing, goes over TLS, or goes nowhere on this
    /// machine's loopback that Lodestar doesn't run.
    Open,
    /// Who listens on the port (`None` when it couldn't be read), and the
    /// listener approved for it.
    Check {
        port: u16,
        seen: Option<Listening>,
        approved: Option<Listener>,
        /// For an entered URL: the loopback address it names.
        entered: Vec<IpAddr>,
    },
    /// A port Lodestar runs: its own rule applies (see [`CompanionHttp`]).
    /// Should the port stop being one of them, nothing that carries
    /// something goes there on this gate.
    Managed,
}

impl Gate {
    /// Whether a request may connect to `to` (a loopback address).
    fn pass(&self, to: IpAddr) -> Result<(), AdapterError> {
        let Gate::Check { seen, approved, .. } = self else {
            return match self {
                Gate::Managed => Err(AdapterError::NotReady),
                _ => Ok(()),
            };
        };
        match loopback::judge(seen.as_ref(), to, approved.as_ref()) {
            Verdict::Trusted => Ok(()),
            Verdict::Nobody => Err(AdapterError::Unreachable),
            Verdict::Untrusted(_) => Err(AdapterError::Refused(LISTENER_UNTRUSTED)),
            Verdict::Unverified => Err(AdapterError::Refused(LISTENER_UNVERIFIED)),
        }
    }

    /// [`Gate::pass`] at the loopback address an entered URL names.
    fn pass_entered(&self) -> Result<(), AdapterError> {
        match self {
            Gate::Check { entered, .. } => entered.iter().try_for_each(|a| self.pass(*a)),
            other => other.pass(IpAddr::from([127, 0, 0, 1])),
        }
    }
}

impl std::fmt::Debug for CompanionHttp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompanionHttp").finish_non_exhaustive()
    }
}

impl CompanionHttp {
    /// With the system resolver.
    pub fn new() -> Result<CompanionHttp, AdapterError> {
        CompanionHttp::with_resolver(Arc::new(SystemResolver))
    }

    /// With another resolver (tests; a resolver must still answer for every
    /// name, and the guard checks each answer).
    pub fn with_resolver(resolver: Arc<dyn Resolve>) -> Result<CompanionHttp, AdapterError> {
        let policy = NetPolicy::download_client();
        let build = |r: Arc<dyn Resolve>| {
            GuardedClient::with_resolver(policy, TIMEOUT_MAX, r)
                .map_err(|_| AdapterError::Protocol("HTTP client"))
        };
        let local = |c: &GuardedClient| {
            c.local_only()
                .map_err(|_| AdapterError::Protocol("HTTP client"))
        };
        let guard = Arc::new(SharedGuard(RwLock::new(PeerGuard::new(Arc::new(
            Approved::new(),
        )))));
        let check = |c: GuardedClient| {
            c.with_peer_check(guard.clone())
                .map_err(|_| AdapterError::Protocol("HTTP client"))
        };
        let unchecked = |c: &GuardedClient| {
            c.without_peer_check()
                .map_err(|_| AdapterError::Protocol("HTTP client"))
        };
        let entered = build(Arc::new(LocalhostIsV4(resolver.clone())))?;
        let keep_local = KeepLocal(Arc::new(LocalhostIsV4(resolver.clone())), guard.clone());
        let names: Arc<dyn Resolve> = Arc::new(LocalhostIsV4(resolver.clone()));
        // The loopback and container targets: this client applies the
        // managed-port rule itself (bare probes while a companion isn't
        // ready included), so the process's loopback gate is off for it alone
        // (X-cmp09-fix-2). Entered URLs keep the gate.
        let fixed = local(&build(Arc::new(LocalOnly(resolver)))?)?.without_loopback_gate();
        Ok(CompanionHttp {
            fixed_bare: unchecked(&fixed)?,
            fixed: check(fixed)?,
            entered_local: check(local(&build(Arc::new(keep_local))?)?)?,
            entered_bare: unchecked(&entered)?,
            entered: check(entered)?,
            bindings: None,
            loopback: Mutex::new(HashMap::new()),
            approved: None,
            names,
            seen: Arc::new(loopback::listening),
            guard,
        })
    }

    /// The same, reading approvals from `approved` (see the type's notes).
    pub fn with_approved(mut self, approved: Arc<Approved>) -> CompanionHttp {
        self.guard.update(|g| g.with_approved(approved.clone()));
        self.approved = Some(approved);
        self
    }

    /// The same, reading who holds a connection's server side from `read`
    /// (by default, [`loopback::peer`]). What it answers is judged the same
    /// way.
    pub fn with_peer(self, read: PeerRead) -> CompanionHttp {
        self.guard.update(|g| g.with_read(read));
        self
    }

    /// The same, reading this machine's interface addresses from `host` (by
    /// default, [`loopback::host_addresses`]).
    pub fn with_host(
        self,
        host: impl Fn() -> Vec<IpAddr> + Send + Sync + 'static,
    ) -> CompanionHttp {
        self.guard.update(|g| g.with_host(host));
        self
    }

    /// The same, reading who listens on a port from `seen` (by default,
    /// [`loopback::listening`]). What it answers is judged the same way.
    pub fn with_listening(
        mut self,
        seen: impl Fn(u16) -> Option<Listening> + Send + Sync + 'static,
    ) -> CompanionHttp {
        self.seen = Arc::new(seen);
        self
    }

    /// Who listens on `port`, read on a blocking thread.
    async fn listening(&self, port: u16) -> Option<Listening> {
        let seen = Arc::clone(&self.seen);
        let run = self.bindings.as_ref().and_then(|b| b.process(port));
        loopback::look(move || seen(port))
            .await
            .map(|s| s.with_run(run))
    }

    /// How a request that carries something to `target` would be received
    /// at this moment: the loopback port it would go to and the [`Verdict`] there.
    /// `None` when no listener check applies (a container target, a port
    /// Lodestar runs, an entered URL over TLS or with no loopback
    /// address). For the guided path, to name the listener while
    /// nothing has been sent.
    pub async fn listener_verdict(&self, target: &Target) -> Option<(u16, Verdict)> {
        let probe = ProbeRequest::new(target, RequestPath::parse("/").ok()?, Limits::PROBE)
            .post(Vec::new());
        let gate = self.gate(&probe).await;
        let verdict = |to: IpAddr| match &gate {
            Gate::Check { seen, approved, .. } => {
                loopback::judge(seen.as_ref(), to, approved.as_ref())
            }
            _ => Verdict::Nobody,
        };
        let v4 = IpAddr::from([127, 0, 0, 1]);
        match (&gate, target) {
            (Gate::Open | Gate::Managed, _) => None,
            (Gate::Check { port, .. }, Target::Loopback(_)) => {
                let at_v4 = verdict(v4);
                let found_v6 = self.loopback_of(*port) == Some(true);
                Some(match at_v4 {
                    Verdict::Nobody if found_v6 => (*port, verdict(Ipv6Addr::LOCALHOST.into())),
                    v => (*port, v),
                })
            }
            (Gate::Check { port, entered, .. }, _) => {
                // The gravest answer among them: what can't be told, then
                // another account, then nothing listening.
                let rank = |v: &Verdict| match v {
                    Verdict::Trusted => 0,
                    Verdict::Nobody => 1,
                    Verdict::Untrusted(_) => 2,
                    Verdict::Unverified => 3,
                };
                let worst = entered.iter().map(|a| verdict(*a)).max_by_key(rank);
                Some((*port, worst.unwrap_or(Verdict::Nobody)))
            }
        }
    }

    /// The [`Gate`] for `request`: open for a bare probe, a container
    /// target, and an entered URL over TLS or that names no loopback
    /// address (`localhost` or a loopback address); [`Gate::Managed`] for a
    /// port Lodestar runs; otherwise who listens on the port.
    async fn gate(&self, request: &ProbeRequest<'_>) -> Gate {
        if bare(request) {
            return Gate::Open;
        }
        let approved = |p: u16| self.approved.as_ref().and_then(|a| a.get(p));
        match request.target {
            Target::Container(..) => Gate::Open,
            Target::Loopback(port) => {
                let p = port.get();
                if self.bindings.as_ref().is_some_and(|b| b.managed(p)) {
                    return Gate::Managed;
                }
                Gate::Check {
                    port: p,
                    seen: self.listening(p).await,
                    approved: approved(p),
                    entered: Vec::new(),
                }
            }
            Target::Entered(base) => {
                let Ok(url) = join(base, &request.path) else {
                    return Gate::Open;
                };
                // TLS checks who answers by its certificate.
                if url.scheme() == "https" {
                    return Gate::Open;
                }
                let Some(port) = url.port_or_known_default() else {
                    return Gate::Open;
                };
                let Some(host) = url.host_str() else {
                    return Gate::Open;
                };
                // A name other than `localhost` never reaches this machine
                // with something to carry ([`KeepLocal`]), so only these
                // are checked, with no lookup.
                let literal = host.trim_start_matches('[').trim_end_matches(']');
                let named = match literal.parse::<IpAddr>() {
                    Ok(a) => Some(a.to_canonical()),
                    Err(_) if is_localhost(host) => Some(IpAddr::from([127, 0, 0, 1])),
                    Err(_) => None,
                };
                let here = self.guard.host();
                let entered: Vec<IpAddr> = named
                    .into_iter()
                    .filter(|a| loopback::is_local(*a, &here))
                    .collect();
                if entered.is_empty() {
                    return Gate::Open;
                }
                Gate::Check {
                    port,
                    seen: self.listening(port).await,
                    approved: approved(port),
                    entered,
                }
            }
        }
    }

    /// The same, serving the supervisor too: the ports in `bindings` are
    /// companions Lodestar runs (see the type's notes). One such client is
    /// shared by every path, so a probe by any of them serves the rest.
    pub fn with_bindings(mut self, bindings: Arc<Bindings>) -> CompanionHttp {
        self.guard.update(|g| g.with_bindings(bindings.clone()));
        self.bindings = Some(bindings);
        self
    }

    async fn once(
        &self,
        client: &GuardedClient,
        url: Url,
        request: &ProbeRequest<'_>,
    ) -> Result<ProbeResponse, AdapterError> {
        let method = match request.method {
            Method::Get => reqwest::Method::GET,
            Method::Post => reqwest::Method::POST,
            Method::Put => reqwest::Method::PUT,
            Method::Delete => reqwest::Method::DELETE,
        };
        let mut req = reqwest::Request::new(method, url);
        *req.timeout_mut() = Some(request.limits.timeout());
        let headers = req.headers_mut();
        headers.insert(USER_AGENT, ReqHeaderValue::from_static(PROBE_USER_AGENT));
        for (name, value) in &request.headers {
            let (name, v) = wire_header(name, value)?;
            headers.append(name, v);
        }
        if let Some(body) = &request.body {
            *req.body_mut() = Some(body.clone().into());
        }
        let cap = request.limits.body_cap();
        let (status, session, body) = async {
            let resp = client.send(req).await?;
            let status = resp.status().as_u16();
            // Only the one cookie the request names is read, and only its
            // value; no other header of the answer is.
            let session = request.session_cookie.and_then(|names| {
                session_cookie(
                    resp.headers()
                        .get_all(SET_COOKIE)
                        .iter()
                        .filter_map(|v| v.to_str().ok()),
                    names,
                )
            });
            Ok::<_, NetError>((status, session, read_limited(resp, cap).await?))
        }
        .await
        .map_err(net_error)?;
        let response = ProbeResponse::new(status, body, &request.limits)?;
        match session {
            Some(value) => response.with_session_cookie(Secret::new(value)),
            None => Ok(response),
        }
    }

    async fn dispatch(
        &self,
        request: &ProbeRequest<'_>,
        gate: &Gate,
    ) -> Result<ProbeResponse, AdapterError> {
        let path = request.path.as_str();
        match request.target {
            Target::Loopback(port) => {
                let p = port.get();
                let url = |v6: bool| {
                    let host = if v6 { "[::1]" } else { "127.0.0.1" };
                    parse(&format!("http://{host}:{p}{path}"))
                };
                // A request that can't be built never tells where the
                // companion listens.
                sendable(request)?;
                // A companion Lodestar runs: `127.0.0.1` alone, and what
                // carries something only to the child that's ready there.
                if let Some(b) = self.bindings.as_ref().filter(|b| b.managed(p)) {
                    if b.ready(p) {
                        return self
                            .once(self.fixed_for(request), url(false)?, request)
                            .await;
                    }
                    // Not ready: still starting while a start is under way,
                    // and otherwise not ready (stopped, removed, failed, or
                    // waiting for you). Only for a managed port, so detection
                    // still reads nothing at an unmanaged one as "not here".
                    let why = not_ready(b, p);
                    // What carries something is refused before it's sent.
                    if !bare(request) {
                        return Err(why);
                    }
                    // A bare probe goes, as before; nothing there yet is why.
                    return match self
                        .once(self.fixed_for(request), url(false)?, request)
                        .await
                    {
                        Err(AdapterError::Unreachable | AdapterError::Timeout) => Err(why),
                        got => got,
                    };
                }
                let remembered = self.loopback_of(p);
                let v4 = IpAddr::from([127, 0, 0, 1]);
                // `127.0.0.1` keeps a port for good.
                if remembered == Some(false) {
                    gate.pass(v4)?;
                    return self
                        .once(self.fixed_for(request), url(false)?, request)
                        .await;
                }
                // Everything asks `127.0.0.1` first. With nothing there, a
                // bare probe goes looking on `::1`, and what carries
                // something follows only where a probe has found the port.
                let look = bare(request) || remembered == Some(true);
                let first = match gate.pass(v4) {
                    Ok(()) => {
                        self.once(self.fixed_for(request), url(false)?, request)
                            .await
                    }
                    Err(e) => Err(e),
                };
                match first {
                    Err(AdapterError::Unreachable) if look => {
                        gate.pass(std::net::Ipv6Addr::LOCALHOST.into())?;
                        let got = self
                            .once(self.fixed_for(request), url(true)?, request)
                            .await;
                        if got.is_ok() && bare(request) {
                            self.remember_loopback(p, true);
                        }
                        got
                    }
                    got => {
                        if listening(&got) {
                            self.remember_loopback(p, false);
                        }
                        got
                    }
                }
            }
            Target::Container(name, port) => {
                let url = parse(&format!("http://{}:{}{path}", name.as_str(), port.get()))?;
                self.once(self.fixed_for(request), url, request).await
            }
            Target::Entered(base) => {
                let url = join(base, &request.path)?;
                let local = stays_local(&url, request);
                let client = match (local, bare(request)) {
                    (true, _) => &self.entered_local,
                    (false, true) => &self.entered_bare,
                    (false, false) => &self.entered,
                };
                gate.pass_entered()?;
                let host = url.host_str().map(str::to_owned);
                let got = self.once(client, url, request).await;
                // A name that answers only with loopback addresses carries
                // nothing there ([`KeepLocal`]): say so, so it's entered
                // as `localhost`.
                match (got, host) {
                    (Err(AdapterError::Unreachable), Some(host)) if local => {
                        Err(match self.names_loopback(&host).await {
                            true => AdapterError::Refused(LOOPBACK_NAME),
                            false => AdapterError::Unreachable,
                        })
                    }
                    (got, _) => got,
                }
            }
        }
    }
}

impl CompanionHttp {
    /// The client for a loopback or container target: the unchecked one for
    /// a bare probe alone, so a connection a probe opened never carries
    /// anything.
    fn fixed_for(&self, request: &ProbeRequest<'_>) -> &GuardedClient {
        if bare(request) {
            &self.fixed_bare
        } else {
            &self.fixed
        }
    }

    /// Whether `host` is a name, other than `localhost`, whose every
    /// address is this machine's own (loopback, or an address on its
    /// interfaces).
    async fn names_loopback(&self, host: &str) -> bool {
        if is_localhost(host)
            || host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .parse::<IpAddr>()
                .is_ok()
        {
            return false;
        }
        let here = self.guard.host();
        match self.names.resolve(host).await {
            Ok(addrs) => !addrs.is_empty() && addrs.iter().all(|a| loopback::is_local(*a, &here)),
            Err(_) => false,
        }
    }

    fn loopback_of(&self, port: u16) -> Option<bool> {
        let map = self.loopback.lock().unwrap_or_else(PoisonError::into_inner);
        map.get(&port).copied()
    }

    /// `127.0.0.1` takes a port for good, over `::1` too; `::1` is
    /// remembered only while nothing is.
    fn remember_loopback(&self, port: u16, v6: bool) {
        let mut map = self.loopback.lock().unwrap_or_else(PoisonError::into_inner);
        if v6 {
            map.entry(port).or_insert(true);
        } else {
            map.insert(port, false);
        }
    }
}

/// A request header as it goes on the wire, marked sensitive if secret.
fn wire_header(
    name: &crate::adapter::HeaderName,
    value: &crate::adapter::HeaderValue,
) -> Result<(reqwest::header::HeaderName, ReqHeaderValue), AdapterError> {
    let name = reqwest::header::HeaderName::from_bytes(name.as_str().as_bytes())
        .map_err(|_| AdapterError::Protocol("header name"))?;
    let mut v = ReqHeaderValue::from_bytes(value.expose().as_bytes())
        .map_err(|_| AdapterError::Protocol("header value"))?;
    v.set_sensitive(value.is_secret());
    Ok((name, v))
}

/// Whether every header of `request` can go on the wire: what
/// [`CompanionHttp::once`] would refuse before it connects.
fn sendable(request: &ProbeRequest<'_>) -> Result<(), AdapterError> {
    request
        .headers
        .iter()
        .try_for_each(|(name, value)| wire_header(name, value).map(drop))
}

/// A probe that carries nothing: no header (so no cookie and no key), no
/// body and no query. [`ProbeRequest::new`] with a plain path builds
/// exactly this.
fn bare(request: &ProbeRequest<'_>) -> bool {
    matches!(request.method, Method::Get)
        && request.headers.is_empty()
        && request.body.is_none()
        && !request.path.as_str().contains('?')
}

/// Whether `request` to `url` follows the local-only rule: it carries
/// something, and not over TLS.
fn stays_local(url: &Url, request: &ProbeRequest<'_>) -> bool {
    url.scheme() != "https" && !bare(request)
}

/// Why a managed port that isn't ready is refused: still starting while a
/// start is under way ([`Bindings::starting`]), and otherwise not ready.
fn not_ready(b: &Bindings, port: u16) -> AdapterError {
    if b.starting(port) {
        AdapterError::Starting
    } else {
        AdapterError::NotReady
    }
}

/// Whether the outcome shows something accepted the connection: an answer,
/// or a failure that can only follow one.
fn listening(got: &Result<ProbeResponse, AdapterError>) -> bool {
    !matches!(
        got,
        Err(AdapterError::Unreachable
            | AdapterError::NotReady
            | AdapterError::Starting
            | AdapterError::Timeout
            | AdapterError::Blocked)
    )
}

impl GuardedHttp for CompanionHttp {
    fn listener_verdict<'a>(&'a self, target: &'a Target) -> BoxFuture<'a, Option<(u16, Verdict)>> {
        Box::pin(CompanionHttp::listener_verdict(self, target))
    }

    fn send<'a>(
        &'a self,
        request: ProbeRequest<'a>,
    ) -> BoxFuture<'a, Result<ProbeResponse, AdapterError>> {
        Box::pin(async move {
            // Who listens is read first, outside the exchange's deadline:
            // `/proc` on Linux; on Windows, PowerShell, which its own call
            // bounds at 30 s.
            let gate = self.gate(&request).await;
            // One deadline for everything, both loopback families and the
            // whole body included, so a slow drip can't outlast it.
            // Past the deadline at a managed port that isn't ready, the
            // answer is the same as a probe that found nothing there.
            tokio::time::timeout(request.limits.timeout(), self.dispatch(&request, &gate))
                .await
                .unwrap_or_else(|_| {
                    Err(match (request.target, self.bindings.as_deref()) {
                        (Target::Loopback(port), Some(b))
                            if b.managed(port.get()) && !b.ready(port.get()) =>
                        {
                            not_ready(b, port.get())
                        }
                        _ => AdapterError::Timeout,
                    })
                })
        })
    }
}

/// The `name=value` of the first `Set-Cookie` whose name one of `names`
/// matches and whose value passes [`cookie_value_ok`]; attributes after
/// `;` are ignored. Cookies that fail are passed over, never returned.
fn session_cookie<'a>(
    headers: impl Iterator<Item = &'a str>,
    names: &[CookieName],
) -> Option<String> {
    headers
        .filter_map(|h| h.split(';').next())
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(n, v)| names.iter().any(|c| c.matches(n)) && cookie_value_ok(v))
        .map(|(n, v)| format!("{n}={v}"))
}

fn parse(s: &str) -> Result<Url, AdapterError> {
    Url::parse(s).map_err(|_| AdapterError::Protocol("URL"))
}

/// An entered base URL with a request path joined to it. Both follow
/// grammars that keep the result on the entered host: no query or
/// fragment in the base, no `//`, `.` or `..` in either.
fn join(base: &EnteredUrl, path: &RequestPath) -> Result<Url, AdapterError> {
    parse(&format!(
        "{}{}",
        base.as_str().trim_end_matches('/'),
        path.as_str()
    ))
}

/// A guard error as an adapter error, keeping nothing but the class.
fn net_error(e: NetError) -> AdapterError {
    match e {
        NetError::Blocked(_) => AdapterError::Blocked,
        NetError::Resolve | NetError::Connect | NetError::Certificate => AdapterError::Unreachable,
        NetError::NotReady => AdapterError::NotReady,
        NetError::Listener(why) => AdapterError::Refused(why.code()),
        NetError::Timeout => AdapterError::Timeout,
        NetError::TooLarge => AdapterError::TooLarge,
        NetError::InvalidUrl(_) => AdapterError::Protocol("URL"),
        NetError::Redirect | NetError::Http => AdapterError::Protocol("HTTP exchange"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lodestar_integrations::net::AddrClass;

    /// Which entered requests follow the local-only rule.
    #[test]
    fn entered_requests_that_carry_something_follow_the_local_only_rule() {
        let t = Target::Loopback(crate::inputs::PortNumber::new(8080).unwrap());
        let new = || ProbeRequest::new(&t, RequestPath::parse("/x").unwrap(), Limits::PROBE);
        let http = Url::parse("http://h.example/x").unwrap();
        let https = Url::parse("https://h.example/x").unwrap();
        let carrying = || {
            new().header(
                crate::adapter::HeaderName::new("X-Api-Key").unwrap(),
                crate::adapter::HeaderValue::plain("v").unwrap(),
            )
        };
        assert!(stays_local(&http, &carrying()));
        assert!(stays_local(&http, &new().post(b"x".to_vec())));
        assert!(!stays_local(&http, &new()));
        assert!(!stays_local(&https, &carrying()));
        assert!(!stays_local(&https, &new().post(b"x".to_vec())));
    }

    /// A resolver that answers every name with one address.
    struct One(IpAddr);
    impl Resolve for One {
        fn resolve<'a>(&'a self, _: &'a str) -> NetFuture<'a, io::Result<Vec<IpAddr>>> {
            let ip = self.0;
            Box::pin(async move { Ok(vec![ip]) })
        }
    }

    /// A resolver that answers every name with these addresses.
    struct Many(Vec<IpAddr>);
    impl Resolve for Many {
        fn resolve<'a>(&'a self, _: &'a str) -> NetFuture<'a, io::Result<Vec<IpAddr>>> {
            let ips = self.0.clone();
            Box::pin(async move { Ok(ips) })
        }
    }

    /// What carries something over `http` reaches loopback by `localhost`
    /// or an address alone: another name's loopback answers are set aside,
    /// and a name with nothing else doesn't resolve.
    #[test]
    fn only_localhost_names_loopback_for_what_carries_something() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        // This machine's one other address is 10.0.0.9.
        let guard = Arc::new(SharedGuard(RwLock::new(
            PeerGuard::new(Arc::new(Approved::new())).with_host(move || vec![ip("10.0.0.9")]),
        )));
        let keep = |ips: &[&str], host: &str| {
            let r = KeepLocal(
                Arc::new(LocalhostIsV4(Arc::new(Many(
                    ips.iter().map(|s| ip(s)).collect(),
                )))),
                guard.clone(),
            );
            rt.block_on(r.resolve(host)).ok()
        };
        assert_eq!(keep(&["::1"], "localhost"), Some(vec![ip("127.0.0.1")]));
        assert_eq!(keep(&["::1"], "LocalHost."), Some(vec![ip("127.0.0.1")]));
        for loops in [
            &["127.0.0.1"][..],
            &["127.0.1.1"],
            &["::1"],
            &["::ffff:127.0.0.1"],
        ] {
            assert_eq!(keep(loops, "box.lan"), None, "{loops:?}");
        }
        assert_eq!(
            keep(&["127.0.1.1", "10.0.0.5"], "box.lan"),
            Some(vec![ip("10.0.0.5")])
        );
        assert_eq!(
            keep(&["10.0.0.5", "2606:2800:220:1::1"], "box.lan"),
            Some(vec![ip("10.0.0.5")])
        );
        // This machine's own addresses are set aside the same way.
        assert_eq!(keep(&["10.0.0.9"], "box.lan"), None);
        assert_eq!(keep(&["::ffff:10.0.0.9"], "box.lan"), None);
        assert_eq!(
            keep(&["10.0.0.9", "10.0.0.5"], "box.lan"),
            Some(vec![ip("10.0.0.5")])
        );
    }

    /// Whether a container name that resolves to `ip` is accepted.
    fn accepted(ip: IpAddr) -> bool {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        rt.block_on(LocalOnly(Arc::new(One(ip))).resolve("qbittorrent"))
            .is_ok()
    }

    #[test]
    fn container_names_resolve_to_loopback_and_private_addresses() {
        for ip in ["127.0.0.1", "172.17.0.2", "10.0.0.2", "::1"] {
            assert!(accepted(ip.parse().unwrap()), "{ip}");
        }
        assert!(!accepted("8.8.8.8".parse().unwrap()));
    }

    /// The IANA IPv6 special-purpose address registry's blocks, with the
    /// address architecture's other ranges (global unicast, site-local,
    /// multicast), as (prefix, length).
    const V6_BLOCKS: [(u128, u32); 28] = [
        (0, 128),
        (1, 128),
        (0xffff_0000_0000, 96),
        (0x0064_ff9b << 96, 96),
        ((0x0064_ff9b_0001u128) << 80, 48),
        (0x0100 << 112, 64),
        ((0x0100_0000_0000_0001u128) << 64, 64),
        (0x2001 << 112, 23),
        (0x2001 << 112, 32),
        (((0x2001_0001u128) << 96) | 1, 128),
        (((0x2001_0001u128) << 96) | 2, 128),
        (((0x2001_0001u128) << 96) | 3, 128),
        ((0x2001_0002u128) << 96, 48),
        ((0x2001_0003u128) << 96, 32),
        ((0x2001_0004_0112u128) << 80, 48),
        ((0x2001_0010u128) << 96, 28),
        ((0x2001_0020u128) << 96, 28),
        ((0x2001_0030u128) << 96, 28),
        ((0x2001_0db8u128) << 96, 32),
        (0x2002 << 112, 16),
        ((0x2620_004f_8000u128) << 80, 48),
        (0x3fff << 112, 20),
        (0x5f00 << 112, 16),
        (0xfc00 << 112, 7),
        (0xfe80 << 112, 10),
        (0xfec0 << 112, 10),
        (0xff00 << 112, 8),
        (0x2000 << 112, 3),
    ];

    /// An IPv4 address: any, or one the local-only policy counts as local.
    fn any_v4() -> impl proptest::strategy::Strategy<Value = [u8; 4]> {
        use proptest::prelude::*;
        prop_oneof![
            any::<[u8; 4]>(),
            any::<[u8; 3]>().prop_map(|[a, b, c]| [10, a, b, c]),
            (16u8..32, any::<[u8; 2]>()).prop_map(|(b, [c, d])| [172, b, c, d]),
            any::<[u8; 2]>().prop_map(|[c, d]| [192, 168, c, d]),
            any::<[u8; 3]>().prop_map(|[a, b, c]| [127, a, b, c]),
        ]
    }

    /// An IPv6 address in one of [`V6_BLOCKS`]: the rest of its bits
    /// random or zero, with an IPv4 address at any 16-bit boundary or none.
    fn any_v6() -> impl proptest::strategy::Strategy<Value = std::net::Ipv6Addr> {
        use proptest::prelude::*;
        (
            0..V6_BLOCKS.len(),
            any::<u128>(),
            any::<bool>(),
            proptest::option::of((any_v4(), 0u32..7)),
        )
            .prop_map(|(block, bits, zero, v4)| {
                let (prefix, len) = V6_BLOCKS[block];
                let mut addr = if zero { 0 } else { bits };
                if let Some((v4, at)) = v4 {
                    let shift = at * 16;
                    addr &= !(u128::from(u32::MAX) << shift);
                    addr |= u128::from(u32::from_be_bytes(v4)) << shift;
                }
                let mask = u128::MAX.checked_shl(128 - len).unwrap_or(0);
                std::net::Ipv6Addr::from((addr & !mask) | (prefix & mask))
            })
    }

    proptest::proptest! {
        /// A container name resolves only to what the local-only policy
        /// allows, whatever the address.
        #[test]
        fn container_names_resolve_only_as_the_local_only_policy_allows(
            v4 in any_v4(),
            v6 in any_v6(),
            form in 0usize..3,
        ) {
            let ip = match form {
                0 => IpAddr::from(v4),
                1 => IpAddr::from(std::net::Ipv4Addr::from(v4).to_ipv6_mapped()),
                _ => IpAddr::from(v6),
            };
            let policy = NetPolicy::download_client().local_only();
            proptest::prop_assert_eq!(accepted(ip), policy.check(ip).is_ok(), "{}", ip);
        }
    }

    /// Only [`ProbeRequest::new`]'s request is bare: anything that could
    /// carry a key, a cookie or a password isn't, whatever its values.
    #[test]
    fn only_a_request_that_carries_nothing_is_bare() {
        let t = Target::Loopback(crate::inputs::PortNumber::new(8080).unwrap());
        let new = || ProbeRequest::new(&t, RequestPath::parse("/x").unwrap(), Limits::PROBE);
        assert!(bare(&new()));
        assert!(bare(&new().session_cookie(&[])));
        let name = crate::adapter::HeaderName::new("X-Api-Key").unwrap();
        let plain = crate::adapter::HeaderValue::plain("v").unwrap();
        let secret = crate::adapter::HeaderValue::secret(Secret::new("k")).unwrap();
        assert!(!bare(&new().header(name, plain)));
        assert!(!bare(&new().header(name, secret)));
        assert!(!bare(&new().post(Vec::new())));
        assert!(!bare(&new().put(b"{}".to_vec())));
        let query = RequestPath::parse("/x?apikey=k").unwrap();
        assert!(!bare(&ProbeRequest::new(&t, query, Limits::PROBE)));
    }

    /// `127.0.0.1` keeps a port for good and takes one remembered as `::1`;
    /// ports don't mix.
    #[test]
    fn ipv4_loopback_keeps_a_port_and_takes_one_from_ipv6() {
        let http = CompanionHttp::new().unwrap();
        assert_eq!(http.loopback_of(8080), None);
        http.remember_loopback(8080, false);
        http.remember_loopback(8080, true);
        assert_eq!(http.loopback_of(8080), Some(false), "kept for good");
        http.remember_loopback(9696, true);
        assert_eq!(http.loopback_of(9696), Some(true));
        http.remember_loopback(9696, false);
        assert_eq!(http.loopback_of(9696), Some(false), "127.0.0.1 takes it");
        http.remember_loopback(9696, true);
        assert_eq!(http.loopback_of(9696), Some(false));
        assert_eq!(http.loopback_of(8081), None);
    }

    /// An answer, or a failure that only an answer can cause, shows a
    /// listener; a refusal, a timeout or the guard's refusal doesn't.
    #[test]
    fn only_an_exchange_shows_a_listener() {
        for e in [
            AdapterError::Unreachable,
            AdapterError::NotReady,
            AdapterError::Starting,
            AdapterError::Timeout,
            AdapterError::Blocked,
        ] {
            assert!(!listening(&Err(e)));
        }
        for e in [AdapterError::TooLarge, AdapterError::Protocol("x")] {
            assert!(listening(&Err(e)));
        }
        let ok = ProbeResponse::new(200, Vec::new(), &Limits::PROBE);
        assert!(listening(&ok));
    }

    #[test]
    fn entered_urls_join_on_the_same_host() {
        let p = RequestPath::parse("/ping").unwrap();
        for (base, want) in [
            ("http://10.0.0.2:9696", "http://10.0.0.2:9696/ping"),
            ("http://10.0.0.2:9696/", "http://10.0.0.2:9696/ping"),
            ("HTTPS://Box/prowlarr/", "https://box/prowlarr/ping"),
            ("http://[fd00::1]:8080/a", "http://[fd00::1]:8080/a/ping"),
        ] {
            let u = join(&EnteredUrl::parse(base).unwrap(), &p).unwrap();
            assert_eq!(u.as_str(), want);
        }
    }

    #[test]
    fn only_the_named_session_cookie_is_read() {
        const NAMES: &[CookieName] = &[
            match CookieName::new("SID") {
                Some(c) => c,
                None => panic!(),
            },
            match CookieName::numbered("QBT_SID_") {
                Some(c) => c,
                None => panic!(),
            },
        ];
        let pick = |hs: &[&str]| session_cookie(hs.iter().copied(), NAMES);
        assert_eq!(
            pick(&["SID=abc123; HttpOnly; path=/"]),
            Some("SID=abc123".into())
        );
        assert_eq!(pick(&["X=1", "SID=b"]), Some("SID=b".into()));
        assert_eq!(pick(&["QBT_SID_8080=a"]), Some("QBT_SID_8080=a".into()));
        for none in [
            &["QBT_SID_=a"][..],
            &["QBT_SID_123456=a"],
            &["QBT_SID_80x=a"],
            &["sid=a"],
            &["SID="],
            &["SID=a,b=c"],
            &[],
        ] {
            assert_eq!(pick(none), None, "{none:?}");
        }
        assert_eq!(pick(&["SID=a b", "SID=ok"]), Some("SID=ok".into()));
        assert_eq!(pick(&[&format!("SID={}", "a".repeat(513))]), None);
    }

    mod cookie_props {
        use super::*;
        use proptest::prelude::*;

        const NAMES: &[CookieName] = &[
            match CookieName::new("SID") {
                Some(c) => c,
                None => panic!(),
            },
            match CookieName::numbered("QBT_SID_") {
                Some(c) => c,
                None => panic!(),
            },
        ];

        fn header() -> impl Strategy<Value = String> {
            prop_oneof![
                any::<String>(),
                "[ -~]{0,80}",
                "(SID|QBT_SID_[0-9]{0,7}|sid|X)=[ -~]{0,40}(; [a-zA-Z=/]{0,20}){0,3}",
            ]
        }

        proptest! {
            /// Any list of headers: no panic, and anything handed back is
            /// a matching name with a value that may be sent back.
            #[test]
            fn never_panics_and_returns_only_safe_pairs(
                headers in proptest::collection::vec(header(), 0..6)
            ) {
                if let Some(pair) = session_cookie(headers.iter().map(String::as_str), NAMES) {
                    let (n, v) = pair.split_once('=').unwrap();
                    prop_assert!(NAMES.iter().any(|c| c.matches(n)));
                    prop_assert!(cookie_value_ok(v));
                    prop_assert!(ProbeResponse::new(200, Vec::new(), &Limits::PROBE)
                        .unwrap()
                        .with_session_cookie(Secret::new(pair.clone()))
                        .is_ok());
                }
            }

            /// A well-formed cookie with attributes round-trips.
            #[test]
            fn well_formed_cookies_round_trip(
                port in 1u32..=65535,
                numbered: bool,
                value in "[A-Za-z0-9_.+/=%:-]{1,64}",
                attrs in "(; (HttpOnly|path=/|SameSite=Strict)){0,3}",
            ) {
                let name = if numbered { format!("QBT_SID_{port}") } else { "SID".to_owned() };
                let header = format!("{name}={value}{attrs}");
                prop_assert_eq!(
                    session_cookie(std::iter::once(header.as_str()), NAMES),
                    Some(format!("{name}={value}"))
                );
            }
        }
    }

    #[test]
    fn guard_errors_keep_only_the_class() {
        assert_eq!(
            net_error(NetError::Blocked(AddrClass::Metadata)),
            AdapterError::Blocked
        );
        assert_eq!(net_error(NetError::Connect), AdapterError::Unreachable);
        assert_eq!(net_error(NetError::Resolve), AdapterError::Unreachable);
        // Not ready is its own error, never unreachable.
        assert_eq!(net_error(NetError::NotReady), AdapterError::NotReady);
        assert_eq!(net_error(NetError::Timeout), AdapterError::Timeout);
        assert_eq!(net_error(NetError::TooLarge), AdapterError::TooLarge);
        assert!(matches!(
            net_error(NetError::Redirect),
            AdapterError::Protocol(_)
        ));
    }

    #[test]
    fn health_and_detection_read_errors_the_same_way() {
        assert_eq!(health_of(AdapterError::Blocked), HealthStatus::Unreachable);
        assert_eq!(health_of(AdapterError::Timeout), HealthStatus::Unreachable);
        assert_eq!(health_of(AdapterError::NotReady), HealthStatus::Unreachable);
        assert_eq!(health_of(AdapterError::Starting), HealthStatus::Unreachable);
        assert_eq!(health_of(AdapterError::TooLarge), HealthStatus::Unhealthy);
        let lo = Target::Loopback(crate::inputs::PortNumber::new(8080).unwrap());
        let entered = Target::Entered(EnteredUrl::parse("http://10.0.0.2").unwrap());
        assert_eq!(not_found_or(AdapterError::Unreachable, &entered), Ok(None));
        assert_eq!(not_found_or(AdapterError::Timeout, &lo), Ok(None));
        assert_eq!(
            not_found_or(AdapterError::Timeout, &entered),
            Err(AdapterError::Timeout)
        );
        assert_eq!(
            not_found_or(AdapterError::Blocked, &lo),
            Err(AdapterError::Blocked)
        );
        // Still starting at a fixed target is said, not read as "not here".
        assert_eq!(
            not_found_or(AdapterError::Starting, &lo),
            Err(AdapterError::Starting)
        );
        // Not ready is said, not read as "not here".
        assert_eq!(
            not_found_or(AdapterError::NotReady, &entered),
            Err(AdapterError::NotReady)
        );
    }

    #[test]
    fn every_registered_adapter_is_in_the_catalogue() {
        let c = crate::builtin().unwrap();
        for id in ADAPTERS {
            let id = &c.get(id).unwrap().id;
            assert_eq!(detector(id).unwrap().companion(), id);
            assert_eq!(health(id).unwrap().companion(), id);
        }
        // Health asks the path the catalogue names, where it names one.
        let path = |id: &str| c.get(id).unwrap().health.as_ref().map(|h| h.path.as_str());
        assert_eq!(path(qbittorrent::ID), Some(qbittorrent::VERSION_PATH));
        assert_eq!(path(prowlarr::ID), Some(prowlarr::PING_PATH));
        assert_eq!(path(gluetun::ID), None);
        assert_eq!(path(flaresolverr::ID), Some(flaresolverr::HEALTH_PATH));
        // FlareSolverr has adapters, but no default probe (Q21).
        let fs = &c.get(flaresolverr::ID).unwrap().id;
        assert_eq!(detector(fs).unwrap().companion(), fs);
        assert_eq!(health(fs).unwrap().companion(), fs);
        assert!(!ADAPTERS.contains(&flaresolverr::ID));
        assert!(
            auto_probes(c, Runtime::Container)
                .iter()
                .all(|(id, _)| id.as_str() != flaresolverr::ID)
        );
        let other = CompanionId::parse("jackett").unwrap();
        assert!(detector(&other).is_none() && health(&other).is_none());
    }
}
