//! Windows: a socket pinned by `IP_UNICAST_IF` / `IPV6_UNICAST_IF` sends by
//! its interface only (X-vpn-bind-win-proof,
//! `docs/decisions/2026-12-11-X-vpn-bind-win-proof.md`).
//!
//! The unit tests in `src/iface.rs` show the option is set and accepted.
//! These show it takes effect, through the public [`Guard::pin`] and with
//! the socket bound to what the pin returns, as every crawl socket is. Each
//! part is an A/B pair in which only the index the pin sets differs:
//!
//! 1. Bound to loopback's own address, a socket pinned to loopback's index
//!    reaches a loopback server; the same socket pinned to another
//!    interface's index doesn't (UDP and TCP).
//! 2. Bound to the address of the interface that routes off this machine,
//!    a socket pinned to that interface's index has a route to a
//!    documentation address; pinned to loopback's index, the stack refuses
//!    it before a packet leaves (UDP and TCP).
//!
//! No external network is needed: nothing listens at the documentation
//! addresses, and only a broken pin would send them anything.
//!
//! The tests run on Windows only. The file is also built on Linux, so the
//! workspace's Linux checks type-check it; macOS lacks `if-addrs`.

#![cfg(any(windows, target_os = "linux"))]
#![cfg_attr(not(windows), allow(dead_code))]

use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lodestar_network_policy::iface::{Guard, Interface, Link, pin_failure};
use socket2::{Domain, Socket, Type};

/// Every wait's deadline (runner/standards.md §2: at least 10 s).
const DEADLINE: Duration = Duration::from_secs(10);

/// One line on the test's real stderr, past libtest's capture, as a CI
/// notice: what Windows did, and any part skipped and why.
fn note(line: &str) {
    let _ = writeln!(io::stderr(), "::notice title=X-vpn-bind-win-proof::{line}");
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

/// Loopback's own address and index for one family.
fn loopback(v6: bool) -> Entry {
    entries()
        .into_iter()
        .find(|e| e.ip.is_loopback() && e.ip.is_ipv6() == v6)
        .unwrap_or_else(|| panic!("Windows lists loopback for {}", family(v6)))
}

/// An interface other than loopback with an index for this family: the
/// "other interface" of part 1. Its address isn't used, so a link-local
/// one will do.
fn other_interface(v6: bool, lo: &Entry) -> Option<Entry> {
    entries()
        .into_iter()
        .find(|e| !e.ip.is_loopback() && e.ip.is_ipv6() == v6 && e.index != lo.index)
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
    if let IpAddr::V6(v6) = ip
        && v6.is_unicast_link_local()
    {
        return Err("the route's source is link-local".to_owned());
    }
    Ok(ip)
}

/// A guard whose last check saw `link`, as the crawl's guard would after a
/// probe. Every link here pairs one interface's index with an address,
/// sometimes another interface's, so that only the index differs between
/// the two halves of a part.
fn guard(link: Link) -> Arc<Guard> {
    let guard = Guard::with_probe(
        Interface::parse("proof").unwrap(),
        move |_| Ok(link.clone()),
    );
    assert!(guard.state().is_up(), "the probe says up");
    guard
}

/// A socket of `ty` pinned through [`guard`]`(link)` and bound to the
/// address the pin returns, as the crawl's sockets are. The pin must
/// succeed: every part needs the option set. A refused bind is returned,
/// since the stack refusing the bind is one way it can keep the socket off
/// a route.
fn pinned(link: Link, v6: bool, ty: Type) -> io::Result<Socket> {
    let ip = link.addrs[0];
    let index = link.index;
    let guard = guard(link);
    let any = unspecified(v6);
    let socket = Socket::new(Domain::for_address(any), ty, None).unwrap();
    let bind = guard.pin(&socket, any).unwrap_or_else(|e| {
        panic!(
            "the pin to index {index:?} with {ip} failed ({:?}): {e}",
            pin_failure(&e)
        )
    });
    assert_eq!(bind.ip(), ip, "the pin returns the link's address");
    socket.bind(&bind.into())?;
    Ok(socket)
}

/// Receives on `server` until `marker` arrives, within [`DEADLINE`], and
/// returns every datagram that came before it.
fn until_marker(server: &UdpSocket, marker: &[u8]) -> Vec<Vec<u8>> {
    let end = Instant::now() + DEADLINE;
    let mut seen = Vec::new();
    let mut buf = [0; 64];
    loop {
        let left = end.saturating_duration_since(Instant::now());
        assert!(
            !left.is_zero(),
            "the marker didn't arrive within {DEADLINE:?}; saw {seen:?}"
        );
        server.set_read_timeout(Some(left)).unwrap();
        match server.recv_from(&mut buf) {
            Ok((n, _)) if &buf[..n] == marker => return seen,
            Ok((n, _)) => seen.push(buf[..n].to_vec()),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(e) => panic!("receiving the marker: {e}; saw {seen:?}"),
        }
    }
}

/// What part 1's pinned UDP socket did with its datagram to loopback.
fn udp_to_loopback(v6: bool, lo: &Entry, other: &Entry) -> String {
    let server = UdpSocket::bind(SocketAddr::new(lo.ip, 0)).unwrap();
    let to = server.local_addr().unwrap();

    // A: loopback's index. The datagram arrives.
    let on_lo = Link {
        index: Some(lo.index),
        addrs: vec![lo.ip],
    };
    let control: UdpSocket = pinned(on_lo, v6, Type::DGRAM)
        .expect("binds loopback's address")
        .into();
    control.send_to(b"control", to).unwrap();
    assert!(
        until_marker(&server, b"control").is_empty(),
        "nothing else is sent to this server"
    );

    // B: the other interface's index, everything else the same.
    let on_other = Link {
        index: Some(other.index),
        addrs: vec![lo.ip],
    };
    let probe = match pinned(on_other, v6, Type::DGRAM) {
        Ok(probe) => UdpSocket::from(probe),
        Err(e) => return format!("the bind was refused: {e}"),
    };
    let sent = match probe.send_to(b"probe", to) {
        Ok(_) => "the send was accepted",
        Err(e) => return format!("the send was refused: {e}"),
    };
    // Accepted, so show it never arrives: the control socket's marker goes
    // the way the probe would have gone, after it, into the same queue.
    control.send_to(b"marker", to).unwrap();
    let before = until_marker(&server, b"marker");
    assert!(
        before.is_empty(),
        "{} pinned to another interface's index reached loopback: {before:?}",
        family(v6)
    );
    server.set_nonblocking(true).unwrap();
    let mut buf = [0; 64];
    match server.recv_from(&mut buf) {
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
        got => panic!("after the marker: {got:?}"),
    }
    format!("{sent}, and the datagram never arrived (the marker sent after it did)")
}

/// What part 1's pinned TCP dial to loopback did.
fn tcp_to_loopback(v6: bool, lo: &Entry, other: &Entry) -> String {
    let server = TcpListener::bind(SocketAddr::new(lo.ip, 0)).unwrap();
    let to = server.local_addr().unwrap();

    // A: loopback's index. The dial connects.
    let on_lo = Link {
        index: Some(lo.index),
        addrs: vec![lo.ip],
    };
    let control = pinned(on_lo, v6, Type::STREAM).expect("binds loopback's address");
    control
        .connect_timeout(&to.into(), DEADLINE)
        .expect("a dial pinned to loopback's index reaches loopback");
    let (_kept, from) = server.accept().unwrap();
    assert_eq!(from.ip(), lo.ip);

    // B: the other interface's index, everything else the same.
    let on_other = Link {
        index: Some(other.index),
        addrs: vec![lo.ip],
    };
    let probe = match pinned(on_other, v6, Type::STREAM) {
        Ok(probe) => probe,
        Err(e) => return format!("the bind was refused: {e}"),
    };
    let started = Instant::now();
    let outcome = match probe.connect_timeout(&to.into(), DEADLINE) {
        Ok(()) => panic!(
            "{} dial pinned to another interface's index reached loopback",
            family(v6)
        ),
        Err(e) => format!(
            "the dial failed after {} ms: {e}",
            started.elapsed().as_millis()
        ),
    };
    // A handshake that reached the server would sit in its queue: the
    // server's replies aren't pinned.
    server.set_nonblocking(true).unwrap();
    match server.accept() {
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
        got => panic!("the server holds a connection: {got:?}"),
    }
    outcome
}

/// Part 1, both families: bound to loopback's own address, the index alone
/// decides whether a loopback server is reached.
#[cfg(windows)]
#[test]
fn windows_a_socket_pinned_to_another_interface_cannot_reach_loopback() {
    let mut proved = 0;
    for v6 in [false, true] {
        let lo = loopback(v6);
        let Some(other) = other_interface(v6, &lo) else {
            note(&format!(
                "SKIP part 1 for {}: no interface but loopback has an index for it",
                family(v6)
            ));
            continue;
        };
        note(&format!(
            "part 1, {}: loopback is index {}, the other interface is {:?}, index {}",
            family(v6),
            lo.index,
            other.name,
            other.index
        ));
        let udp = udp_to_loopback(v6, &lo, &other);
        note(&format!("part 1, {}, UDP: {udp}", family(v6)));
        let tcp = tcp_to_loopback(v6, &lo, &other);
        note(&format!("part 1, {}, TCP: {tcp}", family(v6)));
        proved += 1;
    }
    assert!(
        proved > 0,
        "no family had an interface besides loopback, so nothing was proved"
    );
}

/// Part 2, both families: bound to the routed interface's own address, the
/// index alone decides whether the stack has a route off this machine.
#[cfg(windows)]
#[test]
fn windows_a_socket_pinned_to_loopback_cannot_leave_the_machine() {
    let mut proved = 0;
    for v6 in [false, true] {
        let lo = loopback(v6);
        let routed = match routed_source(v6) {
            Ok(ip) => ip,
            Err(why) => {
                note(&format!("SKIP part 2 for {}: {why}", family(v6)));
                continue;
            }
        };
        let Some(out) = entries().into_iter().find(|e| e.ip == routed) else {
            note(&format!(
                "SKIP part 2 for {}: the routed source has no indexed interface",
                family(v6)
            ));
            continue;
        };
        note(&format!(
            "part 2, {}: loopback is index {}, the routed interface is {:?}, index {}",
            family(v6),
            lo.index,
            out.name,
            out.index
        ));
        let to = off_box(v6);

        // A: the routed interface's own index. The stack has a route; a
        // UDP connect looks it up and sends nothing.
        let on_out = Link {
            index: Some(out.index),
            addrs: vec![routed],
        };
        let control: UdpSocket = pinned(on_out, v6, Type::DGRAM)
            .expect("binds the routed interface's address")
            .into();
        control
            .connect(to)
            .expect("a socket pinned to its own interface has a route off this machine");

        // B: loopback's index, everything else the same. UDP: refused at
        // the connect or at the send, before any datagram leaves.
        let on_lo = Link {
            index: Some(lo.index),
            addrs: vec![routed],
        };
        let udp = match pinned(on_lo.clone(), v6, Type::DGRAM) {
            Err(e) => format!("the bind was refused: {e}"),
            Ok(probe) => {
                let probe = UdpSocket::from(probe);
                match probe.connect(to) {
                    Err(e) => format!("the connect was refused: {e}"),
                    Ok(()) => match probe.send(b"probe") {
                        Err(e) => format!("the connect was accepted; the send was refused: {e}"),
                        Ok(_) => panic!(
                            "{} pinned to loopback's index: the stack accepted a datagram \
                             for an address off this machine",
                            family(v6)
                        ),
                    },
                }
            }
        };
        note(&format!("part 2, {}, UDP: {udp}", family(v6)));

        // TCP: refused by the stack, not timed out. A timeout would mean
        // the handshake left by the routing table, unanswered.
        let tcp = match pinned(on_lo, v6, Type::STREAM) {
            Err(e) => format!("the bind was refused: {e}"),
            Ok(probe) => {
                let started = Instant::now();
                match probe.connect_timeout(&to.into(), DEADLINE) {
                    Ok(()) => panic!("{} dial to a documentation address connected", family(v6)),
                    Err(e) if e.kind() == io::ErrorKind::TimedOut => panic!(
                        "{} dial pinned to loopback's index timed out instead of being \
                         refused, so it left by the routing table: {e}",
                        family(v6)
                    ),
                    Err(e) => format!(
                        "the dial was refused after {} ms: {e}",
                        started.elapsed().as_millis()
                    ),
                }
            }
        };
        note(&format!("part 2, {}, TCP: {tcp}", family(v6)));
        proved += 1;
    }
    assert!(
        proved > 0,
        "no family had a route off this machine, so nothing was proved"
    );
}
