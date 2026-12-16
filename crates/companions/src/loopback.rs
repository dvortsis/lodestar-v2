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
//! - **Untrusted:** at least one runs under another account. The one
//!   other listener, when there is exactly one, is named, so you can
//!   approve it.
//! - **Unverified:** a listener's account can't be read, nor (on Windows)
//!   a program path to approve in its place. Nothing is offered to
//!   approve.
//! - **Nobody:** nothing listens there.
//!
//! Approval is never automatic: [`Approved`] holds only what the caller
//! records, per port.
//!
//! **Where the accounts come from:**
//! - **Linux:** the `uid` column of `/proc/net/tcp` and `tcp6`, which the
//!   kernel fills in for every socket and shows to every user.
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
//! Every function here that reads the system blocks: call it from a
//! blocking thread.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Mutex, PoisonError};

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
}

/// Every listener on a port, and the account this process runs under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listening {
    pub own: Account,
    pub holders: Vec<Holder>,
    /// The active console session, where it could be read (Windows only).
    pub console: Option<u32>,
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
/// wildcard or mapped form. A dual-stack socket's v6-only flag can't be
/// seen, so an IPv6 wildcard counts.
pub fn takes(bound: IpAddr, to: IpAddr) -> bool {
    match (bound, to) {
        (IpAddr::V4(b), IpAddr::V4(t)) => b == t || b.is_unspecified(),
        (IpAddr::V6(b), IpAddr::V4(t)) => {
            b.is_unspecified()
                || b.to_ipv4_mapped()
                    .is_some_and(|m| m == t || m == Ipv4Addr::UNSPECIFIED)
        }
        (IpAddr::V6(b), IpAddr::V6(t)) => b == t || b == Ipv6Addr::UNSPECIFIED,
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
    /// one listener is, and `None` when several are.
    Untrusted(Option<Listener>),
    /// The listeners couldn't be read, or one's account (or program) can't
    /// be.
    Unverified,
}

/// The [`Verdict`] for a request to `to`, given who listens on its port
/// (`None` when that couldn't be read) and the listener approved for it.
pub fn judge(seen: Option<&Listening>, to: IpAddr, approved: Option<&Listener>) -> Verdict {
    let Some(seen) = seen else {
        return Verdict::Unverified;
    };
    let mut any = false;
    let mut others: Vec<Listener> = Vec::new();
    for h in seen.holders.iter().filter(|h| takes(h.bound, to)) {
        any = true;
        let who = match (&h.account, &h.program) {
            (Some(a), _) if a == &seen.own || a.privileged() => continue,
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
        (true, 0) => Verdict::Trusted,
        (true, 1) => Verdict::Untrusted(others.pop()),
        (true, _) => Verdict::Untrusted(None),
    }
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
                bound: b.parse().unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
                account: Some(own.clone()),
                program: None,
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
    use std::io::ErrorKind;
    use std::path::Path;

    use super::{Account, Holder, Listening};

    pub(super) fn listening(port: u16) -> Option<Listening> {
        let own = Account::Uid(rustix::process::geteuid().as_raw());
        listening_in(Path::new("/proc"), port, own)
    }

    /// The same against another `/proc` (tests).
    pub(super) fn listening_in(proc: &Path, port: u16, own: Account) -> Option<Listening> {
        let mut holders = Vec::new();
        for (file, v6) in [("net/tcp", false), ("net/tcp6", true)] {
            match fs::read_to_string(proc.join(file)) {
                Ok(text) => holders.extend(
                    crate::supervise::listener::bound_in_table(&text, v6, port)?
                        .into_iter()
                        .map(|(bound, uid)| Holder {
                            bound,
                            account: Some(Account::Uid(uid)),
                            program: None,
                        }),
                ),
                // A kernel without IPv6 has no tcp6.
                Err(e) if v6 && e.kind() == ErrorKind::NotFound => {}
                Err(_) => return None,
            }
        }
        Some(Listening {
            own,
            holders,
            console: None,
        })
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
                }]
            );
            let none = listening_in(dir.path(), 8081, Account::Uid(7)).unwrap();
            assert!(none.holders.is_empty());
            // A tcp6 that can't be read for another reason can't be told.
            fs::create_dir(net.join("tcp6")).unwrap();
            assert_eq!(listening_in(dir.path(), 8080, Account::Uid(7)), None);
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
    }
}

#[cfg(windows)]
mod imp {
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    use super::{Account, Holder, Listening};

    /// `CREATE_NO_WINDOW`.
    const NO_WINDOW: u32 = 0x0800_0000;
    /// How long `netstat` may take before it's killed.
    const NETSTAT_LIMIT: Duration = Duration::from_secs(10);

    pub(super) fn listening(port: u16) -> Option<Listening> {
        ours_alone(port).or_else(|| read(port))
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
        String::from_utf8(out).ok()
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
    use super::{Account, Listening};

    pub(super) fn listening(_port: u16) -> Option<Listening> {
        None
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
