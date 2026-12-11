//! Windows: what keeps a pinned socket's packets on its interface
//! (X-vpn-bind-win-proof, `docs/decisions/2026-12-11-X-vpn-bind-win-proof.md`).
//!
//! The unit tests in `src/iface.rs` show `IP_UNICAST_IF` /
//! `IPV6_UNICAST_IF` is set and accepted. This test measures what decides
//! where a socket's packets go: the bound address or the option. It runs a
//! matrix, for UDP and TCP and each family, of
//!
//! - the bound address: loopback's, another interface's ("eth": the one
//!   the routing table uses off this machine, else any other), or the
//!   wildcard;
//! - the option, set through the public [`Guard::pin`]: none, loopback's
//!   index, or eth's;
//! - the destination: a loopback server, or a documentation address
//!   off this machine.
//!
//! Every case runs and is printed as one table row, with each
//! interface's weak-host send, weak-host receive and forwarding settings,
//! before any assertion. The assertion at the end fails on every case
//! whose expectation didn't hold: the controls must work, and the four
//! cases that say the option decides must be blocked. The other cases are
//! recorded only.
//!
//! A second table, recorded only, separates "the bound address decides"
//! from "loopback is special": it uses a second non-loopback interface
//! (Hyper-V's "vEthernet" adapter, found by name; "veth" in the table)
//! with the routed one, every destination off this machine. It's skipped
//! with a printed reason where no such adapter is listed.
//!
//! No external network is needed: nothing listens at the documentation
//! addresses. Every wait has a deadline of 10 s.
//!
//! The test runs on Windows only. The file is also built on Linux, so the
//! workspace's Linux checks type-check it; macOS lacks `if-addrs`.

#![cfg(any(windows, target_os = "linux"))]
#![cfg_attr(not(windows), allow(dead_code))]

use std::fmt;
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6, TcpListener, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lodestar_network_policy::iface::{Guard, Interface, Link, pin_failure};
use socket2::{Domain, Socket, Type};

/// Every wait's deadline (runner/standards.md §2: at least 10 s).
const DEADLINE: Duration = Duration::from_secs(10);

/// One line on the test's real stderr, past libtest's capture.
fn line(text: &str) {
    let _ = writeln!(io::stderr(), "{text}");
}

fn family(v6: bool) -> &'static str {
    if v6 { "IPv6" } else { "IPv4" }
}

fn unspecified(v6: bool) -> SocketAddr {
    if v6 {
        SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), 0)
    } else {
        SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), 0)
    }
}

/// A documentation address (RFC 5737 TEST-NET-1, RFC 3849): routed off
/// this machine by any default route, and answered by nothing.
fn off_box(v6: bool) -> SocketAddr {
    if v6 {
        "[2001:db8::1]:9".parse().unwrap()
    } else {
        "192.0.2.1:9".parse().unwrap()
    }
}

/// One entry of the system's interface list: an address and its index.
#[derive(Debug, Clone)]
struct Entry {
    name: String,
    ip: IpAddr,
    index: u32,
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

/// Runs a read-only PowerShell `script` and prints its output under
/// `title`.
fn print_powershell(title: &str, script: &str) {
    match std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
    {
        Ok(out) => {
            line(&format!("{title}:"));
            let mut any = false;
            for text in String::from_utf8_lossy(&out.stdout).lines() {
                if !text.trim().is_empty() {
                    any = true;
                    line(&format!("  {text}"));
                }
            }
            if !any {
                line("  (none)");
            }
            if !out.status.success() {
                line(&format!(
                    "  (exit {:?}: {})",
                    out.status.code(),
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
        }
        Err(e) => line(&format!("{title}: PowerShell didn't run: {e}")),
    }
}

/// Each interface's weak-host send, weak-host receive and forwarding
/// settings, read (not changed) through `Get-NetIPInterface`, printed
/// only. Forwarding on also makes Windows send weak-host.
fn print_weak_host() {
    print_powershell(
        "Interfaces (Get-NetIPInterface)",
        "Get-NetIPInterface | Sort-Object ifIndex, AddressFamily | \
            Format-Table ifIndex, InterfaceAlias, AddressFamily, ConnectionState, \
            WeakHostSend, WeakHostReceive, Forwarding -AutoSize | Out-String -Width 200",
    );
    print_powershell(
        "Interfaces with weak-host send or forwarding enabled",
        "Get-NetIPInterface | Where-Object { $_.WeakHostSend -eq 'Enabled' -or \
            $_.Forwarding -eq 'Enabled' } | Sort-Object ifIndex, AddressFamily | \
            Format-Table ifIndex, InterfaceAlias, AddressFamily, WeakHostSend, \
            Forwarding -AutoSize | Out-String -Width 200",
    );
}

/// The system's interface list as the test sees it: names, indexes and
/// the kind of each address, without the address itself.
fn print_entries() {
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

/// Loopback and the other interfaces for one family, as the matrices use
/// them.
struct Fam {
    v6: bool,
    lo: Entry,
    eth: Entry,
    /// Whether `eth` is the interface the routing table uses off this
    /// machine (else the off-machine controls are recorded only).
    routed: bool,
    /// The second table's interface: a "vEthernet" adapter other than
    /// `eth`, or why there's none.
    veth: Result<Entry, String>,
}

impl Fam {
    fn find(v6: bool) -> Result<Fam, String> {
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

    /// The second table's interface. Its cases are only built when there
    /// is one.
    fn veth(&self) -> &Entry {
        self.veth
            .as_ref()
            .expect("the second table runs only with a vEthernet adapter")
    }

    fn entry(&self, role: Role) -> &Entry {
        match role {
            Role::Lo => &self.lo,
            Role::Eth => &self.eth,
            Role::Veth => self.veth(),
        }
    }

    /// The address a socket of `bind` binds, with a scope id where the
    /// address is link-local.
    fn bind_addr(&self, bind: Bind) -> SocketAddr {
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
    fn label(&self, ip: IpAddr) -> &'static str {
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
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    Lo,
    Eth,
    Veth,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Bind {
    Lo,
    Eth,
    Veth,
    Any,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Dest {
    Lo,
    Off,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Proto {
    Udp,
    Tcp,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Expect {
    /// A control: the packet gets there (a loopback server is reached; a
    /// UDP send off the machine is accepted).
    Works,
    /// The option decides: the packet doesn't get there (a loopback
    /// server isn't reached; a send off the machine is refused by the
    /// stack, not accepted or timed out).
    Blocked,
    /// Recorded only.
    Observe,
}

#[derive(Clone, Copy, Debug)]
struct Case {
    proto: Proto,
    bind: Bind,
    opt: Option<Role>,
    dest: Dest,
}

impl Case {
    fn expect(&self, fam: &Fam) -> Expect {
        use {Bind as B, Dest as D, Role as R};
        // The second table is recorded only.
        if self.bind == B::Veth || self.opt == Some(R::Veth) {
            return Expect::Observe;
        }
        let e = match (self.bind, self.opt, self.dest) {
            // Controls: no option, or the option agreeing with the bind.
            (B::Lo | B::Any, None, D::Lo)
            | (B::Eth | B::Any, None, D::Off)
            | (B::Lo | B::Any, Some(R::Lo), D::Lo)
            | (B::Eth | B::Any, Some(R::Eth), D::Off) => Expect::Works,
            // The option decides, whatever the bound address would pick.
            (B::Lo | B::Any, Some(R::Eth), D::Lo) | (B::Eth | B::Any, Some(R::Lo), D::Off) => {
                Expect::Blocked
            }
            _ => Expect::Observe,
        };
        match (e, self.dest, self.proto) {
            // Off the machine: only meaningful with a route, and a TCP
            // dial that leaves just times out.
            (_, D::Off, _) if !fam.routed => Expect::Observe,
            (Expect::Works, D::Off, Proto::Tcp) => Expect::Observe,
            _ => e,
        }
    }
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
enum Outcome {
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
    /// A TCP dial had no answer within the deadline.
    TimedOut { ms: u128 },
    /// The test itself couldn't run the case (a refused pin, a lost
    /// marker): always a failure.
    Broken(String),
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
fn verdict(case: &Case, expect: Expect, outcome: &Outcome) -> Option<bool> {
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
/// case sets the option, then bound to the case's address. A refused pin
/// is [`Outcome::Broken`]; a refused bind is the stack's answer.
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

fn cases() -> Vec<Case> {
    let mut all = Vec::new();
    for proto in [Proto::Udp, Proto::Tcp] {
        for bind in [Bind::Lo, Bind::Eth, Bind::Any] {
            for opt in [None, Some(Role::Lo), Some(Role::Eth)] {
                for dest in [Dest::Lo, Dest::Off] {
                    all.push(Case {
                        proto,
                        bind,
                        opt,
                        dest,
                    });
                }
            }
        }
    }
    all
}

/// The second table: the routed interface and a second non-loopback one,
/// every destination off this machine. With no loopback on either side,
/// it shows whether a specific bound address still decides over the
/// option, and whether the option decides on a wildcard bind.
fn veth_cases() -> Vec<Case> {
    let mut all = Vec::new();
    for proto in [Proto::Udp, Proto::Tcp] {
        for bind in [Bind::Eth, Bind::Veth, Bind::Any] {
            for opt in [None, Some(Role::Eth), Some(Role::Veth)] {
                all.push(Case {
                    proto,
                    bind,
                    opt,
                    dest: Dest::Off,
                });
            }
        }
    }
    all
}

/// Runs `all` at once (the TCP dials off the machine may each wait the
/// whole deadline), prints one row per case under `title`, and adds the
/// rows that failed their expectation to `failed`.
fn table(fam: &Fam, title: &str, all: &[Case], failed: &mut Vec<String>) {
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
        let expect = case.expect(fam);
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
            failed.push(row);
        }
    }
}

/// The whole matrix, both families: every case runs and is printed before
/// the assertion.
#[cfg(windows)]
#[test]
fn windows_what_keeps_a_pinned_socket_on_its_interface() {
    print_weak_host();
    print_entries();
    let mut failed = Vec::new();
    let mut families = 0;
    for v6 in [false, true] {
        let fam = match Fam::find(v6) {
            Ok(fam) => fam,
            Err(why) => {
                line(&format!("SKIP {}: {why}", family(v6)));
                continue;
            }
        };
        families += 1;
        line(&format!(
            "{}: lo is {:?}, index {}; eth is {:?}, index {}{}",
            family(v6),
            fam.lo.name,
            fam.lo.index,
            fam.eth.name,
            fam.eth.index,
            if fam.routed {
                " (the routed interface)"
            } else {
                ""
            }
        ));
        table(
            &fam,
            "table 1: loopback and the routed interface",
            &cases(),
            &mut failed,
        );
        match &fam.veth {
            Ok(veth) => {
                line(&format!(
                    "{}: veth is {:?}, index {}",
                    family(v6),
                    veth.name,
                    veth.index
                ));
                table(
                    &fam,
                    "table 2 (recorded only): the routed interface and veth, off this machine",
                    &veth_cases(),
                    &mut failed,
                );
            }
            Err(why) => line(&format!("SKIP {} table 2: {why}", family(v6))),
        }
    }
    assert!(
        families > 0,
        "no family had an interface besides loopback, so nothing was measured"
    );
    assert!(
        failed.is_empty(),
        "{} case(s) didn't meet their expectation:\n{}",
        failed.len(),
        failed.join("\n")
    );
}
