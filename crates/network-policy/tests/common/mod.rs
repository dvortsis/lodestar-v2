//! What the Windows pin tests share (X-vpn-bind-win-proof,
//! `docs/decisions/2026-12-11-X-vpn-bind-win-proof.md`): the interfaces
//! they use, one case's socket and send, the table that runs and prints
//! cases, and the read-only and changing `Get-NetIPInterface` /
//! `Set-NetIPInterface` calls.
//!
//! Each test target uses part of it, so dead code is allowed here.

#![allow(dead_code)]

use std::fmt;
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6, TcpListener, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lodestar_network_policy::iface::{Guard, Interface, Link, pin_failure};
use socket2::{Domain, Socket, Type};

/// Every wait's deadline (runner/standards.md §2: at least 10 s).
pub const DEADLINE: Duration = Duration::from_secs(10);

/// The pause between two polls of a condition that has [`DEADLINE`].
const POLL: Duration = Duration::from_millis(100);

/// One line on the test's real stderr, past libtest's capture.
pub fn line(text: &str) {
    let _ = writeln!(io::stderr(), "{text}");
}

pub fn family(v6: bool) -> &'static str {
    if v6 { "IPv6" } else { "IPv4" }
}

pub fn unspecified(v6: bool) -> SocketAddr {
    if v6 {
        SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), 0)
    } else {
        SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0)
    }
}

/// A documentation address (RFC 5737 TEST-NET-1, RFC 3849): routed off
/// this machine by any default route, and answered by nothing.
pub fn off_box(v6: bool) -> SocketAddr {
    if v6 {
        "[2001:db8::1]:9".parse().unwrap()
    } else {
        "192.0.2.1:9".parse().unwrap()
    }
}

/// One entry of the system's interface list: an address and its index.
#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub ip: IpAddr,
    pub index: u32,
}

fn entries() -> Vec<Entry> {
    let mut all: Vec<Entry> = if_addrs::get_if_addrs()
        .expect("the system lists its interfaces")
        .into_iter()
        .filter(|i| i.is_oper_up())
        .filter_map(|i| {
            Some(Entry {
                ip: i.ip(),
                index: i.index.filter(|&n| n != 0)?,
                name: i.name,
            })
        })
        .collect();
    all.sort_by_key(|e| (e.index, e.ip));
    all
}

/// The source address this machine's routing table picks for
/// [`off_box`]. A UDP `connect` looks the route up and sends nothing.
fn routed_source(v6: bool) -> Result<IpAddr, String> {
    let socket = UdpSocket::bind(unspecified(v6)).map_err(|e| format!("bind: {e}"))?;
    socket
        .connect(off_box(v6))
        .map_err(|e| format!("no route off this machine: {e}"))?;
    let ip = socket
        .local_addr()
        .map_err(|e| format!("local address: {e}"))?
        .ip();
    if ip.is_loopback() || ip.is_unspecified() {
        return Err(format!("the route's source is {ip}"));
    }
    Ok(ip)
}

/// Runs a PowerShell `script` and returns its standard output, or why it
/// failed (it didn't start, or exited non-zero, with its standard error).
pub fn powershell(script: &str) -> Result<String, String> {
    let out = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
        .map_err(|e| format!("PowerShell didn't run: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "exit {:?}: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Runs a read-only PowerShell `script` and prints its output under
/// `title`.
pub fn print_powershell(title: &str, script: &str) {
    match powershell(script) {
        Ok(out) => {
            line(&format!("{title}:"));
            let mut any = false;
            for text in out.lines() {
                if !text.trim().is_empty() {
                    any = true;
                    line(&format!("  {text}"));
                }
            }
            if !any {
                line("  (none)");
            }
        }
        Err(why) => line(&format!("{title}: {why}")),
    }
}

/// Each interface's weak-host send, weak-host receive and forwarding
/// settings, read (not changed) through `Get-NetIPInterface`, and the
/// default routes, printed only. Forwarding on also makes Windows send
/// weak-host.
pub fn print_weak_host() {
    print_powershell(
        "Interfaces (Get-NetIPInterface)",
        "Get-NetIPInterface | Sort-Object ifIndex, AddressFamily | \
            Format-Table ifIndex, InterfaceAlias, AddressFamily, ConnectionState, \
            WeakHostSend, WeakHostReceive, Forwarding -AutoSize | Out-String -Width 200",
    );
    print_powershell(
        "Default routes (Get-NetRoute)",
        "Get-NetRoute -DestinationPrefix '0.0.0.0/0','::/0' -ErrorAction SilentlyContinue | \
            Sort-Object ifIndex | Format-Table ifIndex, InterfaceAlias, DestinationPrefix, \
            RouteMetric -AutoSize | Out-String -Width 200",
    );
}

/// The system's interface list as the test sees it: names, indexes and
/// the kind of each address, without the address itself.
pub fn print_entries() {
    line("Interfaces (if-addrs, up, with an index):");
    for e in entries() {
        let kind = match e.ip {
            ip if ip.is_loopback() => "loopback",
            IpAddr::V6(ip) if ip.is_unicast_link_local() => "link-local",
            _ => "unicast",
        };
        line(&format!(
            "  index {:>3}  {:<4}  {:<10}  {:?}",
            e.index,
            family(e.ip.is_ipv6()),
            kind,
            e.name
        ));
    }
}

/// One interface's host-model settings for one family, as
/// `Get-NetIPInterface` reports them: each `"Enabled"` or `"Disabled"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostModel {
    pub weak_host_send: &'static str,
    pub forwarding: &'static str,
}

impl HostModel {
    /// Strong-host send: neither weak-host send nor forwarding on.
    pub fn is_strong(&self) -> bool {
        self.weak_host_send == "Disabled" && self.forwarding == "Disabled"
    }
}

impl fmt::Display for HostModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "weak-host send {}, forwarding {}",
            self.weak_host_send, self.forwarding
        )
    }
}

fn setting(word: &str) -> Result<&'static str, String> {
    match word {
        "Enabled" => Ok("Enabled"),
        "Disabled" => Ok("Disabled"),
        other => Err(format!("an unknown setting {other:?}")),
    }
}

fn address_family(v6: bool) -> &'static str {
    if v6 { "IPv6" } else { "IPv4" }
}

/// Reads interface `index`'s host-model settings for one family.
pub fn read_host_model(index: u32, v6: bool) -> Result<HostModel, String> {
    let out = powershell(&format!(
        "$i = Get-NetIPInterface -InterfaceIndex {index} -AddressFamily {} -ErrorAction Stop; \
            \"$($i.WeakHostSend) $($i.Forwarding)\"",
        address_family(v6)
    ))?;
    let words: Vec<&str> = out.split_whitespace().collect();
    match words[..] {
        [send, fwd] => Ok(HostModel {
            weak_host_send: setting(send)?,
            forwarding: setting(fwd)?,
        }),
        _ => Err(format!("unexpected output {:?}", out.trim())),
    }
}

/// Sets interface `index`'s host-model settings for one family, then
/// waits, within [`DEADLINE`], until they read back as set.
pub fn set_host_model(index: u32, v6: bool, to: &HostModel) -> Result<(), String> {
    powershell(&format!(
        "Set-NetIPInterface -InterfaceIndex {index} -AddressFamily {} -WeakHostSend {} \
            -Forwarding {} -ErrorAction Stop",
        address_family(v6),
        setting(to.weak_host_send)?,
        setting(to.forwarding)?,
    ))?;
    let end = Instant::now() + DEADLINE;
    loop {
        let now = read_host_model(index, v6);
        if now.as_ref() == Ok(to) {
            return Ok(());
        }
        if Instant::now() >= end {
            return Err(format!(
                "index {index} {}: set to {to}, reads {now:?} after {DEADLINE:?}",
                family(v6)
            ));
        }
        std::thread::sleep(POLL);
    }
}

/// The interface indexes that hold a default route for one family.
pub fn default_routes(v6: bool) -> Result<Vec<u32>, String> {
    let prefix = if v6 { "::/0" } else { "0.0.0.0/0" };
    let out = powershell(&format!(
        "Get-NetRoute -DestinationPrefix '{prefix}' -ErrorAction SilentlyContinue | \
            ForEach-Object {{ $_.ifIndex }}"
    ))?;
    out.split_whitespace()
        .map(|w| w.parse().map_err(|e| format!("an ifIndex {w:?}: {e}")))
        .collect()
}

/// Loopback and the other interfaces for one family, as the tables use
/// them.
pub struct Fam {
    pub v6: bool,
    pub lo: Entry,
    pub eth: Entry,
    /// Whether `eth` is the interface the routing table uses off this
    /// machine (else the off-machine controls are recorded only).
    pub routed: bool,
    /// The second non-loopback interface: a "vEthernet" adapter other
    /// than `eth`, or why there's none.
    pub veth: Result<Entry, String>,
}

impl Fam {
    pub fn find(v6: bool) -> Result<Fam, String> {
        let mut fam = Self::find_lo_eth(v6)?;
        fam.veth = entries()
            .into_iter()
            .find(|e| {
                e.ip.is_ipv6() == v6
                    && !e.ip.is_loopback()
                    && e.index != fam.lo.index
                    && e.index != fam.eth.index
                    && e.name.to_ascii_lowercase().contains("vethernet")
            })
            .ok_or_else(|| {
                format!(
                    "no {} address on a \"vEthernet\" adapter besides eth",
                    family(v6)
                )
            });
        Ok(fam)
    }

    fn find_lo_eth(v6: bool) -> Result<Fam, String> {
        let all = entries();
        let lo = all
            .iter()
            .find(|e| e.ip.is_loopback() && e.ip.is_ipv6() == v6)
            .cloned()
            .ok_or("Windows lists no loopback address")?;
        let routed = routed_source(v6);
        let by_route = routed
            .as_ref()
            .ok()
            .and_then(|ip| all.iter().find(|e| e.ip == *ip && e.index != lo.index));
        if let Some(eth) = by_route {
            return Ok(Fam {
                v6,
                lo,
                eth: eth.clone(),
                routed: true,
                veth: Err(String::new()),
            });
        }
        let why = match &routed {
            Err(why) => why.clone(),
            Ok(_) => "the route's source has no indexed interface".to_owned(),
        };
        let eth = all
            .iter()
            .find(|e| !e.ip.is_loopback() && e.ip.is_ipv6() == v6 && e.index != lo.index)
            .cloned()
            .ok_or_else(|| format!("no interface but loopback has an index ({why})"))?;
        line(&format!(
            "{}: no route off this machine ({why}); the off-machine controls are recorded only",
            family(v6)
        ));
        Ok(Fam {
            v6,
            lo,
            eth,
            routed: false,
            veth: Err(String::new()),
        })
    }

    /// The second non-loopback interface. Its cases are only built when
    /// there is one.
    pub fn veth(&self) -> &Entry {
        self.veth
            .as_ref()
            .expect("veth's cases run only with a vEthernet adapter")
    }

    pub fn entry(&self, role: Role) -> &Entry {
        match role {
            Role::Lo => &self.lo,
            Role::Eth => &self.eth,
            Role::Veth => self.veth(),
        }
    }

    /// The address a socket of `bind` binds, with a scope id where the
    /// address is link-local.
    pub fn bind_addr(&self, bind: Bind) -> SocketAddr {
        let e = match bind {
            Bind::Any => return unspecified(self.v6),
            Bind::Lo => &self.lo,
            Bind::Eth => &self.eth,
            Bind::Veth => self.veth(),
        };
        match e.ip {
            IpAddr::V6(ip) if ip.is_unicast_link_local() => {
                SocketAddrV6::new(ip, 0, 0, e.index).into()
            }
            ip => SocketAddr::new(ip, 0),
        }
    }

    /// Which interface's address `ip` is, for the table.
    pub fn label(&self, ip: IpAddr) -> &'static str {
        if ip == self.lo.ip {
            "lo"
        } else if ip == self.eth.ip {
            "eth"
        } else if self.veth.as_ref().is_ok_and(|v| ip == v.ip) {
            "veth"
        } else if ip.is_unspecified() {
            "any"
        } else {
            "other"
        }
    }

    /// The host-model settings of each interface in `roles`, for this
    /// family, or why one couldn't be read.
    pub fn host_models(&self, roles: &[Role]) -> Result<Vec<(Role, HostModel)>, String> {
        roles
            .iter()
            .map(|&role| {
                let e = self.entry(role);
                read_host_model(e.index, self.v6)
                    .map(|m| (role, m))
                    .map_err(|why| format!("{role:?} (index {}): {why}", e.index))
            })
            .collect()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Lo,
    Eth,
    Veth,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Bind {
    Lo,
    Eth,
    Veth,
    Any,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dest {
    Lo,
    Off,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Proto {
    Udp,
    Tcp,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Expect {
    /// A control: the packet gets there (a loopback server is reached; a
    /// UDP send off the machine is accepted).
    Works,
    /// The packet doesn't get there: a loopback server isn't reached; a
    /// send off the machine is refused by the stack, not accepted or
    /// timed out (either would mean it left by some route).
    Blocked,
    /// Recorded only.
    Observe,
}

#[derive(Clone, Copy, Debug)]
pub struct Case {
    pub proto: Proto,
    pub bind: Bind,
    pub opt: Option<Role>,
    pub dest: Dest,
}

impl fmt::Display for Case {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let proto = match self.proto {
            Proto::Udp => "UDP",
            Proto::Tcp => "TCP",
        };
        let bind = match self.bind {
            Bind::Lo => "lo",
            Bind::Eth => "eth",
            Bind::Veth => "veth",
            Bind::Any => "any",
        };
        let opt = match self.opt {
            None => "none",
            Some(Role::Lo) => "lo",
            Some(Role::Eth) => "eth",
            Some(Role::Veth) => "veth",
        };
        let dest = match self.dest {
            Dest::Lo => "loopback",
            Dest::Off => "off-box",
        };
        write!(f, "{proto:<3} {bind:<4} {opt:<5} {dest:<8}")
    }
}

/// What happened to one case's packet.
#[derive(Debug)]
pub enum Outcome {
    /// The loopback server got it (a datagram, or a connection), from the
    /// labelled source.
    Reached(&'static str),
    /// A UDP send to loopback was accepted and never arrived: a marker
    /// sent after it, by an unpinned socket, arrived and nothing followed.
    NotArrived(&'static str),
    /// A UDP send off the machine was accepted, from the labelled source.
    Accepted(&'static str),
    /// The stack refused it at a stage.
    Refused {
        at: &'static str,
        err: String,
        ms: u128,
    },
    /// A TCP dial had no answer within the deadline: the handshake left
    /// by some route.
    TimedOut { ms: u128 },
    /// The test itself couldn't run the case (a refused pin, a lost
    /// marker): always a failure.
    Broken(String),
}

impl Outcome {
    /// For a destination off this machine: whether the packet left by
    /// some route (a UDP send accepted, or a TCP dial unanswered).
    pub fn left(&self) -> bool {
        matches!(self, Outcome::Accepted(_) | Outcome::TimedOut { .. })
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Outcome::Reached(src) => write!(f, "reached (source {src})"),
            Outcome::NotArrived(src) => {
                write!(f, "send accepted (source {src}), never arrived")
            }
            Outcome::Accepted(src) => write!(f, "accepted (source {src})"),
            Outcome::Refused { at, err, ms } => write!(f, "refused at {at} after {ms} ms: {err}"),
            Outcome::TimedOut { ms } => write!(f, "no answer within {ms} ms"),
            Outcome::Broken(why) => write!(f, "TEST BROKEN: {why}"),
        }
    }
}

/// Whether `outcome` meets `expect` (`None`: recorded only).
pub fn verdict(case: &Case, expect: Expect, outcome: &Outcome) -> Option<bool> {
    if let Outcome::Broken(_) = outcome {
        return Some(false);
    }
    match (expect, case.dest) {
        (Expect::Observe, _) => None,
        (Expect::Works, Dest::Lo) => Some(matches!(outcome, Outcome::Reached(_))),
        (Expect::Works, Dest::Off) => Some(matches!(outcome, Outcome::Accepted(_))),
        (Expect::Blocked, Dest::Lo) => Some(!matches!(outcome, Outcome::Reached(_))),
        (Expect::Blocked, Dest::Off) => Some(matches!(outcome, Outcome::Refused { .. })),
    }
}

/// A guard whose last check saw `link`, as the crawl's guard would after a
/// probe.
fn guard(link: Link) -> Arc<Guard> {
    let guard = Guard::with_probe(
        Interface::parse("proof").unwrap(),
        move |_| Ok(link.clone()),
    );
    assert!(guard.state().is_up(), "the probe says up");
    guard
}

/// A socket of `ty` for `case`: pinned through [`Guard::pin`] when the
/// case sets the option, then bound to the case's address, in the order
/// every crawl socket uses. A refused pin is [`Outcome::Broken`]; a
/// refused bind is the stack's answer.
fn socket(fam: &Fam, case: &Case, ty: Type) -> Result<Socket, Outcome> {
    let any = unspecified(fam.v6);
    let socket = Socket::new(Domain::for_address(any), ty, None)
        .map_err(|e| Outcome::Broken(format!("socket: {e}")))?;
    if let Some(role) = case.opt {
        let ip = match case.bind {
            Bind::Lo => fam.lo.ip,
            Bind::Eth => fam.eth.ip,
            Bind::Veth => fam.veth().ip,
            Bind::Any => fam.entry(role).ip,
        };
        let index = fam.entry(role).index;
        let guard = guard(Link {
            index: Some(index),
            addrs: vec![ip],
        });
        guard.pin(&socket, any).map_err(|e| {
            Outcome::Broken(format!(
                "the pin to index {index} failed ({:?}): {e}",
                pin_failure(&e)
            ))
        })?;
    }
    socket
        .bind(&fam.bind_addr(case.bind).into())
        .map_err(|e| Outcome::Refused {
            at: "bind",
            err: e.to_string(),
            ms: 0,
        })?;
    Ok(socket)
}

/// Receives on `server` until `marker` arrives, within [`DEADLINE`], and
/// returns every datagram before it with its source.
fn until_marker(server: &UdpSocket, marker: &[u8]) -> Result<Vec<(Vec<u8>, SocketAddr)>, String> {
    let end = Instant::now() + DEADLINE;
    let mut seen = Vec::new();
    let mut buf = [0; 64];
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(format!("the marker didn't arrive within {DEADLINE:?}"));
        }
        server.set_read_timeout(Some(left)).unwrap();
        match server.recv_from(&mut buf) {
            Ok((n, _)) if &buf[..n] == marker => return Ok(seen),
            Ok((n, from)) => seen.push((buf[..n].to_vec(), from)),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(e) => return Err(format!("receiving the marker: {e}")),
        }
    }
}

fn udp_to_loopback(fam: &Fam, case: &Case) -> Outcome {
    let server = UdpSocket::bind(SocketAddr::new(fam.lo.ip, 0)).unwrap();
    let to = server.local_addr().unwrap();
    let marker = UdpSocket::bind(SocketAddr::new(fam.lo.ip, 0)).unwrap();
    let probe: UdpSocket = match socket(fam, case, Type::DGRAM) {
        Ok(s) => s.into(),
        Err(o) => return o,
    };
    let started = Instant::now();
    if let Err(e) = probe.send_to(b"probe", to) {
        return Outcome::Refused {
            at: "send",
            err: e.to_string(),
            ms: started.elapsed().as_millis(),
        };
    }
    let src = fam.label(
        probe
            .local_addr()
            .map_or(fam.bind_addr(case.bind).ip(), |a| a.ip()),
    );
    marker.send_to(b"marker", to).unwrap();
    let mut got = match until_marker(&server, b"marker") {
        Ok(got) => got,
        Err(why) => return Outcome::Broken(why),
    };
    server.set_nonblocking(true).unwrap();
    let mut buf = [0; 64];
    while let Ok((n, from)) = server.recv_from(&mut buf) {
        got.push((buf[..n].to_vec(), from));
    }
    match got.iter().find(|(d, _)| d == b"probe") {
        Some((_, from)) => Outcome::Reached(fam.label(from.ip())),
        None => Outcome::NotArrived(src),
    }
}

fn udp_off_box(fam: &Fam, case: &Case) -> Outcome {
    let probe: UdpSocket = match socket(fam, case, Type::DGRAM) {
        Ok(s) => s.into(),
        Err(o) => return o,
    };
    let started = Instant::now();
    let refused = |at, e: io::Error| Outcome::Refused {
        at,
        err: e.to_string(),
        ms: started.elapsed().as_millis(),
    };
    if let Err(e) = probe.connect(off_box(fam.v6)) {
        return refused("connect", e);
    }
    let src = probe.local_addr().map_or("unknown", |a| fam.label(a.ip()));
    match probe.send(b"probe") {
        Ok(_) => Outcome::Accepted(src),
        Err(e) => refused("send", e),
    }
}

/// Polls a UDP `connect` off this machine for `case` (a route lookup;
/// nothing is sent) until `want` says yes, within [`DEADLINE`], and
/// returns the last outcome.
pub fn poll_route(fam: &Fam, case: &Case, want: impl Fn(&Outcome) -> bool) -> Outcome {
    let end = Instant::now() + DEADLINE;
    loop {
        let outcome = match socket(fam, case, Type::DGRAM) {
            Ok(s) => {
                let probe: UdpSocket = s.into();
                match probe.connect(off_box(fam.v6)) {
                    Ok(()) => Outcome::Accepted(
                        probe.local_addr().map_or("unknown", |a| fam.label(a.ip())),
                    ),
                    Err(e) => Outcome::Refused {
                        at: "connect",
                        err: e.to_string(),
                        ms: 0,
                    },
                }
            }
            Err(o) => o,
        };
        if want(&outcome) || Instant::now() >= end {
            return outcome;
        }
        std::thread::sleep(POLL);
    }
}

fn tcp_dial(fam: &Fam, case: &Case, to: SocketAddr) -> Outcome {
    let probe = match socket(fam, case, Type::STREAM) {
        Ok(s) => s,
        Err(o) => return o,
    };
    let started = Instant::now();
    match probe.connect_timeout(&to.into(), DEADLINE) {
        Ok(()) => {
            let src = probe
                .local_addr()
                .ok()
                .and_then(|a| a.as_socket())
                .map_or("unknown", |a| fam.label(a.ip()));
            Outcome::Reached(src)
        }
        Err(e) if e.kind() == io::ErrorKind::TimedOut => Outcome::TimedOut {
            ms: started.elapsed().as_millis(),
        },
        Err(e) => Outcome::Refused {
            at: "connect",
            err: e.to_string(),
            ms: started.elapsed().as_millis(),
        },
    }
}

fn tcp_to_loopback(fam: &Fam, case: &Case) -> Outcome {
    let server = TcpListener::bind(SocketAddr::new(fam.lo.ip, 0)).unwrap();
    let to = server.local_addr().unwrap();
    let outcome = tcp_dial(fam, case, to);
    // A handshake that reached the server sits in its queue (its replies
    // aren't pinned), whatever the dial saw.
    server.set_nonblocking(true).unwrap();
    match (outcome, server.accept()) {
        (Outcome::Reached(_), Ok((_, from))) => Outcome::Reached(fam.label(from.ip())),
        (Outcome::Reached(src), Err(e)) => Outcome::Broken(format!(
            "connected from {src}, but the server holds nothing: {e}"
        )),
        (_, Ok((_, from))) => Outcome::Reached(fam.label(from.ip())),
        (other, Err(_)) => other,
    }
}

fn tcp_off_box(fam: &Fam, case: &Case) -> Outcome {
    match tcp_dial(fam, case, off_box(fam.v6)) {
        Outcome::Reached(src) => Outcome::Broken(format!(
            "a dial to a documentation address connected (source {src})"
        )),
        other => other,
    }
}

fn run(fam: &Fam, case: &Case) -> Outcome {
    match (case.proto, case.dest) {
        (Proto::Udp, Dest::Lo) => udp_to_loopback(fam, case),
        (Proto::Udp, Dest::Off) => udp_off_box(fam, case),
        (Proto::Tcp, Dest::Lo) => tcp_to_loopback(fam, case),
        (Proto::Tcp, Dest::Off) => tcp_off_box(fam, case),
    }
}

/// Runs `all` at once (the TCP dials off the machine may each wait the
/// whole deadline), prints one row per case under `title` with what
/// `expect` says of it, adds the rows that failed their expectation to
/// `failed`, and returns each case's outcome.
pub fn table(
    fam: &Fam,
    title: &str,
    all: &[Case],
    expect: impl Fn(&Case) -> Expect,
    failed: &mut Vec<String>,
) -> Vec<Outcome> {
    let outcomes: Vec<Outcome> = std::thread::scope(|s| {
        let handles: Vec<_> = all
            .iter()
            .map(|case| s.spawn(move || run(fam, case)))
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Outcome::Broken("the case panicked".to_owned()))
            })
            .collect()
    });
    line(&format!("{} {title}", family(fam.v6)));
    line(&format!(
        "{} | proto bind opt   dest     | expect  | verdict | outcome",
        family(fam.v6)
    ));
    for (case, outcome) in all.iter().zip(&outcomes) {
        let expect = expect(case);
        let verdict = verdict(case, expect, outcome);
        let mark = match verdict {
            None => "-",
            Some(true) => "ok",
            Some(false) => "FAIL",
        };
        let expect = format!("{expect:?}");
        let row = format!(
            "{} | {case} | {expect:<7} | {mark:<7} | {outcome}",
            family(fam.v6)
        );
        line(&row);
        if verdict == Some(false) {
            failed.push(format!("{title}: {row}"));
        }
    }
    outcomes
}
