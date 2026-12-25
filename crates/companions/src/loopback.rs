//! Who listens on a loopback port that Lodestar doesn't run, and whether a
//! request that carries something may go there.
//!
//! A companion you run yourself on this machine (Q19's guided path, or one
//! detected or entered on loopback) is reached at a loopback address and
//! port. A request that carries a credential goes to such an address only
//! once the listeners that take connections there are read ([`listening`])
//! and judged ([`judge`]):
//! - **Trusted:** every such listener runs under Lodestar's own account,
//!   the host's administrator (`root` or LocalSystem, which can already
//!   read everything Lodestar keeps), or the one [`Listener`] you approved
//!   for that port ([`Approved`]).
//!   On Linux, a companion Lodestar runs is under that account too, and
//!   isn't trusted for it ([`Kin`]): only the one that runs on that port
//!   is, there ([`Listening::with_run`]).
//! - **Untrusted:** at least one runs under another account, or is a
//!   companion's. The one other listener, when there is exactly one, is
//!   named, so you can approve it; a companion's never is.
//! - **Unverified:** a listener's account can't be read, nor (on Windows)
//!   a program path to approve in its place, or whether it's a companion's
//!   can't be told. Nothing is offered to approve.
//! - **Nobody:** nothing listens there.
//!
//! Approval is never automatic: [`Approved`] holds only what the caller
//! records, per port.
//!
//! **Where the accounts come from:**
//! - **Linux:** the `uid` column of `/proc/net/tcp` and `tcp6`, which the
//!   kernel fills in for every socket and shows to every user. For one
//!   under Lodestar's own account, the process that has the socket open,
//!   by its inode ([`crate::supervise::listener`]).
//! - **Windows:** a port whose every listener `netstat -ano` shows in this
//!   process is this process's account. Otherwise each listener's owning
//!   process, from `Get-NetTCPConnection`, then its owner SID from `Win32_Process`'s
//!   `GetOwnerSid`. Where the SID can't be read, its executable path, from
//!   `Win32_Process`, kept only when it resolves to itself
//!   ([`program_installed`]).
//! - **Anywhere else:** it can't be told ([`listening`] is `None`).
//!
//! Where the account can't be read, an approval holds for that run of the
//! program: its process id and creation time. A listener owned by Windows'
//! System process (process id 4, HTTP.sys) can't be told.
//!
//! **After connecting** ([`peer`], [`PeerGuard`]): the same judgment is
//! made of the socket on the server side of one connection, from its two
//! ends, ahead of anything being sent on it. On Linux, the connection and
//! the listener at its address both have to be trusted; they're read in one
//! go. The account comes from the same places: the connection's and the
//! listener's rows in `/proc/net/tcp` on Linux; on Windows,
//! its owning process from `netstat -ano`'s row for that pair, then that
//! process's owner SID (or program) through one PowerShell call by
//! process id, with none for a process of Lodestar's own.
//!
//! **This machine's own addresses** ([`is_local`]): loopback and every
//! address on the host's interfaces. A request to one of them reaches a
//! listener on this machine, so it's judged the same way.
//!
//! Every function here that reads the system blocks: call it from a
//! blocking thread.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use lodestar_integrations::BoxFuture;
use lodestar_integrations::net::{ListenerRefusal, PeerCheck};
use tokio::sync::Semaphore;

use crate::supervise::bind::Bindings;
pub use crate::supervise::listener::Kin;

/// The account a process runs under.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Account {
    /// A Unix user id.
    Uid(u32),
    /// A Windows security identifier, in its `S-1-…` string form.
    Sid(String),
}

/// LocalSystem's SID.
const LOCAL_SYSTEM: &str = "S-1-5-18";
/// The longest SID string read: `S-1-` and up to 15 sub-authorities.
const SID_MAX: usize = 184;
/// Windows' System process, which owns HTTP.sys's listeners.
const SYSTEM_PID: u32 = 4;
/// The longest program path or account name kept, in bytes.
const TEXT_MAX: usize = 1024;

impl Account {
    /// The host's administrator: `root`, or LocalSystem.
    pub fn privileged(&self) -> bool {
        match self {
            Account::Uid(u) => *u == 0,
            Account::Sid(s) => s == LOCAL_SYSTEM,
        }
    }

    /// Its id as text: the uid's digits, or the SID string.
    pub fn id(&self) -> String {
        match self {
            Account::Uid(u) => u.to_string(),
            Account::Sid(s) => s.clone(),
        }
    }

    /// An id as [`Account::id`] writes it: digits alone are a uid, and a
    /// SID is `S-1-` and decimal fields. Anything else is `None`.
    pub fn parse_id(s: &str) -> Option<Account> {
        if !s.is_empty() && s.len() <= 10 && s.bytes().all(|b| b.is_ascii_digit()) {
            return s.parse().ok().map(Account::Uid);
        }
        let rest = s.strip_prefix("S-1-")?;
        let fields_ok = rest
            .split('-')
            .all(|f| !f.is_empty() && f.len() <= 15 && f.bytes().all(|b| b.is_ascii_digit()));
        (s.len() <= SID_MAX && fields_ok).then(|| Account::Sid(s.to_owned()))
    }
}

/// What can be approved for a port: an account, or, on Windows where the
/// owner can't be read, one run of a program.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Listener {
    Account(Account),
    Program(Program),
}

/// One run of a program: its path, its process id, when that process was
/// created and the session it runs in. A new run of the same program is
/// another [`Program`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Program {
    pub path: String,
    pub pid: u32,
    /// Its creation time, in Windows' 100 ns ticks since 0001-01-01 UTC.
    pub created: u64,
    /// The Windows session it runs in.
    pub session: u32,
}

impl Program {
    /// Its creation time as RFC 3339 UTC, to the second.
    pub fn started(&self) -> String {
        rfc3339_from_ticks(self.created)
    }
}

/// Windows ticks (100 ns since 0001-01-01 UTC) as RFC 3339 UTC, to the
/// second. Ticks ahead of 1970 read as 1970-01-01.
fn rfc3339_from_ticks(ticks: u64) -> String {
    const UNIX_EPOCH_SECS: u64 = 62_135_596_800;
    let secs = (ticks / 10_000_000).saturating_sub(UNIX_EPOCH_SECS);
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Days to a civil date (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

impl Listener {
    /// `account` or `program`.
    pub fn kind(&self) -> &'static str {
        match self {
            Listener::Account(_) => "account",
            Listener::Program(_) => "program",
        }
    }

    /// The account's id, or the program's run as
    /// `<pid>:<created>:<session>:<path>`.
    pub fn id(&self) -> String {
        match self {
            Listener::Account(a) => a.id(),
            Listener::Program(p) => {
                format!("{}:{}:{}:{}", p.pid, p.created, p.session, p.path)
            }
        }
    }

    /// A listener from [`Listener::kind`] and [`Listener::id`]. `None` for
    /// an unknown kind, an id that doesn't parse, or a path that's empty,
    /// past the length kept or holding a control character.
    pub fn parse(kind: &str, id: &str) -> Option<Listener> {
        match kind {
            "account" => Account::parse_id(id).map(Listener::Account),
            "program" => {
                let mut f = id.splitn(4, ':');
                let pid = digits(f.next()?)?.try_into().ok()?;
                let created = digits(f.next()?)?;
                let session = digits(f.next()?)?.try_into().ok()?;
                let path = f.next()?;
                (!path.is_empty() && text_ok(path)).then(|| {
                    Listener::Program(Program {
                        path: path.to_owned(),
                        pid,
                        created,
                        session,
                    })
                })
            }
            _ => None,
        }
    }

    /// What to show for it: the program's path; nothing for an account,
    /// whose name is looked up ([`account_name`]).
    pub fn shown(&self) -> Option<String> {
        match self {
            Listener::Account(_) => None,
            Listener::Program(p) => Some(p.path.clone()),
        }
    }
}

/// Plain decimal digits, as a number.
fn digits(s: &str) -> Option<u64> {
    (!s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

/// One listener on a port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    /// The address it's bound to.
    pub bound: IpAddr,
    /// The account it runs under, where that could be read.
    pub account: Option<Account>,
    /// Its program's run, read only where the account couldn't be.
    pub program: Option<Program>,
    /// Whether it's a companion Lodestar runs, read only for one under
    /// Lodestar's own account.
    pub kin: Kin,
}

/// Every listener on a port, and the account this process runs under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listening {
    pub own: Account,
    pub holders: Vec<Holder>,
    /// The active console session, where it could be read (Windows only).
    pub console: Option<u32>,
}

impl Listening {
    /// The same on the port of the companion whose process is `run`: its
    /// own listener there is what's meant to answer.
    pub fn with_run(mut self, run: Option<u32>) -> Listening {
        for h in &mut self.holders {
            if run.is_some_and(|pid| h.kin == Kin::Child(pid)) {
                h.kin = Kin::Apart;
            }
        }
        self
    }
}

/// Whether `ip` is a loopback address as the network guard classifies it
/// (`lodestar_integrations::net::classify`): `127.0.0.0/8` and `::1`, and
/// their IPv4-mapped, IPv4-compatible, NAT64 and 6to4 forms.
pub fn is_loopback(ip: IpAddr) -> bool {
    use lodestar_integrations::net::{AddrClass, classify};
    classify(ip.to_canonical()) == AddrClass::Loopback || classify(ip) == AddrClass::Loopback
}

/// Whether a listener bound to `bound` takes connections to `to`: the
/// same address, its family's wildcard, or for an IPv4 `to`, an IPv6
/// wildcard. Either may be IPv4 in its mapped form. A dual-stack socket's
/// v6-only flag can't be seen, so an IPv6 wildcard counts.
pub fn takes(bound: IpAddr, to: IpAddr) -> bool {
    match (bound.to_canonical(), to.to_canonical()) {
        (IpAddr::V4(b), IpAddr::V4(t)) => b == t || b.is_unspecified(),
        (IpAddr::V6(b), IpAddr::V4(_)) => b.is_unspecified(),
        (IpAddr::V6(b), IpAddr::V6(t)) => b == t || b.is_unspecified(),
        (IpAddr::V4(_), IpAddr::V6(_)) => false,
    }
}

/// How a request to one loopback address would be received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Every listener there is trusted.
    Trusted,
    /// Nothing listens there.
    Nobody,
    /// A listener there isn't trusted: the one to approve, when exactly
    /// one listener is, and `None` when several are, or one is a
    /// companion's.
    Untrusted(Option<Listener>),
    /// The listeners couldn't be read, or one's account (or program) can't
    /// be, or whether it's a companion's can't be told.
    Unverified,
}

/// The [`Verdict`] for a request to `to`, given who listens on its port
/// (`None` when that couldn't be read) and the listener approved for it.
pub fn judge(seen: Option<&Listening>, to: IpAddr, approved: Option<&Listener>) -> Verdict {
    let Some(seen) = seen else {
        return Verdict::Unverified;
    };
    let mut any = false;
    let mut companion = false;
    let mut others: Vec<Listener> = Vec::new();
    for h in seen.holders.iter().filter(|h| takes(h.bound, to)) {
        any = true;
        let who = match (&h.account, &h.program) {
            (Some(a), _) if a == &seen.own => match h.kin {
                Kin::Apart => continue,
                // Never one to approve: that would be Lodestar's own account.
                Kin::Child(_) => {
                    companion = true;
                    continue;
                }
                Kin::Unknown => return Verdict::Unverified,
            },
            (Some(a), _) if a.privileged() => continue,
            (Some(a), _) => Listener::Account(a.clone()),
            // A program stands in for its account only in the active
            // console session.
            (None, Some(p)) if seen.console == Some(p.session) => Listener::Program(p.clone()),
            (None, Some(_)) => return Verdict::Unverified,
            (None, None) => return Verdict::Unverified,
        };
        if approved == Some(&who) {
            continue;
        }
        if !others.contains(&who) {
            others.push(who);
        }
    }
    match (any, others.len()) {
        (false, _) => Verdict::Nobody,
        _ if companion => Verdict::Untrusted(None),
        (true, 0) => Verdict::Trusted,
        (true, 1) => Verdict::Untrusted(others.pop()),
        (true, _) => Verdict::Untrusted(None),
    }
}

/// How many looks at who listens run at once, across every client, and how
/// long another waits for its turn.
const LOOKS: usize = 4;
const TURN: Duration = Duration::from_secs(2);

/// Runs `f`, a look at who listens, on a blocking thread, on Linux a few
/// at a time. `None`, which is judged as unverified, when it can't tell or
/// its turn doesn't come. Windows' looks have no such cap: each waits on
/// other programs, not on `/proc`, for longer than [`TURN`] at times.
pub(crate) async fn look<T: Send + 'static>(
    f: impl FnOnce() -> Option<T> + Send + 'static,
) -> Option<T> {
    static AT_ONCE: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(LOOKS)));
    if cfg!(target_os = "linux") {
        look_in(&AT_ONCE, TURN, f).await
    } else {
        tokio::task::spawn_blocking(f).await.ok().flatten()
    }
}

/// [`look`], among `at_once`. The turn ends with the look itself, not with
/// a caller that gives up on it.
async fn look_in<T: Send + 'static>(
    at_once: &Arc<Semaphore>,
    turn: Duration,
    f: impl FnOnce() -> Option<T> + Send + 'static,
) -> Option<T> {
    let permit = match Arc::clone(at_once).try_acquire_owned() {
        Ok(p) => p,
        Err(_) => tokio::time::timeout(turn, Arc::clone(at_once).acquire_owned())
            .await
            .ok()?
            .ok()?,
    };
    tokio::task::spawn_blocking(move || {
        let seen = f();
        drop(permit);
        seen
    })
    .await
    .ok()
    .flatten()
}

/// The listener approved for each loopback port of a companion Lodestar
/// doesn't run. Shared by whoever records an approval and the clients that
/// read it; it starts empty, and nothing here adds to it.
#[derive(Debug, Default)]
pub struct Approved {
    ports: Mutex<HashMap<u16, Listener>>,
}

impl Approved {
    pub fn new() -> Approved {
        Approved::default()
    }

    /// `listener` is approved for `port`, in place of any other.
    pub fn set(&self, port: u16, listener: Listener) {
        self.ports().insert(port, listener);
    }

    /// Nothing is approved for `port`.
    pub fn clear(&self, port: u16) {
        self.ports().remove(&port);
    }

    /// What's approved for `port`.
    pub fn get(&self, port: u16) -> Option<Listener> {
        self.ports().get(&port).cloned()
    }

    fn ports(&self) -> std::sync::MutexGuard<'_, HashMap<u16, Listener>> {
        self.ports.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Every listener on `port`, or `None` when that can't be told. It blocks.
pub fn listening(port: u16) -> Option<Listening> {
    imp::listening(port)
}

/// Who holds the server side of the connection from `local` to `remote`,
/// begun at `since`, as holders bound at `remote`'s address (none when no
/// socket on this machine has that pair), or `None` when that can't be told.
/// On Linux the listeners at that address are holders too, and with none
/// left there it can't be told. On Windows, a process created after `since`
/// can't be told: the socket can't have been its own when the connection
/// began. It blocks.
pub fn peer(local: SocketAddr, remote: SocketAddr, since: SystemTime) -> Option<Listening> {
    imp::peer(local, remote, since)
}

/// [`listening`] for a program that runs beside the server (a `lodestar`
/// command): on Linux, a companion's isn't the user's own there.
/// `companions` is the folder companions run from. It blocks.
pub fn listening_beside(port: u16, companions: &Path) -> Option<Listening> {
    #[cfg(target_os = "linux")]
    {
        imp::listening_beside(port, companions)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = companions;
        listening(port)
    }
}

/// [`peer`], as [`listening_beside`] tells a companion. It blocks.
pub fn peer_beside(
    local: SocketAddr,
    remote: SocketAddr,
    since: SystemTime,
    companions: &Path,
) -> Option<Listening> {
    #[cfg(target_os = "linux")]
    {
        let _ = since;
        imp::peer_beside(local, remote, companions)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = companions;
        peer(local, remote, since)
    }
}

/// Every address on this machine's interfaces, loopback included, or
/// `None` where they can't be read. It blocks briefly (one system call).
pub fn host_addresses() -> Option<Vec<IpAddr>> {
    imp::host_addresses()
}

/// Whether `ip` is on this machine given its interfaces' addresses as read
/// (`None`: they couldn't be): with them, [`is_local`]; without them, any
/// address that isn't public counts, so that what can't be read is judged.
fn here(ip: IpAddr, host: Option<&[IpAddr]>) -> bool {
    use lodestar_integrations::net::{AddrClass, classify};
    match host {
        Some(host) => is_local(ip, host),
        None => is_loopback(ip) || classify(ip.to_canonical()) != AddrClass::Public,
    }
}

/// Whether `ip` is this machine's own: loopback ([`is_loopback`]) or one of
/// `host`, its interfaces' addresses ([`host_addresses`]). IPv4-mapped
/// forms count as the IPv4 address.
pub fn is_local(ip: IpAddr, host: &[IpAddr]) -> bool {
    is_loopback(ip) || host.iter().any(|h| h.to_canonical() == ip.to_canonical())
}

/// Who holds a connection's server side, as [`peer`] reads it.
pub type PeerRead =
    Arc<dyn Fn(SocketAddr, SocketAddr, SystemTime) -> Option<Listening> + Send + Sync>;

/// This machine's interface addresses, as [`host_addresses`] reads them.
type HostRead = Arc<dyn Fn() -> Option<Vec<IpAddr>> + Send + Sync>;

/// The peer check for connections to this machine's own addresses
/// ([`lodestar_integrations::net::PeerCheck`]): a connection whose peer is
/// loopback, its own local address or one of the host's interface
/// addresses goes ahead only when [`judge`] finds the socket on its server
/// side trusted, with the listener approved for the peer's port
/// ([`Approved`]). Another account is refused as untrusted; one that
/// can't be told, or no live socket there, as unverified. Any other peer
/// isn't its concern.
#[derive(Clone)]
pub struct PeerGuard {
    approved: Arc<Approved>,
    read: PeerRead,
    /// Who listens on a port, for a proxy judged ahead of connecting.
    listening: Arc<dyn Fn(u16) -> Option<Listening> + Send + Sync>,
    host: HostRead,
    /// The companions Lodestar runs, each trusted on its own port.
    runs: Option<Arc<Bindings>>,
}

impl std::fmt::Debug for PeerGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeerGuard").finish_non_exhaustive()
    }
}

impl PeerGuard {
    /// Reading the system ([`peer`], [`host_addresses`]) and the approvals
    /// in `approved`.
    pub fn new(approved: Arc<Approved>) -> PeerGuard {
        PeerGuard {
            approved,
            read: Arc::new(peer),
            listening: Arc::new(listening),
            host: Arc::new(host_addresses),
            runs: None,
        }
    }

    /// For a program that runs beside the server, with companions running
    /// from the folder `companions` ([`listening_beside`]).
    pub fn beside(approved: Arc<Approved>, companions: &Path) -> PeerGuard {
        let (a, b) = (companions.to_owned(), companions.to_owned());
        PeerGuard::new(approved)
            .with_listening(move |port| listening_beside(port, &a))
            .with_read(Arc::new(move |local, remote, since| {
                peer_beside(local, remote, since, &b)
            }))
    }

    /// The same, with the companions Lodestar runs in `runs`: each is
    /// trusted on its own port, and none anywhere else.
    pub fn with_bindings(mut self, runs: Arc<Bindings>) -> PeerGuard {
        self.runs = Some(runs);
        self
    }

    /// The listener approved for `port`, as this guard judges by.
    pub fn approved(&self, port: u16) -> Option<Listener> {
        self.approved.get(port)
    }

    /// The process of the companion on `port`, if one runs there.
    fn run(&self, port: u16) -> Option<u32> {
        self.runs.as_ref()?.process(port)
    }

    /// The same, reading approvals from `approved`.
    pub fn with_approved(mut self, approved: Arc<Approved>) -> PeerGuard {
        self.approved = approved;
        self
    }

    /// This machine's own interface addresses, as this guard reads them;
    /// empty where they can't be read.
    pub fn host(&self) -> Vec<IpAddr> {
        (self.host)().unwrap_or_default()
    }

    /// The same, reading a connection's server side from `read`.
    pub fn with_read(mut self, read: PeerRead) -> PeerGuard {
        self.read = read;
        self
    }

    /// The same, reading who listens on a port from `listening`.
    pub fn with_listening(
        mut self,
        listening: impl Fn(u16) -> Option<Listening> + Send + Sync + 'static,
    ) -> PeerGuard {
        self.listening = Arc::new(listening);
        self
    }

    /// The verdict for the listener at `addr` ahead of connecting to it:
    /// `None` when it isn't on this machine.
    pub async fn listener_verdict(&self, addr: SocketAddr) -> Option<Verdict> {
        let host = self.host_read().await;
        if !here(addr.ip(), host.as_deref()) {
            return None;
        }
        let read = Arc::clone(&self.listening);
        let port = addr.port();
        let seen = look(move || read(port))
            .await
            .map(|s| s.with_run(self.run(port)));
        let approved = self.approved.get(port);
        Some(judge(seen.as_ref(), addr.ip(), approved.as_ref()))
    }

    /// The same, reading the host's interface addresses from `host`.
    pub fn with_host(
        mut self,
        host: impl Fn() -> Vec<IpAddr> + Send + Sync + 'static,
    ) -> PeerGuard {
        self.host = Arc::new(move || Some(host()));
        self
    }

    /// The same, reading the host's interface addresses from `host`, which
    /// answers `None` when they can't be read.
    pub fn with_host_read(
        mut self,
        host: impl Fn() -> Option<Vec<IpAddr>> + Send + Sync + 'static,
    ) -> PeerGuard {
        self.host = Arc::new(host);
        self
    }

    /// The host's interface addresses, read on a blocking thread.
    async fn host_read(&self) -> Option<Vec<IpAddr>> {
        let host_read = Arc::clone(&self.host);
        tokio::task::spawn_blocking(move || host_read())
            .await
            .ok()
            .flatten()
    }

    /// The verdict for the connection from `local` to `remote`, begun at
    /// `since`: `None` when the peer isn't on this machine.
    pub async fn verdict(
        &self,
        local: SocketAddr,
        remote: SocketAddr,
        since: SystemTime,
    ) -> Option<Verdict> {
        let host = self.host_read().await;
        let on_this_machine = here(remote.ip(), host.as_deref())
            || remote.ip().to_canonical() == local.ip().to_canonical();
        if !on_this_machine {
            return None;
        }
        let read = Arc::clone(&self.read);
        let seen = look(move || read(local, remote, since))
            .await
            .map(|s| s.with_run(self.run(remote.port())));
        let approved = self.approved.get(remote.port());
        Some(judge(seen.as_ref(), remote.ip(), approved.as_ref()))
    }
}

impl PeerCheck for PeerGuard {
    fn check(
        &self,
        local: SocketAddr,
        remote: SocketAddr,
        since: SystemTime,
    ) -> BoxFuture<'_, Result<(), ListenerRefusal>> {
        Box::pin(async move {
            match self.verdict(local, remote, since).await {
                None | Some(Verdict::Trusted) => Ok(()),
                Some(Verdict::Untrusted(_)) => Err(ListenerRefusal::Untrusted),
                Some(Verdict::Nobody | Verdict::Unverified) => Err(ListenerRefusal::Unverified),
            }
        })
    }

    fn is_local(&self, ip: IpAddr) -> bool {
        here(ip, (self.host)().as_deref())
    }

    fn listener(&self, addr: SocketAddr) -> BoxFuture<'_, Result<(), ListenerRefusal>> {
        Box::pin(async move {
            match self.listener_verdict(addr).await {
                None | Some(Verdict::Trusted | Verdict::Nobody) => Ok(()),
                Some(Verdict::Untrusted(_)) => Err(ListenerRefusal::Untrusted),
                Some(Verdict::Unverified) => Err(ListenerRefusal::Unverified),
            }
        })
    }

    fn connected(
        &self,
        local: SocketAddr,
        remote: SocketAddr,
        since: SystemTime,
    ) -> BoxFuture<'_, Result<(), ListenerRefusal>> {
        Box::pin(async move {
            let verdict = match self.listener_verdict(remote).await {
                // Its listener may have gone once it had this connection.
                Some(Verdict::Nobody) => self.verdict(local, remote, since).await,
                v => v,
            };
            match verdict {
                None | Some(Verdict::Trusted | Verdict::Nobody) => Ok(()),
                Some(Verdict::Untrusted(_)) => Err(ListenerRefusal::Untrusted),
                Some(Verdict::Unverified) => Err(ListenerRefusal::Unverified),
            }
        })
    }
}

/// For tests: [`peer`] where the system can tell; elsewhere (macOS), the
/// server side taken as this process's own, as [`listening_or_own`] does.
#[cfg(any(test, feature = "testing"))]
pub fn peer_or_own(local: SocketAddr, remote: SocketAddr, since: SystemTime) -> Option<Listening> {
    #[cfg(any(target_os = "linux", windows))]
    {
        peer(local, remote, since)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = local;
        let mut seen = listening_or_own(remote.port())?;
        seen.holders.truncate(1);
        for h in &mut seen.holders {
            h.bound = remote.ip();
        }
        Some(seen)
    }
}

/// For tests: [`listening`] where the system can tell; elsewhere (macOS,
/// where no companion runs natively), every listener taken as this
/// process's own, so tests whose servers run in this process can reach
/// them there too.
#[cfg(any(test, feature = "testing"))]
pub fn listening_or_own(port: u16) -> Option<Listening> {
    #[cfg(any(target_os = "linux", windows))]
    {
        listening(port)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = port;
        #[cfg(unix)]
        let own = Account::Uid(rustix::process::geteuid().as_raw());
        #[cfg(not(unix))]
        let own = Account::Uid(u32::MAX);
        let holders = ["0.0.0.0", "::"]
            .iter()
            .map(|b| Holder {
                bound: b
                    .parse()
                    .unwrap_or(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED)),
                account: Some(own.clone()),
                program: None,
                kin: Kin::Apart,
            })
            .collect();
        Some(Listening {
            own,
            holders,
            console: None,
        })
    }
}

/// An account's name for showing, where the system has one: the user name
/// on Linux, `DOMAIN\name` on Windows. It blocks.
pub fn account_name(account: &Account) -> Option<String> {
    imp::account_name(account).filter(|n| !n.is_empty() && text_ok(n))
}

/// Whether `path` is `relative` under one of `roots`, compared component
/// by component, ignoring ASCII case. Every component of all three must be
/// a plain name: not empty, `.` or `..`, and with no `~` (an 8.3 short
/// name) and no `:` past a leading drive. Separators are `\`; a `\\?\`
/// prefix is set aside.
pub fn program_under(path: &str, roots: &[String], relative: &str) -> bool {
    let Some(path) = components(path) else {
        return false;
    };
    let Some(relative) = components(relative) else {
        return false;
    };
    roots.iter().filter_map(|r| components(r)).any(|root| {
        path.len() == root.len() + relative.len()
            && path
                .iter()
                .zip(root.iter().chain(relative.iter()))
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
    })
}

/// A Windows path's components, or `None` when one isn't a plain name.
fn components(path: &str) -> Option<Vec<&str>> {
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    if path.is_empty() || !text_ok(path) || path.contains('/') {
        return None;
    }
    let parts: Vec<&str> = path.split('\\').collect();
    for (i, c) in parts.iter().enumerate() {
        let drive =
            i == 0 && c.len() == 2 && c.as_bytes()[0].is_ascii_alphabetic() && c.ends_with(':');
        let plain = !c.is_empty() && *c != "." && *c != ".." && !c.contains(['~', ':']);
        if !(drive || plain) {
            return None;
        }
    }
    Some(parts)
}

/// Whether `path` names the program installed at `relative` under Program
/// Files (`%ProgramFiles%` or `%ProgramFiles(x86)%`, which only
/// administrators can write to): it resolves to itself, so no component is
/// a link or a short name, and [`program_under`] holds against the
/// resolved roots. It blocks. Only on Windows; elsewhere false.
pub fn program_installed(path: &str, relative: &str) -> bool {
    imp::program_installed(path, relative)
}

/// No control character, and within the length kept.
fn text_ok(s: &str) -> bool {
    s.len() <= TEXT_MAX && !s.chars().any(char::is_control)
}

#[cfg(target_os = "linux")]
mod imp {
    use std::fs;
    use std::net::{IpAddr, SocketAddr};
    use std::path::Path;

    use super::{Account, Holder, Kin, Listening};
    use crate::supervise::listener::{self, Late};

    pub(super) fn listening(port: u16) -> Option<Listening> {
        let own = Account::Uid(rustix::process::geteuid().as_raw());
        listening_in(Path::new("/proc"), port, own)
    }

    pub(super) fn listening_beside(port: u16, companions: &Path) -> Option<Listening> {
        let own = Account::Uid(rustix::process::geteuid().as_raw());
        read_listening(Path::new("/proc"), port, own, Some(companions))
    }

    /// Each socket as `(address, uid, inode)`, as its holder. Only one
    /// under Lodestar's own account may be a companion's; `beside` is the
    /// companions' folder, for a program that runs beside the server.
    fn holders(
        proc: &Path,
        own: &Account,
        sockets: Vec<(IpAddr, u32, u64)>,
        beside: Option<&Path>,
        late: Late<'_>,
    ) -> Vec<Holder> {
        let ours = |uid: u32| Account::Uid(uid) == *own;
        let inodes: Vec<u64> = (sockets.iter())
            .filter(|(_, uid, _)| ours(*uid))
            .map(|(_, _, inode)| *inode)
            .collect();
        let me = std::process::id();
        let kin = match (own, beside) {
            _ if inodes.is_empty() => Default::default(),
            (Account::Uid(uid), Some(companions)) => {
                listener::kin_beside(proc, me, *uid, companions, &inodes, late)
            }
            _ => listener::kin(proc, me, &inodes, late),
        };
        (sockets.into_iter())
            .map(|(bound, uid, inode)| Holder {
                bound,
                account: Some(Account::Uid(uid)),
                program: None,
                kin: match ours(uid) {
                    true => kin.get(&inode).copied().unwrap_or(Kin::Unknown),
                    false => Kin::Apart,
                },
            })
            .collect()
    }

    /// The same against another `/proc` (tests).
    pub(super) fn listening_in(proc: &Path, port: u16, own: Account) -> Option<Listening> {
        read_listening(proc, port, own, None)
    }

    pub(super) fn read_listening(
        proc: &Path,
        port: u16,
        own: Account,
        beside: Option<&Path>,
    ) -> Option<Listening> {
        let late = listener::limit();
        let mut sockets = Vec::new();
        for (text, v6) in listener::tables(proc, &late)? {
            sockets.extend(listener::bound_in_table(&text, v6, port)?);
        }
        Some(Listening {
            holders: holders(proc, &own, sockets, beside, &late),
            own,
            console: None,
        })
    }

    /// A socket's uid doesn't change, so when the connection began
    /// doesn't matter here.
    pub(super) fn peer(
        local: SocketAddr,
        remote: SocketAddr,
        _since: std::time::SystemTime,
    ) -> Option<Listening> {
        let own = Account::Uid(rustix::process::geteuid().as_raw());
        peer_in(Path::new("/proc"), local, remote, own)
    }

    pub(super) fn peer_beside(
        local: SocketAddr,
        remote: SocketAddr,
        companions: &Path,
    ) -> Option<Listening> {
        let own = Account::Uid(rustix::process::geteuid().as_raw());
        read_peer(Path::new("/proc"), local, remote, own, Some(companions))
    }

    /// The same against another `/proc` (tests).
    pub(super) fn peer_in(
        proc: &Path,
        local: SocketAddr,
        remote: SocketAddr,
        own: Account,
    ) -> Option<Listening> {
        read_peer(proc, local, remote, own, None)
    }

    pub(super) fn read_peer(
        proc: &Path,
        local: SocketAddr,
        remote: SocketAddr,
        own: Account,
        beside: Option<&Path>,
    ) -> Option<Listening> {
        let late = listener::limit();
        let mut rows = Vec::new();
        let mut listeners = Vec::new();
        for (text, v6) in listener::tables(proc, &late)? {
            // Its server has closed it, or half of it: it's here, and whose
            // it is can't be told.
            if listener::closing_in_table(&text, v6, remote, local)? {
                return None;
            }
            rows.extend(listener::connection_in_table(&text, v6, remote, local)?);
            listeners.extend(listener::bound_in_table(&text, v6, remote.port())?);
        }
        // The listener that takes the address has to be trusted too, and
        // with none left there it can't be told. A connection that isn't
        // accepted yet (inode 0) has no other holder: its uid column
        // doesn't name one.
        let mut sockets = Vec::new();
        if !rows.is_empty() {
            let taking = (listeners.into_iter()).filter(|(b, _, _)| super::takes(*b, remote.ip()));
            sockets.extend(taking.map(|(_, uid, inode)| (remote.ip(), uid, inode)));
            if sockets.is_empty() {
                return None;
            }
        }
        let held = rows.into_iter().filter(|(_, inode)| *inode != 0);
        sockets.extend(held.map(|(uid, inode)| (remote.ip(), uid, inode)));
        let mut holders = holders(proc, &own, sockets, beside, &late);
        holders.sort_unstable_by_key(|h| (h.account.as_ref().map(Account::id), h.kin));
        holders.dedup();
        Some(Listening {
            own,
            holders,
            console: None,
        })
    }

    pub(super) fn host_addresses() -> Option<Vec<IpAddr>> {
        if_addrs::get_if_addrs()
            .ok()
            .map(|all| all.into_iter().map(|i| i.ip()).collect())
    }

    pub(super) fn account_name(account: &Account) -> Option<String> {
        let Account::Uid(uid) = account else {
            return None;
        };
        let passwd = fs::read_to_string("/etc/passwd").ok()?;
        super::name_in_passwd(&passwd, *uid)
    }

    pub(super) fn program_installed(_path: &str, _relative: &str) -> bool {
        false
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn listeners_are_read_with_their_uid() {
            let dir = tempfile::tempdir().unwrap();
            assert_eq!(listening_in(dir.path(), 8080, Account::Uid(7)), None);
            let net = dir.path().join("net");
            fs::create_dir(&net).unwrap();
            let header = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";
            let row = "  0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1001        0 4242 1 0 100 0 0 10 0\n";
            fs::write(net.join("tcp"), format!("{header}{row}")).unwrap();
            // No tcp6: a kernel without IPv6.
            let got = listening_in(dir.path(), 8080, Account::Uid(7)).unwrap();
            assert_eq!(got.own, Account::Uid(7));
            assert_eq!(
                got.holders,
                vec![Holder {
                    bound: "127.0.0.1".parse().unwrap(),
                    account: Some(Account::Uid(1001)),
                    program: None,
                    kin: Kin::Apart,
                }]
            );
            let none = listening_in(dir.path(), 8081, Account::Uid(7)).unwrap();
            assert!(none.holders.is_empty());
            // A tcp6 that can't be read for another reason can't be told.
            fs::create_dir(net.join("tcp6")).unwrap();
            assert_eq!(listening_in(dir.path(), 8080, Account::Uid(7)), None);
        }

        /// For a command beside the server: whose program holds the port
        /// decides under its own account, and an approval under another.
        #[test]
        fn beside_the_server_companions_and_other_accounts_are_refused() {
            use super::super::{Listener, Verdict, judge};
            let dir = tempfile::tempdir().unwrap();
            fs::create_dir(dir.path().join("net")).unwrap();
            let row = "  0: 0100007F:0438 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1001        0 4242 1 0 100 0 0 10 0\n";
            fs::write(dir.path().join("net/tcp"), format!("header\n{row}")).unwrap();
            let at = "127.0.0.1".parse().unwrap();
            let folder = dir.path().join("companions");
            fs::create_dir(&folder).unwrap();
            let seen = |own| read_listening(dir.path(), 1080, own, Some(&folder)).unwrap();
            // Another account's: only with its own approval.
            let who = Listener::Account(Account::Uid(1001));
            let another = Listener::Account(Account::Uid(8));
            let other = seen(Account::Uid(7));
            assert_eq!(judge(Some(&other), at, Some(&who)), Verdict::Trusted);
            for approved in [None, Some(&another)] {
                let got = judge(Some(&other), at, approved);
                assert_eq!(got, Verdict::Untrusted(Some(who.clone())));
            }
            // This account's: one that can't be told, then the user's own,
            // then a companion's.
            let own = || judge(Some(&seen(Account::Uid(1001))), at, Some(&who));
            assert_eq!(own(), Verdict::Unverified);
            let pid = dir.path().join("30");
            fs::create_dir_all(pid.join("fd")).unwrap();
            let zeros = "0 ".repeat(17);
            fs::write(pid.join("stat"), format!("30 (a) S 0 {zeros}5 0 0\n")).unwrap();
            let link = |to: &Path, at: &str| {
                let _ = fs::remove_file(pid.join(at));
                std::os::unix::fs::symlink(to, pid.join(at)).unwrap();
            };
            link(Path::new("socket:[4242]"), "fd/3");
            link(Path::new("/usr/bin/proxy"), "exe");
            assert_eq!(own(), Verdict::Trusted);
            let real = fs::canonicalize(&folder).unwrap();
            link(&real.join("prowlarr/Prowlarr"), "exe");
            assert_eq!(own(), Verdict::Untrusted(None));
        }

        #[test]
        fn a_listener_in_this_process_runs_under_its_own_account() {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            let got = super::listening(port).unwrap();
            let at = "127.0.0.1".parse().unwrap();
            assert_eq!(
                super::super::judge(Some(&got), at, None),
                super::super::Verdict::Trusted
            );
            assert!(
                got.holders
                    .iter()
                    .all(|h| h.account.as_ref() == Some(&got.own))
            );
        }

        #[test]
        fn a_connections_server_side_is_read_with_its_uid() {
            let dir = tempfile::tempdir().unwrap();
            let net = dir.path().join("net");
            fs::create_dir(&net).unwrap();
            let header = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";
            // 127.0.0.1:8080 from 127.0.0.1:50000 (0xC350), under uid 1001.
            let row = "  0: 0100007F:1F90 0100007F:C350 01 00000000:00000000 00:00000000 00000000  1001        0 4242 1 0 100 0 0 10 0\n";
            let listens = "  1: 00000000:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1001        0 5151 1 0 100 0 0 10 0\n";
            fs::write(net.join("tcp"), format!("{header}{row}{listens}")).unwrap();
            let server: SocketAddr = "127.0.0.1:8080".parse().unwrap();
            let client: SocketAddr = "127.0.0.1:50000".parse().unwrap();
            let got = peer_in(dir.path(), client, server, Account::Uid(7)).unwrap();
            assert_eq!(
                got.holders,
                vec![Holder {
                    bound: server.ip(),
                    account: Some(Account::Uid(1001)),
                    program: None,
                    kin: Kin::Apart,
                }]
            );
            // Another pair has no holder.
            let other: SocketAddr = "127.0.0.1:50001".parse().unwrap();
            let none = peer_in(dir.path(), other, server, Account::Uid(7)).unwrap();
            assert!(none.holders.is_empty());
            // Two owners on one pair: both are held to account.
            let twin = row.replace("1001", "1002");
            fs::write(net.join("tcp"), format!("{header}{row}{twin}{listens}")).unwrap();
            let both = peer_in(dir.path(), client, server, Account::Uid(7)).unwrap();
            assert_eq!(both.holders.len(), 2);
            // Not accepted yet (inode 0): its uid column, here 0, isn't an
            // owner; the listener that takes the address is.
            let waiting = "  0: 0100007F:1F90 0100007F:C350 01 00000000:00000000 00:00000000 00000000     0        0 0 1 0 100 0 0 10 0\n";
            let listener = "  1: 00000000:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1001        0 5151 1 0 100 0 0 10 0\n";
            fs::write(net.join("tcp"), format!("{header}{waiting}{listener}")).unwrap();
            let got = peer_in(dir.path(), client, server, Account::Uid(7)).unwrap();
            assert_eq!(
                got.holders
                    .iter()
                    .map(|h| h.account.clone())
                    .collect::<Vec<_>>(),
                vec![Some(Account::Uid(1001))]
            );
            assert_eq!(
                super::super::judge(Some(&got), server.ip(), None),
                super::super::Verdict::Untrusted(Some(super::super::Listener::Account(
                    Account::Uid(1001)
                )))
            );
            // Under Lodestar's own account, whose it is goes by the
            // listener's socket. No process under this `/proc` has it.
            let own = peer_in(dir.path(), client, server, Account::Uid(1001)).unwrap();
            assert_eq!(own.holders[0].kin, Kin::Unknown);
            let me = dir.path().join(std::process::id().to_string()).join("fd");
            fs::create_dir_all(&me).unwrap();
            std::os::unix::fs::symlink("socket:[5151]", me.join("3")).unwrap();
            let own = peer_in(dir.path(), client, server, Account::Uid(1001)).unwrap();
            assert_eq!(own.holders[0].kin, Kin::Apart);
            // With no listener there to name, it can't be told.
            fs::write(net.join("tcp"), format!("{header}{waiting}")).unwrap();
            assert_eq!(peer_in(dir.path(), client, server, Account::Uid(7)), None);
            // A tcp6 that can't be read for another reason can't be told.
            fs::write(net.join("tcp"), format!("{header}{row}")).unwrap();
            fs::create_dir(net.join("tcp6")).unwrap();
            assert_eq!(peer_in(dir.path(), client, server, Account::Uid(7)), None);
        }

        /// Who a session without TLS may go to once it's connected: the
        /// listener decides, and where it has gone, whoever holds the
        /// connection does.
        #[tokio::test]
        async fn a_listener_that_goes_once_connected_is_judged_by_the_connection() {
            use super::super::{Approved, PeerGuard};
            use lodestar_integrations::net::{ListenerRefusal, PeerCheck as _};
            let dir = tempfile::tempdir().unwrap();
            fs::create_dir(dir.path().join("net")).unwrap();
            let table = dir.path().join("net/tcp");
            let client: SocketAddr = "127.0.0.1:50000".parse().unwrap();
            let server: SocketAddr = "127.0.0.1:8080".parse().unwrap();
            // Lodestar's account is 7, and 1001 another.
            let (a, b) = (dir.path().to_owned(), dir.path().to_owned());
            let guard = PeerGuard::new(std::sync::Arc::new(Approved::new()))
                .with_listening(move |port| listening_in(&a, port, Account::Uid(7)))
                .with_read(std::sync::Arc::new(move |local, remote, _| {
                    peer_in(&b, local, remote, Account::Uid(7))
                }));
            let row = |remote: &str, state: &str, uid: u32, inode: u32| {
                format!(
                    "  0: 0100007F:1F90 {remote} {state} 00000000:00000000 00:00000000 00000000  {uid}        0 {inode} 1 0 100 0 0 10 0\n"
                )
            };
            let listener = |uid| row("00000000:0000", "0A", uid, 4242);
            let conn = |state, uid, inode| row("0100007F:C350", state, uid, inode);
            let asked = async |rows: &[String]| {
                fs::write(&table, format!("header\n{}", rows.concat())).unwrap();
                let since = std::time::SystemTime::now();
                guard.connected(client, server, since).await
            };
            let untrusted = Err(ListenerRefusal::Untrusted);
            let unverified = Err(ListenerRefusal::Unverified);
            // Opened by `root`, served under another account.
            let served = [listener(0), conn("01", 1001, 5)];
            assert_eq!(asked(&served).await, Ok(()));
            assert_eq!(asked(&[listener(1001)]).await, untrusted);
            // It closed its port once it had the connection.
            for (state, uid) in [("01", 1001), ("08", 1001), ("01", 0)] {
                assert_eq!(
                    asked(&[conn(state, uid, 5)]).await,
                    unverified,
                    "{state} {uid}"
                );
            }
            // And half of the connection, which it can still read from.
            for state in ["04", "05", "06", "07", "09", "0B"] {
                assert_eq!(asked(&[conn(state, 1001, 5)]).await, unverified, "{state}");
            }
            // Not accepted, with its listener gone.
            assert_eq!(asked(&[conn("03", 0, 0)]).await, unverified);
            // Nothing here has it: a container's published port.
            assert_eq!(asked(&[]).await, Ok(()));
            let other = row("0100007F:C351", "01", 1001, 5);
            assert_eq!(asked(&[other]).await, Ok(()));
        }

        /// The connection and the listener at its address both have to be
        /// trusted, over IPv4, IPv6 and a mapped address.
        #[tokio::test]
        async fn a_connection_and_its_listener_are_both_judged() {
            use super::super::{Approved, Listener, PeerGuard};
            use lodestar_integrations::net::{ListenerRefusal, PeerCheck as _};
            let dir = tempfile::tempdir().unwrap();
            let net = dir.path().join("net");
            fs::create_dir(&net).unwrap();
            let approved = std::sync::Arc::new(Approved::new());
            let proc = dir.path().to_owned();
            // Lodestar's account is 7, and 1001 another. This process has the
            // connection's socket open where that's 7's.
            let fd = dir.path().join(std::process::id().to_string()).join("fd");
            fs::create_dir_all(&fd).unwrap();
            std::os::unix::fs::symlink("socket:[5]", fd.join("3")).unwrap();
            let guard = PeerGuard::new(approved.clone()).with_read(std::sync::Arc::new(
                move |local, remote, _| peer_in(&proc, local, remote, Account::Uid(7)),
            ));
            // Addresses as the table has them, on a little-endian computer.
            const LO6: &str = "00000000000000000000000001000000";
            const MAPPED: &str = "0000000000000000FFFF00000100007F";
            const ANY6: &str = "00000000000000000000000000000000";
            let untrusted = Err(ListenerRefusal::Untrusted);
            let unverified = Err(ListenerRefusal::Unverified);
            for (file, at, any, server, client) in [
                (
                    "tcp",
                    "0100007F",
                    "00000000",
                    "127.0.0.1:8080",
                    "127.0.0.1:50000",
                ),
                ("tcp6", LO6, ANY6, "[::1]:8080", "[::1]:50000"),
                ("tcp6", MAPPED, ANY6, "127.0.0.1:8080", "127.0.0.1:50000"),
            ] {
                let (server, client): (SocketAddr, SocketAddr) =
                    (server.parse().unwrap(), client.parse().unwrap());
                let row = |ends: String, state: &str, uid: u32, inode: u32| {
                    format!(
                        "  0: {ends} {state} 00000000:00000000 00:00000000 00000000  {uid}        0 {inode} 1 0 100 0 0 10 0\n"
                    )
                };
                let conn = |uid| row(format!("{at}:1F90 {at}:C350"), "01", uid, 5);
                let listener =
                    |bound: &str, uid| row(format!("{bound}:1F90 {any}:0000"), "0A", uid, 6);
                let asked = async |rows: &[String]| {
                    for f in ["tcp", "tcp6"] {
                        let rows = if f == file {
                            rows.concat()
                        } else {
                            String::new()
                        };
                        fs::write(net.join(f), format!("header\n{rows}")).unwrap();
                    }
                    let since = std::time::SystemTime::now();
                    guard.check(client, server, since).await
                };
                for bound in [at, any] {
                    // An app or a container's port that `root` serves.
                    assert_eq!(asked(&[conn(0), listener(bound, 0)]).await, Ok(()), "{at}");
                    let theirs = [conn(7), listener(bound, 1001)];
                    assert_eq!(asked(&theirs).await, untrusted, "{at}");
                    // Two listeners: both are held to account.
                    let both = [conn(7), listener(at, 0), listener(any, 1001)];
                    assert_eq!(asked(&both).await, untrusted, "{at}");
                    // The one you approved for the port.
                    approved.set(8080, Listener::Account(Account::Uid(1001)));
                    assert_eq!(asked(&theirs).await, Ok(()), "{at}");
                    approved.clear(8080);
                }
                // None left, or only another port's.
                assert_eq!(asked(&[conn(0)]).await, unverified, "{at}");
                let elsewhere = listener(any, 0).replace(":1F90", ":1F91");
                assert_eq!(asked(&[conn(0), elsewhere]).await, unverified, "{at}");
                if file == "tcp" {
                    let beside = listener("0200007F", 0);
                    assert_eq!(asked(&[conn(0), beside]).await, unverified);
                }
                // An untrusted connection stays one, whoever listens.
                assert_eq!(
                    asked(&[conn(1001), listener(any, 0)]).await,
                    untrusted,
                    "{at}"
                );
                assert_eq!(asked(&[conn(1001)]).await, unverified, "{at}");
                // Nothing here has it: a container's port with no program
                // of its own in front.
                assert_eq!(asked(&[]).await, unverified, "{at}");
            }

            // IPv4 asked for in its mapped form, and not accepted yet: a
            // listener on the IPv4 address counts beside an IPv6 one.
            let row = |ends: &str, state: &str, uid: u32, inode: u32| {
                format!(
                    "  0: {ends} {state} 00000000:00000000 00:00000000 00000000  {uid}        0 {inode} 1 0 100 0 0 10 0\n"
                )
            };
            let conn = row("0100007F:1F90 0100007F:C350", "01", 7, 0);
            let v6 = row(&format!("{ANY6}:1F90 {ANY6}:0000"), "0A", 0, 6);
            fs::write(net.join("tcp6"), format!("header\n{v6}")).unwrap();
            let (server, client) = ("[::ffff:127.0.0.1]:8080", "[::ffff:127.0.0.1]:50000");
            for (uid, want) in [(1001, untrusted), (0, Ok(()))] {
                let v4 = row("0100007F:1F90 00000000:0000", "0A", uid, 7);
                fs::write(net.join("tcp"), format!("header\n{conn}{v4}")).unwrap();
                let since = std::time::SystemTime::now();
                let (client, server) = (client.parse().unwrap(), server.parse().unwrap());
                let got = guard.check(client, server, since).await;
                assert_eq!(got, want, "{uid}");
            }
        }

        #[test]
        fn a_connection_to_this_process_is_trusted() {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let server = l.local_addr().unwrap();
            let c = std::net::TcpStream::connect(server).unwrap();
            let got = super::peer(
                c.local_addr().unwrap(),
                server,
                std::time::SystemTime::now(),
            )
            .unwrap();
            assert_eq!(got.holders.len(), 1);
            assert_eq!(
                super::super::judge(Some(&got), server.ip(), None),
                super::super::Verdict::Trusted
            );
            // Its own addresses include loopback.
            assert!(
                super::host_addresses()
                    .unwrap()
                    .iter()
                    .any(|a| a.is_loopback())
            );
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::io::Read;
    use std::net::{IpAddr, SocketAddr};
    use std::os::windows::process::CommandExt;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    use super::{Account, Holder, Kin, Listening};

    /// `CREATE_NO_WINDOW`.
    const NO_WINDOW: u32 = 0x0800_0000;
    /// How long `netstat` may take before it's killed.
    const NETSTAT_LIMIT: Duration = Duration::from_secs(10);

    pub(super) fn listening(port: u16) -> Option<Listening> {
        ours_alone(port).or_else(|| read(port))
    }

    /// The server side of the connection from `local` to `remote`: its
    /// owning process from `netstat`'s row for that pair, under this
    /// process's account when it's this process, and otherwise read by
    /// process id through one PowerShell call.
    pub(super) fn peer(
        local: SocketAddr,
        remote: SocketAddr,
        since: std::time::SystemTime,
    ) -> Option<Listening> {
        let out = netstat()?;
        let mut pids = super::netstat_connection(&out, remote, local)?;
        pids.sort_unstable();
        pids.dedup();
        let pid = match pids.as_slice() {
            [] => {
                return Some(Listening {
                    own: own_sid()?,
                    holders: Vec::new(),
                    console: None,
                });
            }
            [pid] => *pid,
            _ => return None,
        };
        if pid == std::process::id() {
            let own = own_sid()?;
            return Some(Listening {
                holders: vec![Holder {
                    bound: remote.ip(),
                    account: Some(own.clone()),
                    program: None,
                    kin: Kin::Apart,
                }],
                own,
                console: None,
            });
        }
        read_pid(pid, remote.ip(), since)
    }

    /// One process's account (or program) as a holder bound at `at`,
    /// through one PowerShell call, in [`read`]'s line format, with its
    /// creation time on a line of its own (`c`). A process that can't be
    /// found has neither, and one created after `since` didn't exist when
    /// the connection began: neither can be told.
    fn read_pid(pid: u32, at: IpAddr, since: std::time::SystemTime) -> Option<Listening> {
        // `at` is a parsed address and `pid` a number: neither can break
        // out of the quotes.
        let script = format!(
            "'self ' + [Security.Principal.WindowsIdentity]::GetCurrent().User.Value; \
             $t = [string][char]9; $s = ''; $p = ''; $k = ''; $n = ''; $w = $null; \
             try {{ $w = Get-CimInstance Win32_Process -Filter 'ProcessId={pid}' \
             -ErrorAction Stop }} catch {{ $w = $null }}; \
             if ($w) {{ try {{ $s = [string]($w | Invoke-CimMethod -MethodName GetOwnerSid \
             -ErrorAction Stop).Sid }} catch {{ $s = '' }}; \
             if (-not $s) {{ $p = [string]$w.ExecutablePath; \
             $n = [string]$w.SessionId; \
             try {{ $k = [string]$w.CreationDate.ToUniversalTime().Ticks }} catch {{ $k = '' }} }} }}; \
             '{at}' + $t + '{pid}' + $t + $s + $t + $k + $t + $n + $t + $p; \
             $c = ''; if ($w) {{ try {{ $c = [string]$w.CreationDate.ToUniversalTime().Ticks }} \
             catch {{ $c = '' }} }}; 'c' + $t + $c; \
             $qw = $env:SystemRoot + '\\System32\\qwinsta.exe'; \
             if (Test-Path -LiteralPath $qw) {{ try {{ & $qw console 2>$null | \
             ForEach-Object {{ 'q' + $t + [string]$_ }} }} catch {{ }} }}; 'end'"
        );
        let out = crate::supervise::pidfile::windows::powershell(&script)?;
        let (created, rest) = super::split_created(&out);
        if !super::created_by(created?, since) {
            return None;
        }
        let mut seen = super::parse_windows(&rest)?;
        if seen.holders.len() != 1 {
            return None;
        }
        for h in &mut seen.holders {
            if let Some(p) = h.program.take() {
                h.program = resolves_to_itself(&p.path).then_some(p);
            }
        }
        Some(seen)
    }

    pub(super) fn host_addresses() -> Option<Vec<IpAddr>> {
        if_addrs::get_if_addrs()
            .ok()
            .map(|all| all.into_iter().map(|i| i.ip()).collect())
    }

    /// The listeners on `port`, when `netstat` shows every one of them in
    /// this process: under this process's account, with no PowerShell
    /// call for them. `None` when another process listens there, or
    /// anything can't be read; [`read`] then tells.
    fn ours_alone(port: u16) -> Option<Listening> {
        let out = netstat()?;
        let found = super::netstat_listeners(&out, port)?;
        let me = std::process::id();
        if found.is_empty() || found.iter().any(|(_, pid)| *pid != me) {
            return None;
        }
        let own = own_sid()?;
        Some(Listening {
            holders: found
                .into_iter()
                .map(|(bound, _)| Holder {
                    bound,
                    account: Some(own.clone()),
                    program: None,
                    kin: Kin::Apart,
                })
                .collect(),
            own,
            console: None,
        })
    }

    /// This process's own SID, read once.
    fn own_sid() -> Option<Account> {
        static OWN: OnceLock<Option<Account>> = OnceLock::new();
        OWN.get_or_init(|| {
            let out = crate::supervise::pidfile::windows::powershell(
                "[Security.Principal.WindowsIdentity]::GetCurrent().User.Value",
            )?;
            match Account::parse_id(out.trim())? {
                a @ Account::Sid(_) => Some(a),
                Account::Uid(_) => None,
            }
        })
        .clone()
    }

    /// `netstat -ano`'s output, from System32 by absolute path; `None` if
    /// it failed or overran [`NETSTAT_LIMIT`].
    fn netstat() -> Option<String> {
        let root = std::env::var_os("SystemRoot")?;
        let exe = Path::new(&root).join(r"System32\NETSTAT.EXE");
        let mut child = Command::new(exe)
            .arg("-ano")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(NO_WINDOW)
            .spawn()
            .ok()?;
        let stdout = child.stdout.take()?;
        let reader = std::thread::spawn(move || {
            let mut out = Vec::new();
            let _ = stdout.take(4 * 1024 * 1024).read_to_end(&mut out);
            out
        });
        let until = Instant::now() + NETSTAT_LIMIT;
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                // Pacing the poll of a running child, not waiting for it
                // to have finished.
                Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        };
        let out = reader.join().ok()?;
        if !status.success() {
            return None;
        }
        Some(super::decode_netstat(&out))
    }

    /// Every listener on `port` and the account or program behind each,
    /// through one PowerShell call.
    fn read(port: u16) -> Option<Listening> {
        // `self <sid>` first, then one line a listener, its fields split by
        // a tab: address, pid, owner SID (empty where it can't be read),
        // and, only without a SID, the process's creation time in ticks,
        // its session and its executable path (each empty where it can't
        // be read); then `qwinsta console`'s lines, each after `q` and a
        // tab, for the active console session (none where it's missing or
        // fails, so no console session is read); then `end`. No double quotes, which
        // argument quoting could mangle. An error from the cmdlet but "no
        // match" prints no `end`.
        let script = format!(
            "'self ' + [Security.Principal.WindowsIdentity]::GetCurrent().User.Value; \
             $t = [string][char]9; \
             $c = @(Get-NetTCPConnection -State Listen -LocalPort {port} \
             -ErrorAction SilentlyContinue -ErrorVariable e); \
             if (@($e | Where-Object {{ $_.CategoryInfo.Category -ne 'ObjectNotFound' }}).Count) \
             {{ 'failed'; exit }}; \
             $c | ForEach-Object {{ $s = ''; $p = ''; $k = ''; $n = ''; $w = $null; \
             try {{ $w = Get-CimInstance Win32_Process -Filter ('ProcessId=' + $_.OwningProcess) \
             -ErrorAction Stop }} catch {{ $w = $null }}; \
             if ($w) {{ try {{ $s = [string]($w | Invoke-CimMethod -MethodName GetOwnerSid \
             -ErrorAction Stop).Sid }} catch {{ $s = '' }}; \
             if (-not $s) {{ $p = [string]$w.ExecutablePath; \
             $n = [string]$w.SessionId; \
             try {{ $k = [string]$w.CreationDate.ToUniversalTime().Ticks }} catch {{ $k = '' }} }} }}; \
             [string]$_.LocalAddress + $t + [string]$_.OwningProcess + $t + $s + $t + $k + $t + $n + $t + $p }}; \
             $qw = $env:SystemRoot + '\\System32\\qwinsta.exe'; \
             if (Test-Path -LiteralPath $qw) {{ try {{ & $qw console 2>$null | \
             ForEach-Object {{ 'q' + $t + [string]$_ }} }} catch {{ }} }}; 'end'"
        );
        let out = crate::supervise::pidfile::windows::powershell(&script)?;
        let mut seen = super::parse_windows(&out)?;
        // A program path is kept only when it resolves to itself.
        for h in &mut seen.holders {
            if let Some(p) = h.program.take() {
                h.program = resolves_to_itself(&p.path).then_some(p);
            }
        }
        Some(seen)
    }

    pub(super) fn account_name(account: &Account) -> Option<String> {
        let Account::Sid(sid) = account else {
            return None;
        };
        // The SID was parsed to `S-1-` and digits, so it can't break out
        // of the quotes.
        let script = format!(
            "(New-Object Security.Principal.SecurityIdentifier('{sid}'))\
             .Translate([Security.Principal.NTAccount]).Value"
        );
        let out = crate::supervise::pidfile::windows::powershell(&script)?;
        let name = out.trim();
        (!name.is_empty() && name.lines().count() == 1).then(|| name.to_owned())
    }

    pub(super) fn program_installed(path: &str, relative: &str) -> bool {
        if !resolves_to_itself(path) {
            return false;
        }
        let roots: Vec<String> = ["ProgramFiles", "ProgramFiles(x86)"]
            .iter()
            .filter_map(|v| std::env::var(v).ok())
            .filter_map(|r| canonical(&r))
            .collect();
        super::program_under(path, &roots, relative)
    }

    /// Whether `path` is the path the system resolves it to: no link,
    /// junction or short name in it, and the case as stored.
    fn resolves_to_itself(path: &str) -> bool {
        canonical(path).is_some_and(|c| c == path.strip_prefix(r"\\?\").unwrap_or(path))
    }

    /// The resolved path, without its `\\?\` prefix.
    fn canonical(path: &str) -> Option<String> {
        let c = std::fs::canonicalize(path).ok()?;
        let c = c.to_str()?;
        Some(c.strip_prefix(r"\\?\").unwrap_or(c).to_owned())
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn a_listener_in_this_process_runs_under_its_own_account() {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = l.local_addr().unwrap().port();
            let got = super::listening(port).unwrap();
            let at = "127.0.0.1".parse().unwrap();
            assert_eq!(
                super::super::judge(Some(&got), at, None),
                super::super::Verdict::Trusted
            );
        }

        #[test]
        fn a_connection_to_this_process_is_trusted() {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let server = l.local_addr().unwrap();
            let c = std::net::TcpStream::connect(server).unwrap();
            let got = super::peer(
                c.local_addr().unwrap(),
                server,
                std::time::SystemTime::now(),
            )
            .unwrap();
            assert_eq!(got.holders.len(), 1);
            assert_eq!(
                super::super::judge(Some(&got), server.ip(), None),
                super::super::Verdict::Trusted
            );
            assert!(
                super::host_addresses()
                    .unwrap()
                    .iter()
                    .any(|a| a.is_loopback())
            );
        }

        #[test]
        fn this_programs_own_path_resolves_to_itself_but_isnt_under_program_files() {
            let exe = std::env::current_exe().unwrap();
            let c = std::fs::canonicalize(&exe).unwrap();
            let c = c.to_str().unwrap();
            let c = c.strip_prefix(r"\\?\").unwrap_or(c);
            assert!(super::resolves_to_itself(c));
            assert!(!super::program_installed(c, r"qBittorrent\qbittorrent.exe"));
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod imp {
    use std::net::{IpAddr, SocketAddr};

    use super::{Account, Listening};

    pub(super) fn listening(_port: u16) -> Option<Listening> {
        None
    }

    pub(super) fn peer(
        _local: SocketAddr,
        _remote: SocketAddr,
        _since: std::time::SystemTime,
    ) -> Option<Listening> {
        None
    }

    /// No companion runs natively here, and loopback alone counts as this
    /// machine (runner, step 0).
    pub(super) fn host_addresses() -> Option<Vec<IpAddr>> {
        Some(Vec::new())
    }

    pub(super) fn account_name(_account: &Account) -> Option<String> {
        None
    }

    pub(super) fn program_installed(_path: &str, _relative: &str) -> bool {
        false
    }
}

/// The user name for `uid` in an `/etc/passwd` text: the first line whose
/// third field is `uid`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn name_in_passwd(passwd: &str, uid: u32) -> Option<String> {
    passwd.lines().find_map(|line| {
        let mut f = line.split(':');
        let name = f.next()?;
        let id: u32 = f.nth(1)?.parse().ok()?;
        (id == uid && !name.is_empty()).then(|| name.to_owned())
    })
}

/// Reads the Windows script's lines ([`imp::listening`]'s notes): `self
/// <sid>`, then `<address>\t<pid>\t<sid>\t<created>\t<session>\t<path>` a
/// listener, then `q\t<line>` for each line `qwinsta console` printed, then
/// `end`. Anything else is `None`. A listener of the System process
/// (process id 4) is read with no account and no program, so it can't be
/// told.
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_windows(out: &str) -> Option<Listening> {
    let mut lines = out
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.trim().is_empty());
    let own = match Account::parse_id(lines.next()?.trim().strip_prefix("self ")?)? {
        a @ Account::Sid(_) => a,
        Account::Uid(_) => return None,
    };
    let mut lines: Vec<&str> = lines.collect();
    if lines.pop().map(str::trim) != Some("end") {
        return None;
    }
    let mut holders = Vec::new();
    let mut console = None;
    for line in lines {
        if let Some(q) = line.strip_prefix("q\t") {
            console = console.or_else(|| console_session(q));
            continue;
        }
        let f: Vec<&str> = line.split('\t').collect();
        let [addr, pid, sid, created, session, path] = f.as_slice() else {
            return None;
        };
        let bound: IpAddr = addr.trim().parse().ok()?;
        let pid: u32 = pid.trim().parse().ok()?;
        if pid == SYSTEM_PID {
            holders.push(Holder {
                bound,
                account: None,
                program: None,
                kin: Kin::Apart,
            });
            continue;
        }
        let account = match sid.trim() {
            "" => None,
            s => match Account::parse_id(s)? {
                a @ Account::Sid(_) => Some(a),
                Account::Uid(_) => return None,
            },
        };
        let program = match (*path, created.trim(), session.trim(), &account) {
            ("", _, _, _) | (_, _, _, Some(_)) => None,
            // A path without its run can't stand for one.
            (_, "", _, None) | (_, _, "", None) => None,
            (p, c, n, None) if text_ok(p) => Some(Program {
                path: p.to_owned(),
                pid,
                created: digits(c)?,
                session: digits(n)?.try_into().ok()?,
            }),
            _ => return None,
        };
        holders.push(Holder {
            bound,
            account,
            program,
            kin: Kin::Apart,
        });
    }
    Some(Listening {
        own,
        holders,
        console,
    })
}

/// The TCP listeners on `port` in `netstat -ano`'s output: the address
/// each is bound to and its process id. A listener is a TCP row whose
/// foreign address is a wildcard with port 0; the state column, which is
/// in the system's language, isn't read. `None` when a TCP row can't be
/// read, so nothing on the port is missed.
#[cfg_attr(not(windows), allow(dead_code))]
fn netstat_listeners(out: &str, port: u16) -> Option<Vec<(IpAddr, u32)>> {
    let mut found = Vec::new();
    for line in out.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.first() != Some(&"TCP") {
            continue;
        }
        if f.len() < 4 {
            return None;
        }
        let local: std::net::SocketAddr = f[1].parse().ok()?;
        let foreign: std::net::SocketAddr = f[2].parse().ok()?;
        let pid: u32 = f[f.len() - 1].parse().ok()?;
        if foreign.port() != 0 || !foreign.ip().is_unspecified() || local.port() != port {
            continue;
        }
        found.push((local.ip(), pid));
    }
    Some(found)
}

/// The creation time a process read by id printed on its `c` line (in
/// .NET ticks, UTC; `None` when it's missing, empty or not plain digits),
/// and the rest of the output without that line.
#[cfg_attr(not(windows), allow(dead_code))]
fn split_created(out: &str) -> (Option<u64>, String) {
    let mut created = None;
    let mut seen = false;
    let mut rest = String::new();
    for line in out.lines() {
        match line.trim_end_matches('\r').strip_prefix("c\t") {
            Some(c) => {
                // More than one: it can't be told which.
                created = if seen { None } else { digits(c.trim()) };
                seen = true;
            }
            None => {
                rest.push_str(line);
                rest.push('\n');
            }
        }
    }
    (created, rest)
}

/// Whether a process created at `created` (.NET ticks, UTC) existed when a
/// connection began at `since`.
#[cfg_attr(not(windows), allow(dead_code))]
fn created_by(created: u64, since: SystemTime) -> bool {
    /// Ticks from 0001-01-01 to 1970-01-01.
    const EPOCH: u64 = 62_135_596_800 * 10_000_000;
    let Ok(d) = since.duration_since(SystemTime::UNIX_EPOCH) else {
        return false;
    };
    let Some(since) = u64::try_from(d.as_nanos() / 100)
        .ok()
        .and_then(|t| t.checked_add(EPOCH))
    else {
        return false;
    };
    created <= since
}

/// `netstat`'s output as text. It's written in the console's code page,
/// with localized headers and states; only its ASCII fields (the protocol,
/// the addresses and the process id) are read, so anything else is marked
/// as replaced.
#[cfg_attr(not(windows), allow(dead_code))]
fn decode_netstat(out: &[u8]) -> String {
    String::from_utf8_lossy(out).into_owned()
}

/// The process ids on the server side of the connection from `client` to
/// `server` in `netstat -ano`'s output: TCP rows whose local address is
/// `server` and foreign address `client` (IPv4-mapped forms counting as
/// the IPv4 address). The state column, in the system's language, isn't
/// read. `None` when a TCP row can't be read.
#[cfg_attr(not(windows), allow(dead_code))]
fn netstat_connection(out: &str, server: SocketAddr, client: SocketAddr) -> Option<Vec<u32>> {
    let same = |a: SocketAddr, b: SocketAddr| {
        a.port() == b.port() && a.ip().to_canonical() == b.ip().to_canonical()
    };
    let mut found = Vec::new();
    for line in out.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        if f.first() != Some(&"TCP") {
            continue;
        }
        if f.len() < 4 {
            return None;
        }
        let local: SocketAddr = f[1].parse().ok()?;
        let foreign: SocketAddr = f[2].parse().ok()?;
        let pid: u32 = f[f.len() - 1].parse().ok()?;
        if same(local, server) && same(foreign, client) {
            found.push(pid);
        }
    }
    Some(found)
}

/// The active console session's id from one line `qwinsta console` printed:
/// the line whose session name is `console` (after a `>` that marks the
/// caller's own), then its id, the first field when no user is signed in
/// and the second when one is. Session 0 (services) is never the console's.
#[cfg_attr(not(windows), allow(dead_code))]
fn console_session(line: &str) -> Option<u32> {
    let f: Vec<&str> = line.split_whitespace().collect();
    let name = f.first()?.trim_start_matches('>');
    if !name.eq_ignore_ascii_case("console") {
        return None;
    }
    let id = match f.get(2).and_then(|t| digits(t)) {
        Some(id) => id,
        None => digits(f.get(1)?)?,
    };
    u32::try_from(id).ok().filter(|&id| id != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    /// The console session the tests' Windows listeners run in.
    const CONSOLE: u32 = 1;

    /// A run of the program at `path`: process 40, created at tick 7, in
    /// the console session.
    fn run(path: &str) -> Program {
        Program {
            path: path.to_owned(),
            pid: 40,
            created: 7,
            session: CONSOLE,
        }
    }

    fn holder(bound: &str, account: Option<Account>, program: Option<&str>) -> Holder {
        Holder {
            bound: ip(bound),
            account,
            program: program.map(run),
            kin: Kin::Apart,
        }
    }

    #[test]
    fn account_ids_round_trip_and_only_root_and_local_system_are_privileged() {
        for a in [
            Account::Uid(0),
            Account::Uid(1000),
            Account::Sid("S-1-5-18".into()),
            Account::Sid("S-1-5-21-1-2-3-1001".into()),
        ] {
            assert_eq!(Account::parse_id(&a.id()), Some(a.clone()));
            let l = Listener::Account(a);
            assert_eq!(Listener::parse(l.kind(), &l.id()), Some(l));
        }
        assert!(Account::Uid(0).privileged());
        assert!(Account::Sid("S-1-5-18".into()).privileged());
        assert!(!Account::Uid(1).privileged());
        // LocalService and NetworkService are shared by other services.
        assert!(!Account::Sid("S-1-5-19".into()).privileged());
        assert!(!Account::Sid("S-1-5-20".into()).privileged());
        for bad in [
            "",
            "-1",
            "S-1-",
            "S-1-5--1",
            "S-2-5",
            "S-1-5-x",
            "12345678901",
            "s-1-5-18",
        ] {
            assert_eq!(Account::parse_id(bad), None, "{bad}");
        }
        let p = Listener::Program(run(r"C:\Program Files\qBittorrent\qbittorrent.exe"));
        assert_eq!(
            p.id(),
            r"40:7:1:C:\Program Files\qBittorrent\qbittorrent.exe"
        );
        assert_eq!(Listener::parse("program", &p.id()), Some(p));
        for bad in [
            "",
            "40:7:1:",
            "40::1:C:\\x.exe",
            "40:7::C:\\x.exe",
            "40:7:C:\\x.exe",
            "x:7:1:C:\\x.exe",
            "40:7:1:a\nb",
            "C:\\x.exe",
        ] {
            assert_eq!(Listener::parse("program", bad), None, "{bad:?}");
        }
        assert_eq!(Listener::parse("pid", "40"), None);
    }

    #[test]
    fn loopback_is_what_the_guard_calls_loopback() {
        for l in [
            "127.0.0.1",
            "127.0.1.1",
            "::1",
            "::ffff:127.0.0.1",
            "::7f00:1",
            "64:ff9b::7f00:1",
            "2002:7f00:1::",
        ] {
            assert!(is_loopback(ip(l)), "{l}");
        }
        for n in ["10.0.0.5", "::", "0.0.0.0", "2606:2800:220:1::1"] {
            assert!(!is_loopback(ip(n)), "{n}");
        }
    }

    /// A companion under Lodestar's own account is trusted on the port it
    /// runs on, and is never one to approve.
    #[test]
    fn a_companion_is_trusted_only_as_the_run_on_its_port() {
        let at = ip("127.0.0.1");
        let seen = |own: u32, kin: Kin| Listening {
            own: Account::Uid(own),
            holders: vec![Holder {
                kin,
                ..holder("127.0.0.1", Some(Account::Uid(own)), None)
            }],
            console: None,
        };
        // As root too.
        for own in [7, 0] {
            let approved = Listener::Account(Account::Uid(own));
            let judged = |l: Listening| judge(Some(&l), at, Some(&approved));
            assert_eq!(judged(seen(own, Kin::Apart)), Verdict::Trusted);
            assert_eq!(judged(seen(own, Kin::Child(40))), Verdict::Untrusted(None));
            assert_eq!(judged(seen(own, Kin::Unknown)), Verdict::Unverified);
            let on = |kin, run| judged(seen(own, kin).with_run(run));
            assert_eq!(on(Kin::Child(40), Some(40)), Verdict::Trusted);
            assert_eq!(on(Kin::Child(40), Some(41)), Verdict::Untrusted(None));
            assert_eq!(on(Kin::Child(40), None), Verdict::Untrusted(None));
            assert_eq!(on(Kin::Unknown, Some(40)), Verdict::Unverified);
        }
        // Beside another account's listener, nothing is named to approve.
        let mut both = seen(7, Kin::Child(40));
        both.holders
            .push(holder("0.0.0.0", Some(Account::Uid(8)), None));
        assert_eq!(judge(Some(&both), at, None), Verdict::Untrusted(None));
    }

    #[test]
    fn which_listeners_take_an_address() {
        let v4 = ip("127.0.0.1");
        let v6 = ip("::1");
        assert!(takes(ip("127.0.0.1"), v4));
        assert!(takes(ip("0.0.0.0"), v4));
        assert!(takes(ip("::"), v4));
        assert!(takes(ip("::ffff:127.0.0.1"), v4));
        assert!(takes(ip("::ffff:0.0.0.0"), v4));
        assert!(!takes(ip("127.0.0.2"), v4));
        assert!(!takes(ip("::1"), v4));
        assert!(takes(ip("127.0.1.1"), ip("127.0.1.1")));
        assert!(takes(ip("::1"), v6));
        assert!(takes(ip("::"), v6));
        assert!(!takes(ip("0.0.0.0"), v6));
        assert!(!takes(ip("127.0.0.1"), v6));
        assert!(!takes(ip("::ffff:127.0.0.1"), v6));
        // The same for IPv4 asked for in its mapped form.
        let mapped = ip("::ffff:127.0.0.1");
        for bound in ["127.0.0.1", "0.0.0.0", "::", "::ffff:127.0.0.1"] {
            assert!(takes(ip(bound), mapped), "{bound}");
        }
        for bound in ["127.0.0.2", "::1", "::ffff:127.0.0.2"] {
            assert!(!takes(ip(bound), mapped), "{bound}");
        }
    }

    #[test]
    fn a_listener_is_trusted_only_under_an_account_lodestar_trusts() {
        let v4 = ip("127.0.0.1");
        let own = Account::Uid(5);
        let other = Account::Uid(6);
        let seen = |holders| Listening {
            own: own.clone(),
            holders,
            console: Some(CONSOLE),
        };
        let ours = seen(vec![holder("127.0.0.1", Some(own.clone()), None)]);
        assert_eq!(judge(Some(&ours), v4, None), Verdict::Trusted);
        let root = seen(vec![holder("0.0.0.0", Some(Account::Uid(0)), None)]);
        assert_eq!(judge(Some(&root), v4, None), Verdict::Trusted);
        let theirs = seen(vec![holder("127.0.0.1", Some(other.clone()), None)]);
        let them = Listener::Account(other.clone());
        assert_eq!(
            judge(Some(&theirs), v4, None),
            Verdict::Untrusted(Some(them.clone()))
        );
        assert_eq!(judge(Some(&theirs), v4, Some(&them)), Verdict::Trusted);
        // An approval for another account doesn't carry over.
        let third = Listener::Account(Account::Uid(7));
        assert_eq!(
            judge(Some(&theirs), v4, Some(&third)),
            Verdict::Untrusted(Some(them.clone()))
        );
        // One other listener beside ours is enough to refuse.
        let both = seen(vec![
            holder("127.0.0.1", Some(own.clone()), None),
            holder("::", Some(other.clone()), None),
        ]);
        assert_eq!(
            judge(Some(&both), v4, None),
            Verdict::Untrusted(Some(them.clone()))
        );
        let two = seen(vec![
            holder("127.0.0.1", Some(other.clone()), None),
            holder("::", Some(Account::Uid(7)), None),
        ]);
        assert_eq!(
            judge(Some(&two), v4, Some(&them)),
            Verdict::Untrusted(Some(third))
        );
        assert_eq!(judge(Some(&two), v4, None), Verdict::Untrusted(None));
        // A listener that doesn't take the address doesn't count.
        let elsewhere = seen(vec![holder("::1", Some(other.clone()), None)]);
        assert_eq!(judge(Some(&elsewhere), v4, None), Verdict::Nobody);
        // What can't be read.
        assert_eq!(judge(None, v4, Some(&them)), Verdict::Unverified);
        let unread = seen(vec![
            holder("127.0.0.1", Some(own.clone()), None),
            holder("127.0.0.1", None, None),
        ]);
        assert_eq!(judge(Some(&unread), v4, None), Verdict::Unverified);
        // A program stands in only where the account can't be read.
        let path = r"C:\Program Files\qBittorrent\qbittorrent.exe";
        let prog = seen(vec![holder("0.0.0.0", None, Some(path))]);
        let p = Listener::Program(run(path));
        assert_eq!(
            judge(Some(&prog), v4, None),
            Verdict::Untrusted(Some(p.clone()))
        );
        assert_eq!(judge(Some(&prog), v4, Some(&p)), Verdict::Trusted);
        // An approval holds for that run alone: another process, or the
        // same id created again, is refused with that run named.
        for other in [
            Program {
                pid: 41,
                ..run(path)
            },
            Program {
                created: 8,
                ..run(path)
            },
        ] {
            let again = seen(vec![Holder {
                bound: ip("0.0.0.0"),
                account: None,
                program: Some(other.clone()),
                kin: Kin::Apart,
            }]);
            assert_eq!(
                judge(Some(&again), v4, Some(&p)),
                Verdict::Untrusted(Some(Listener::Program(other)))
            );
        }
        assert_eq!(
            judge(Some(&theirs), v4, Some(&p)),
            Verdict::Untrusted(Some(them))
        );
        // A program outside the active console session, or with no console
        // session read, can't be told, approved or not.
        let elsewhere = Program {
            session: 2,
            ..run(path)
        };
        let away = seen(vec![Holder {
            bound: ip("0.0.0.0"),
            account: None,
            program: Some(elsewhere.clone()),
            kin: Kin::Apart,
        }]);
        assert_eq!(judge(Some(&away), v4, None), Verdict::Unverified);
        assert_eq!(
            judge(Some(&away), v4, Some(&Listener::Program(elsewhere))),
            Verdict::Unverified
        );
        let no_console = Listening {
            console: None,
            ..prog.clone()
        };
        assert_eq!(judge(Some(&no_console), v4, Some(&p)), Verdict::Unverified);
    }

    proptest::proptest! {
        /// Whatever the listeners, a request is trusted only when every
        /// one that takes the address is ours, root's or the approved one.
        #[test]
        fn trusted_only_when_every_listener_is(
            uids in proptest::collection::vec(proptest::option::of(0u32..6), 0..6),
            approved in proptest::option::of(1u32..6),
        ) {
            let own = Account::Uid(1);
            let seen = Listening {
                own: own.clone(),
                holders: uids
                    .iter()
                    .map(|u| holder("127.0.0.1", u.map(Account::Uid), None))
                    .collect(),
                console: None,
            };
            let approved = approved.map(|u| Listener::Account(Account::Uid(u)));
            let got = judge(Some(&seen), ip("127.0.0.1"), approved.as_ref());
            let ok = |u: &Option<u32>| match u {
                Some(0 | 1) => true,
                Some(u) => approved == Some(Listener::Account(Account::Uid(*u))),
                None => false,
            };
            let want_trusted = !uids.is_empty() && uids.iter().all(ok);
            proptest::prop_assert_eq!(got == Verdict::Trusted, want_trusted);
            if uids.is_empty() {
                proptest::prop_assert_eq!(got, Verdict::Nobody);
            } else if uids.iter().any(Option::is_none) {
                proptest::prop_assert_eq!(got, Verdict::Unverified);
            }
        }
    }

    #[test]
    fn a_program_counts_only_at_its_place_under_program_files() {
        let roots = vec![
            r"C:\Program Files".to_owned(),
            r"C:\Program Files (x86)".to_owned(),
        ];
        let rel = r"qBittorrent\qbittorrent.exe";
        for ok in [
            r"C:\Program Files\qBittorrent\qbittorrent.exe",
            r"c:\program files\QBITTORRENT\qBittorrent.EXE",
            r"C:\Program Files (x86)\qBittorrent\qbittorrent.exe",
            r"\\?\C:\Program Files\qBittorrent\qbittorrent.exe",
        ] {
            assert!(program_under(ok, &roots, rel), "{ok}");
        }
        for bad in [
            r"C:\Users\x\qBittorrent\qbittorrent.exe",
            r"C:\Program Files\qBittorrent\bin\qbittorrent.exe",
            r"C:\Program Files\qbittorrent.exe",
            r"C:\PROGRA~1\qBittorrent\qbittorrent.exe",
            r"C:\Program Files\qBittorrent\..\qBittorrent\qbittorrent.exe",
            r"C:\Program Files\.\qBittorrent\qbittorrent.exe",
            r"C:\Program Files\\qBittorrent\qbittorrent.exe",
            r"C:\Program Files\qBittorrent\qbittorrent.exe:ads",
            r"C:/Program Files/qBittorrent/qbittorrent.exe",
            r"D:\Program Files\qBittorrent\qbittorrent.exe",
            "",
        ] {
            assert!(!program_under(bad, &roots, rel), "{bad}");
        }
        assert!(!program_under(
            r"C:\Program Files\qBittorrent\qbittorrent.exe",
            &[],
            rel
        ));
    }

    #[test]
    fn windows_lines_are_read_with_their_owner_or_program() {
        let me = "S-1-5-80-1-2-3-4-5";
        let other = "S-1-5-21-10-20-30-1001";
        let path = r"C:\Program Files\qBittorrent\qbittorrent.exe";
        let got = parse_windows(&format!(
            "self {me}\r\n127.0.0.1\t40\t{other}\t\t\t\r\n::\t40\t\t7\t1\t{path}\r\n0.0.0.0\t42\t\t\t\t\r\n0.0.0.0\t43\t\t\t1\t{path}\r\n0.0.0.0\t44\t\t7\t\t{path}\r\nq\t SESSIONNAME       USERNAME                 ID  STATE   TYPE        DEVICE\r\nq\t console           alice                     1  Active\r\nend\r\n"
        ))
        .unwrap();
        assert_eq!(got.own, Account::Sid(me.into()));
        assert_eq!(got.console, Some(CONSOLE));
        assert_eq!(
            got.holders,
            vec![
                holder("127.0.0.1", Some(Account::Sid(other.into())), None),
                holder("::", None, Some(path)),
                holder("0.0.0.0", None, None),
                // A path without its creation time or its session stands
                // for nothing.
                holder("0.0.0.0", None, None),
                holder("0.0.0.0", None, None),
            ]
        );
        let none = parse_windows(&format!("self {me}\nend")).unwrap();
        assert_eq!((none.holders, none.console), (vec![], None));
        // A path beside a SID is set aside.
        let both = parse_windows(&format!(
            "self {me}\n127.0.0.1\t40\t{other}\t7\t1\t{path}\nend"
        ))
        .unwrap();
        assert_eq!(both.holders[0].program, None);
        // The System process's listeners can't be told, whatever is read.
        let system = parse_windows(&format!(
            "self {me}\n0.0.0.0\t4\tS-1-5-18\t\t\t\n0.0.0.0\t4\t\t7\t1\t{path}\nq\t console 1 Conn\nend"
        ))
        .unwrap();
        assert_eq!(
            system.holders,
            vec![holder("0.0.0.0", None, None), holder("0.0.0.0", None, None)]
        );
        assert_eq!(
            judge(Some(&system), ip("127.0.0.1"), None),
            Verdict::Unverified
        );
        for bad in [
            "127.0.0.1\t40\tS-1-5-18\t\t\t\nend".to_owned(),
            format!("self {me}\n127.0.0.1\t40\tS-1-5-18\t\t\t\n"),
            format!("self {me}\nfailed"),
            "self 1000\nend".to_owned(),
            format!("self {me}\n127.0.0.1\t40\t1000\t\t\t\nend"),
            format!("self {me}\nlocalhost\t40\tS-1-5-18\t\t\t\nend"),
            format!("self {me}\n127.0.0.1\tx\tS-1-5-18\t\t\t\nend"),
            format!("self {me}\n127.0.0.1\t40\tS-1-5-18\t\t\nend"),
            format!("self {me}\n127.0.0.1\t40\tS-1-x\t\t\t\nend"),
            format!("self {me}\n127.0.0.1\t40\t\t7\t1\ta\x1bb\nend"),
            format!("self {me}\n127.0.0.1\t40\t\tx\t1\t{path}\nend"),
            format!("self {me}\n127.0.0.1\t40\t\t7\tx\t{path}\nend"),
        ] {
            assert_eq!(parse_windows(&bad), None, "{bad:?}");
        }
    }

    #[test]
    fn netstat_rows_are_read_as_listeners() {
        let out = "\r\nActive Connections\r\n\r\n  Proto  Local Address          Foreign Address        State           PID\r\n\
  TCP    0.0.0.0:135            0.0.0.0:0              LISTENING       1000\r\n\
  TCP    127.0.0.1:8080         0.0.0.0:0              ABHÖREN         40\r\n\
  TCP    127.0.0.1:8080         127.0.0.1:50123        ESTABLISHED     40\r\n\
  TCP    127.0.0.1:50123        127.0.0.1:8080         ESTABLISHED     41\r\n\
  TCP    [::]:8080              [::]:0                 LISTENING       42\r\n\
  TCP    [::1]:8081             [::]:0                 LISTENING       43\r\n\
  UDP    0.0.0.0:8080           *:*                                    44\r\n";
        assert_eq!(
            netstat_listeners(out, 8080),
            Some(vec![(ip("127.0.0.1"), 40), (ip("::"), 42)])
        );
        assert_eq!(netstat_listeners(out, 8081), Some(vec![(ip("::1"), 43)]));
        assert_eq!(netstat_listeners(out, 9), Some(vec![]));
        // A TCP row that can't be read: nothing is told.
        for bad in [
            "  TCP    127.0.0.1:8080\r\n",
            "  TCP    localhost:8080   0.0.0.0:0   LISTENING   40\r\n",
            "  TCP    127.0.0.1:8080   0.0.0.0:0   LISTENING   x\r\n",
        ] {
            assert_eq!(netstat_listeners(bad, 8080), None, "{bad:?}");
        }
    }

    #[test]
    fn netstat_rows_name_the_peers_process() {
        let out = "\r\nActive Connections\r\n\r\n  Proto  Local Address          Foreign Address        State           PID\r\n\
  TCP    127.0.0.1:8080         0.0.0.0:0              LISTENING       40\r\n\
  TCP    127.0.0.1:8080         127.0.0.1:50123        ESTABLISHED     40\r\n\
  TCP    127.0.0.1:50123        127.0.0.1:8080         ESTABLISHED     41\r\n\
  TCP    127.0.0.1:8080         127.0.0.1:50124        HERGESTELLT     45\r\n\
  TCP    [::ffff:127.0.0.1]:8081  [::ffff:127.0.0.1]:50125  ESTABLISHED  46\r\n\
  TCP    [::1]:8082             [::1]:50126            ESTABLISHED     47\r\n\
  UDP    127.0.0.1:8080         *:*                                    44\r\n";
        let sa = |s: &str| s.parse::<SocketAddr>().unwrap();
        let conn = |server: &str, client: &str| netstat_connection(out, sa(server), sa(client));
        assert_eq!(conn("127.0.0.1:8080", "127.0.0.1:50123"), Some(vec![40]));
        assert_eq!(conn("127.0.0.1:8080", "127.0.0.1:50124"), Some(vec![45]));
        // The client's own end isn't the server's.
        assert_eq!(conn("127.0.0.1:50123", "127.0.0.1:8080"), Some(vec![41]));
        // A mapped row is the IPv4 pair, and the other way round.
        assert_eq!(conn("127.0.0.1:8081", "127.0.0.1:50125"), Some(vec![46]));
        assert_eq!(conn("[::1]:8082", "[::1]:50126"), Some(vec![47]));
        assert_eq!(conn("127.0.0.1:8080", "127.0.0.1:59999"), Some(vec![]));
        for bad in [
            "  TCP    127.0.0.1:8080\r\n",
            "  TCP    127.0.0.1:8080   localhost:50123   ESTABLISHED   40\r\n",
            "  TCP    127.0.0.1:8080   127.0.0.1:50123   ESTABLISHED   x\r\n",
        ] {
            assert_eq!(
                netstat_connection(bad, sa("127.0.0.1:8080"), sa("127.0.0.1:50123")),
                None,
                "{bad:?}"
            );
        }
    }

    #[test]
    fn host_addresses_count_as_local() {
        let host = [ip("192.168.1.5"), ip("2001:db8::5"), ip("fe80::1")];
        for a in [
            "192.168.1.5",
            "::ffff:192.168.1.5",
            "2001:db8::5",
            "fe80::1",
            "127.0.0.2",
            "::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(is_local(ip(a), &host), "{a}");
        }
        for a in ["192.168.1.6", "10.0.0.1", "2001:db8::6", "8.8.8.8"] {
            assert!(!is_local(ip(a), &host), "{a}");
        }
    }

    /// A guard reading fixed answers: every peer held by `account`, on a
    /// host whose one other address is 192.168.1.5.
    fn guard(approved: Arc<Approved>, account: Option<Account>) -> PeerGuard {
        PeerGuard::new(approved)
            .with_host(|| vec![ip("192.168.1.5"), ip("127.0.0.1")])
            .with_read(Arc::new(move |_, remote: SocketAddr, _| {
                Some(Listening {
                    own: Account::Uid(7),
                    holders: vec![Holder {
                        bound: remote.ip(),
                        account: account.clone(),
                        program: None,
                        kin: Kin::Apart,
                    }],
                    console: None,
                })
            }))
    }

    /// A look keeps its turn until it ends, even when its caller has given
    /// up on it, and one whose turn doesn't come tells nothing.
    #[tokio::test]
    async fn looks_wait_their_turn() {
        let at_once = Arc::new(Semaphore::new(1));
        let (began, mut begun) = tokio::sync::mpsc::channel(1);
        let (go_on, told) = std::sync::mpsc::channel::<()>();
        let first = tokio::spawn({
            let at_once = Arc::clone(&at_once);
            async move {
                look_in(&at_once, Duration::ZERO, move || {
                    began.blocking_send(()).unwrap();
                    let _ = told.recv();
                    Some(1)
                })
                .await
            }
        });
        begun.recv().await.unwrap();
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        assert_eq!(look_in(&at_once, Duration::ZERO, || Some(2)).await, None);
        go_on.send(()).unwrap();
        let long = Duration::from_secs(60);
        assert_eq!(look_in(&at_once, long, || Some(3)).await, Some(3));
    }

    #[tokio::test]
    async fn the_guard_judges_peers_on_this_machine_alone() {
        let sa = |s: &str| s.parse::<SocketAddr>().unwrap();
        let approved = Arc::new(Approved::new());
        let from = sa("127.0.0.1:50000");
        let mine = guard(approved.clone(), Some(Account::Uid(7)));
        let root = guard(approved.clone(), Some(Account::Uid(0)));
        let other = guard(approved.clone(), Some(Account::Uid(1001)));
        let untold = guard(approved.clone(), None);
        for to in ["127.0.0.1:8080", "[::1]:8080", "192.168.1.5:8080"] {
            assert_eq!(
                mine.check(from, sa(to), SystemTime::now()).await,
                Ok(()),
                "{to}"
            );
            assert_eq!(
                root.check(from, sa(to), SystemTime::now()).await,
                Ok(()),
                "{to}"
            );
            assert_eq!(
                other.check(from, sa(to), SystemTime::now()).await,
                Err(ListenerRefusal::Untrusted),
                "{to}"
            );
            assert_eq!(
                untold.check(from, sa(to), SystemTime::now()).await,
                Err(ListenerRefusal::Unverified),
                "{to}"
            );
        }
        // A peer at the connection's own local address is on this machine.
        let lan = sa("10.1.2.3:50000");
        assert_eq!(
            other
                .check(lan, sa("10.1.2.3:8080"), SystemTime::now())
                .await,
            Err(ListenerRefusal::Untrusted)
        );
        // Elsewhere: not its concern, nothing read.
        assert_eq!(
            other
                .check(lan, sa("10.1.2.4:8080"), SystemTime::now())
                .await,
            Ok(())
        );
        assert_eq!(
            untold
                .check(from, sa("8.8.8.8:80"), SystemTime::now())
                .await,
            Ok(())
        );
        // The approved listener for that port, and only that port.
        approved.set(8080, Listener::Account(Account::Uid(1001)));
        assert_eq!(
            other
                .check(from, sa("127.0.0.1:8080"), SystemTime::now())
                .await,
            Ok(())
        );
        assert_eq!(
            other
                .check(from, sa("127.0.0.1:8081"), SystemTime::now())
                .await,
            Err(ListenerRefusal::Untrusted)
        );
        approved.set(8080, Listener::Account(Account::Uid(1002)));
        assert_eq!(
            other
                .check(from, sa("127.0.0.1:8080"), SystemTime::now())
                .await,
            Err(ListenerRefusal::Untrusted)
        );
        // Nothing live there, or a read that fails: can't be told.
        let empty = PeerGuard::new(approved.clone())
            .with_host(Vec::new)
            .with_read(Arc::new(|_, _, _| {
                Some(Listening {
                    own: Account::Uid(7),
                    holders: Vec::new(),
                    console: None,
                })
            }));
        assert_eq!(
            empty
                .check(from, sa("127.0.0.1:8080"), SystemTime::now())
                .await,
            Err(ListenerRefusal::Unverified)
        );
        let failed = PeerGuard::new(approved)
            .with_host(Vec::new)
            .with_read(Arc::new(|_, _, _| None));
        assert_eq!(
            failed
                .check(from, sa("127.0.0.1:8080"), SystemTime::now())
                .await,
            Err(ListenerRefusal::Unverified)
        );
        assert!(failed.is_local(ip("127.0.0.1")) && !failed.is_local(ip("192.168.1.5")));
        assert!(mine.is_local(ip("192.168.1.5")));
        // Interfaces that can't be read: every address that isn't public
        // is judged, and a public one isn't.
        let unread = PeerGuard::new(Arc::new(Approved::new()))
            .with_host_read(|| None)
            .with_read(Arc::new(|_, _, _| None));
        for to in [
            "10.1.2.4:8080",
            "192.168.7.7:80",
            "[fd00::1]:80",
            "100.64.0.9:80",
            "169.254.1.1:80",
        ] {
            assert_eq!(
                unread.check(lan, sa(to), SystemTime::now()).await,
                Err(ListenerRefusal::Unverified),
                "{to}"
            );
        }
        assert_eq!(
            unread.check(lan, sa("8.8.8.8:80"), SystemTime::now()).await,
            Ok(())
        );
        assert!(unread.is_local(ip("10.1.2.4")) && !unread.is_local(ip("8.8.8.8")));
        // A proxy's listener, judged ahead of connecting to it.
        let proxy = |account: Option<Account>, any: bool| {
            PeerGuard::new(Arc::new(Approved::new()))
                .with_host(|| vec![ip("192.168.1.5")])
                .with_listening(move |_| {
                    Some(Listening {
                        own: Account::Uid(7),
                        holders: any
                            .then(|| Holder {
                                bound: ip("0.0.0.0"),
                                account: account.clone(),
                                program: None,
                                kin: Kin::Apart,
                            })
                            .into_iter()
                            .collect(),
                        console: None,
                    })
                })
        };
        let at = sa("127.0.0.1:1080");
        assert_eq!(
            proxy(Some(Account::Uid(7)), true).listener(at).await,
            Ok(())
        );
        assert_eq!(
            proxy(Some(Account::Uid(1001)), true).listener(at).await,
            Err(ListenerRefusal::Untrusted)
        );
        assert_eq!(
            proxy(Some(Account::Uid(1001)), true)
                .listener(sa("192.168.1.5:1080"))
                .await,
            Err(ListenerRefusal::Untrusted)
        );
        assert_eq!(
            proxy(None, true).listener(at).await,
            Err(ListenerRefusal::Unverified)
        );
        // Nothing listening there: the connection will fail on its own.
        assert_eq!(proxy(None, false).listener(at).await, Ok(()));
        // Not on this machine: not its concern.
        assert_eq!(
            proxy(None, true).listener(sa("10.1.2.4:1080")).await,
            Ok(())
        );
    }

    /// `qwinsta` missing, failing or printing nothing: no console session
    /// is read, so a program can't be told, approved or not.
    #[test]
    fn no_console_session_read_leaves_a_program_untold() {
        let me = "S-1-5-80-1-2-3-4-5";
        let path = r"C:\Program Files\qBittorrent\qbittorrent.exe";
        let listener = format!("0.0.0.0\t40\t\t7\t1\t{path}");
        for tail in [
            String::new(),
            "q\t\n".to_owned(),
            "q\tNo session exists for console\n".to_owned(),
            "q\t SESSIONNAME  USERNAME  ID  STATE\n".to_owned(),
        ] {
            let seen = parse_windows(&format!("self {me}\n{listener}\n{tail}end")).unwrap();
            assert_eq!(seen.console, None, "{tail:?}");
            let p = Listener::Program(run(path));
            assert_eq!(
                judge(Some(&seen), ip("127.0.0.1"), Some(&p)),
                Verdict::Unverified,
                "{tail:?}"
            );
        }
    }

    #[test]
    fn the_console_session_is_read_from_its_line() {
        assert_eq!(
            console_session(" console           alice   1  Active"),
            Some(1)
        );
        assert_eq!(console_session(">console           1  Conn"), Some(1));
        assert_eq!(console_session(" Console  4  Active"), Some(4));
        // A user name of digits: the id is the field after it.
        assert_eq!(console_session(" console  1234  3  Active"), Some(3));
        for other in [
            " SESSIONNAME       USERNAME                 ID  STATE   TYPE        DEVICE",
            " services                                    0  Disc",
            " rdp-tcp#0         bob                       2  Active",
            " console           0  Conn",
            " console",
            "",
        ] {
            assert_eq!(console_session(other), None, "{other:?}");
        }
    }

    /// A localized `netstat`, in the console's code page (German, CP850):
    /// its ASCII fields are read through the replaced bytes.
    #[test]
    fn a_localized_netstat_is_read_by_its_ascii_fields() {
        let mut out: Vec<u8> = Vec::new();
        out.extend_from_slice(b"\r\nAktive Verbindungen\r\n\r\n  Proto  Lokale Adresse         Remoteadresse          Status           PID\r\n");
        // `ABH\x99REN`: CP850's \u{d6}.
        out.extend_from_slice(
            b"  TCP    127.0.0.1:8080         0.0.0.0:0              ABH\x99REN          40\r\n",
        );
        // `\x90tat` (French), `\x82` and Cyrillic in CP866 bytes, all as states.
        out.extend_from_slice(
            b"  TCP    127.0.0.1:8080         127.0.0.1:50123        HERGESTELLT\x82    41\r\n",
        );
        out.extend_from_slice(
            b"  TCP    127.0.0.1:8080         127.0.0.1:50124        \x90TABLI        42\r\n",
        );
        out.extend_from_slice(b"  TCP    127.0.0.1:8080         127.0.0.1:50125        \x93\xe1\xe2\xa0\xad      43\r\n");
        assert!(std::str::from_utf8(&out).is_err());
        let text = decode_netstat(&out);
        let sa = |s: &str| s.parse::<SocketAddr>().unwrap();
        assert_eq!(
            netstat_listeners(&text, 8080),
            Some(vec![(ip("127.0.0.1"), 40)])
        );
        for (client, pid) in [
            ("127.0.0.1:50123", 41),
            ("127.0.0.1:50124", 42),
            ("127.0.0.1:50125", 43),
        ] {
            assert_eq!(
                netstat_connection(&text, sa("127.0.0.1:8080"), sa(client)),
                Some(vec![pid]),
                "{client}"
            );
        }
    }

    /// `qwinsta` in another language: its header names differ and may hold
    /// replaced characters; the console line is read all the same.
    #[test]
    fn a_localized_qwinsta_still_names_the_console_session() {
        let me = "S-1-5-80-1-2-3-4-5";
        let listener = "127.0.0.1\t40\t\t7\t2\tC:\\x.exe";
        let localized = [
            "q\t SITZUNGSNAME      BENUTZERNAME             ID  STATUS  TYP        GER\u{fffd}T",
            "q\t>console           anna                      2  Aktiv",
        ]
        .join("\n");
        let seen = parse_windows(&format!("self {me}\n{listener}\n{localized}\nend")).unwrap();
        assert_eq!(seen.console, Some(2));
        let cyrillic = [
            "q\t \u{418}\u{41c}\u{42f} \u{421}\u{415}\u{410}\u{41d}\u{421}\u{410}  ID",
            "q\t console           2  \u{fffd}\u{fffd}",
        ]
        .join("\n");
        let seen = parse_windows(&format!("self {me}\n{listener}\n{cyrillic}\nend")).unwrap();
        assert_eq!(seen.console, Some(2));
    }

    #[test]
    fn a_process_created_after_the_connection_began_isnt_its_holder() {
        let at = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_797_414_338);
        let ticks = (62_135_596_800 + 1_797_414_338) * 10_000_000;
        assert!(created_by(ticks, at));
        assert!(created_by(ticks - 1, at));
        assert!(!created_by(ticks + 1, at));
        let out = "self S-1-5-18\n127.0.0.1\t40\tS-1-5-21-1\t\t\t\nc\t123\nend\n";
        let (created, rest) = split_created(out);
        assert_eq!(created, Some(123));
        assert!(!rest.contains("c\t"));
        assert!(parse_windows(&rest).is_some());
        // Missing, empty, not digits, or twice: it can't be told.
        for bad in ["", "c\t\n", "c\tx\n", "c\t1\nc\t1\n"] {
            let (created, _) = split_created(&format!("self S-1-5-18\n{bad}end\n"));
            assert_eq!(created, None, "{bad:?}");
        }
    }

    #[test]
    fn a_creation_time_reads_as_utc() {
        // 2026-12-16T09:45:38Z, in ticks.
        let ticks = (62_135_596_800 + 1_797_414_338) * 10_000_000 + 1234;
        assert_eq!(rfc3339_from_ticks(ticks), "2026-12-16T09:45:38Z");
        assert_eq!(rfc3339_from_ticks(0), "1970-01-01T00:00:00Z");
        assert_eq!(
            rfc3339_from_ticks((62_135_596_800 + 951_782_400) * 10_000_000),
            "2000-02-29T00:00:00Z"
        );
    }

    #[test]
    fn a_uid_is_named_from_passwd() {
        let passwd =
            "root:x:0:0:root:/root:/bin/sh\nbad line\nqbt:x:1001:1001::/home/qbt:/bin/sh\n";
        assert_eq!(name_in_passwd(passwd, 0).as_deref(), Some("root"));
        assert_eq!(name_in_passwd(passwd, 1001).as_deref(), Some("qbt"));
        assert_eq!(name_in_passwd(passwd, 5), None);
    }

    #[test]
    fn approvals_are_per_port_one_at_a_time() {
        let a = Approved::new();
        let x = Listener::Account(Account::Uid(6));
        let y = Listener::Account(Account::Uid(7));
        assert_eq!(a.get(8080), None);
        a.set(8080, x.clone());
        assert_eq!(a.get(8080), Some(x));
        assert_eq!(a.get(9696), None);
        a.set(8080, y.clone());
        assert_eq!(a.get(8080), Some(y));
        a.clear(8080);
        assert_eq!(a.get(8080), None);
    }
}
