//! Crawling through one network interface (X-vpn-bind,
//! `docs/decisions/2026-11-28-X-vpn-bind.md`).
//!
//! With an interface named, every socket the crawl opens is pinned to it
//! before it binds or connects ([`pin`]), and a [`Guard`] watches the
//! interface. While it's missing or down the crawl pauses as "VPN down",
//! and when it's back every socket is made again ([`State::Up`]'s
//! generation changes), because a socket pinned to an interface that was
//! deleted stays pinned to the old one.
//!
//! - **Linux:** `SO_BINDTODEVICE`. The kernel then routes the socket's
//!   packets only through that device, and fails the send when it's gone.
//!   Unprivileged since Linux 5.7 on a socket that isn't bound yet, which
//!   is how [`pin`] is always called; older kernels need `CAP_NET_RAW`,
//!   and without it the pin fails, so the crawl stays down.
//! - **Windows:** the socket binds to the interface's own address, and
//!   `IP_UNICAST_IF` / `IPV6_UNICAST_IF` (the interface's index) pins its
//!   sends to that interface ([`set_unicast_if`], X-vpn-bind-win). A
//!   failure to set it is a refused pin. The option doesn't close the
//!   weak-host send path: with weak-host send or forwarding on, a pinned
//!   socket can still leave by the default route, so the check counts
//!   either setting as down ([`crate::host_model`],
//!   X-vpn-weak-host-check).
//! - **Elsewhere:** unsupported; every pin fails, so the crawl stays down.
//!
//! **The socket is the safety, not the probe.** A probe that wrongly says
//! "up" still can't make a pinned socket send by another route.

use std::fmt;
use std::io;
use std::net::IpAddr;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use socket2::Socket;
use tokio::sync::watch;

/// How often [`Guard::run`] checks the interface.
pub const CHECK_EVERY: Duration = Duration::from_secs(2);

/// The longest name accepted: Windows' friendly names are at most 256
/// characters; Linux's are much shorter ([`check_linux_name`]).
pub const MAX_NAME: usize = 256;

/// A network interface name that passed this platform's checks. It's
/// only ever used as a socket option, a sysfs path segment (Linux) or a
/// string compared with the system's list (Windows), never in a shell.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Interface(Arc<str>);

/// Why a name isn't a valid interface name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidName;

impl fmt::Display for InvalidName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("that isn't a valid network interface name")
    }
}

impl std::error::Error for InvalidName {}

/// Linux's own rule (`dev_valid_name`): 1 to 15 bytes, not `.` or `..`,
/// and only visible ASCII without `/` or `:`. So it's also safe as one
/// path segment.
pub fn check_linux_name(name: &str) -> Result<(), InvalidName> {
    let ok = !name.is_empty()
        && name.len() < 16
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b'/' && b != b':');
    ok.then_some(()).ok_or(InvalidName)
}

/// Windows' friendly names ("Ethernet 2", "WireGuard Tunnel"): 1 to
/// [`MAX_NAME`] characters, no control characters, and no leading or
/// trailing space (so a stray space can't name a different adapter).
pub fn check_windows_name(name: &str) -> Result<(), InvalidName> {
    let ok = !name.is_empty()
        && name.chars().count() <= MAX_NAME
        && name.trim() == name
        && !name.chars().any(char::is_control);
    ok.then_some(()).ok_or(InvalidName)
}

impl Interface {
    /// Checks `name` with this platform's rule: Windows' on Windows,
    /// Linux's everywhere else (pinning fails off Linux and Windows
    /// anyway).
    pub fn parse(name: &str) -> Result<Interface, InvalidName> {
        if cfg!(windows) {
            check_windows_name(name)?;
        } else {
            check_linux_name(name)?;
        }
        Ok(Interface(name.into()))
    }

    pub fn name(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Interface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&*self.0, f)
    }
}

impl fmt::Display for Interface {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Pins `socket`, about to bind `addr`, to `iface`, and returns the
/// address to bind. Call it before `bind` and `connect`; a socket that
/// connects without binding binds the returned address first (Windows
/// needs it; on Linux it's `addr` unchanged). The crawl's sockets use
/// [`Guard::pin`], which reads the guard's last check instead of looking
/// the interface up again.
///
/// Fails, and the socket must not be used, when the interface is missing
/// (Linux: `ENODEV`), has no address of `addr`'s family ([`is_no_family`]:
/// a socket of that family would carry another interface's source
/// address), or `addr` names a specific address that isn't the
/// interface's (Windows). Every failure is marked as a pin's
/// ([`pin_failure`]).
pub fn pin(socket: &Socket, iface: &Interface, addr: SocketAddr) -> io::Result<SocketAddr> {
    PINS.fetch_add(1, Ordering::Relaxed);
    pin_os(socket, iface, addr, PinLink::Look).map_err(Pinned::wrap)
}

/// The interface's link as a pin sees it: the guard's last check, none
/// (it's down), or one to look up now.
enum PinLink<'a> {
    Seen(&'a Link),
    Down,
    Look,
}

#[cfg(target_os = "linux")]
fn pin_os(
    socket: &Socket,
    iface: &Interface,
    addr: SocketAddr,
    link: PinLink<'_>,
) -> io::Result<SocketAddr> {
    // The device first: a missing one is `ENODEV`, whatever else is true.
    socket.bind_device(Some(iface.name().as_bytes()))?;
    let looked;
    let link = match link {
        PinLink::Seen(link) => link,
        // Down by the last check: refused, as on Windows. A device that's
        // up with no address (`no_address`) would take another
        // interface's source address.
        PinLink::Down => return Err(while_down()),
        PinLink::Look => {
            looked = check(iface).map_err(Down::into_io)?;
            &looked
        }
    };
    family(link, addr)?;
    Ok(addr)
}

#[cfg(windows)]
fn pin_os(
    socket: &Socket,
    iface: &Interface,
    addr: SocketAddr,
    link: PinLink<'_>,
) -> io::Result<SocketAddr> {
    let looked;
    let link = match link {
        PinLink::Seen(link) => link,
        PinLink::Down => return Err(while_down()),
        PinLink::Look => {
            looked = check_os(iface).map_err(Down::into_io)?;
            &looked
        }
    };
    let ip = family(link, addr)?;
    no_mapped(addr.ip())?;
    no_mapped(ip)?;
    if !addr.ip().is_unspecified() && addr.ip() != ip {
        return Err(io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            format!("{} isn't an address of {iface}", addr.ip()),
        ));
    }
    // Last, once everything else allows the socket: its sends go out by
    // this interface only, whatever the routing table says.
    set_unicast_if(socket, addr.is_ipv6(), unicast_index(link)?)?;
    Ok(SocketAddr::new(ip, addr.port()))
}

/// Refuses an IPv4-mapped IPv6 address (`::ffff:a.b.c.d`) as a pinned
/// socket's address: a dual-stack socket would send it as IPv4, which
/// `IPV6_UNICAST_IF` may not cover. A refused pin ([`is_unicast_if`]),
/// before any option is set.
#[cfg_attr(not(windows), allow(dead_code))]
fn no_mapped(ip: IpAddr) -> io::Result<()> {
    match ip {
        IpAddr::V6(v6) if v6.to_ipv4_mapped().is_some() => Err(unicast_if_failed(io::Error::new(
            io::ErrorKind::InvalidInput,
            "an IPv4-mapped address can't be pinned by IPV6_UNICAST_IF",
        ))),
        _ => Ok(()),
    }
}

/// The index a pin sets ([`set_unicast_if`]): the guard's last check's.
/// None, or 0 (which Windows reads as "unset"), is a refused pin.
#[cfg_attr(not(windows), allow(dead_code))]
fn unicast_index(link: &Link) -> io::Result<u32> {
    match link.index {
        Some(index) if index != 0 => Ok(index),
        _ => Err(unicast_if_failed(io::Error::new(
            io::ErrorKind::NotFound,
            "the network interface has no index",
        ))),
    }
}

/// The level, option and value that pin a socket of this family (`v6`) to
/// interface `index`: `IP_UNICAST_IF` takes the index in network byte
/// order, `IPV6_UNICAST_IF` in host order. Portable, so the byte order is
/// tested on every platform.
#[cfg_attr(not(windows), allow(dead_code))]
fn unicast_if(v6: bool, index: u32) -> (i32, i32, u32) {
    // Winsock's values (ws2ipdef.h): IPPROTO_IP 0, IPPROTO_IPV6 41, and
    // both options 31. Checked against windows-sys on Windows (a test).
    const IPPROTO_IP: i32 = 0;
    const IPPROTO_IPV6: i32 = 41;
    const IP_UNICAST_IF: i32 = 31;
    const IPV6_UNICAST_IF: i32 = 31;
    if v6 {
        (IPPROTO_IPV6, IPV6_UNICAST_IF, index)
    } else {
        (IPPROTO_IP, IP_UNICAST_IF, index.to_be())
    }
}

/// Sets `IP_UNICAST_IF` (`v6` false) or `IPV6_UNICAST_IF` on `socket`, so
/// Windows sends its packets only through interface `index`. The one
/// `unsafe` call owner-decisions §2.90 allows: no crate in the tree wraps
/// these options.
#[cfg(windows)]
fn set_unicast_if(socket: &Socket, v6: bool, index: u32) -> io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{SOCKET, SOCKET_ERROR, setsockopt};
    let (level, name, value) = unicast_if(v6, index);
    // SAFETY: `socket` is borrowed for the whole call, so its handle is an
    // open socket. `optval` points at `value`, a `u32` on this stack frame
    // that outlives the call, and `optlen` is exactly its size (4): both
    // options take a DWORD. setsockopt only reads `optlen` bytes from
    // `optval` and keeps no pointer to it.
    #[allow(unsafe_code)]
    let rc = unsafe {
        setsockopt(
            socket.as_raw_socket() as SOCKET,
            level,
            name,
            (&raw const value).cast(),
            size_of::<u32>() as i32,
        )
    };
    if rc == SOCKET_ERROR {
        return Err(unicast_if_failed(io::Error::last_os_error()));
    }
    Ok(())
}

/// `IP_UNICAST_IF` / `IPV6_UNICAST_IF` couldn't be set ([`is_unicast_if`]).
/// It's a refused pin like any other ([`is_refused`]); it never trips the
/// guard on its own, unless Windows gave `WSAEADDRNOTAVAIL` ([`is_gone`]).
#[derive(Debug)]
struct UnicastIf(io::Error);

impl fmt::Display for UnicastIf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "couldn't limit the socket's sends to the interface: {}",
            self.0
        )
    }
}

impl std::error::Error for UnicastIf {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn unicast_if_failed(e: io::Error) -> io::Error {
    let kind = e.kind();
    io::Error::new(kind, UnicastIf(e))
}

/// Whether a pin failed because `IP_UNICAST_IF` / `IPV6_UNICAST_IF`
/// couldn't be set (Windows).
pub fn is_unicast_if(e: &io::Error) -> bool {
    inner(e).get_ref().is_some_and(|i| i.is::<UnicastIf>())
}

#[cfg(not(any(target_os = "linux", windows)))]
fn pin_os(_: &Socket, _: &Interface, _: SocketAddr, _: PinLink<'_>) -> io::Result<SocketAddr> {
    Err(Down::Unsupported.into_io())
}

/// The interface's address of `addr`'s family, or [`NoFamily`].
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
fn family(link: &Link, addr: SocketAddr) -> io::Result<IpAddr> {
    link.addrs
        .iter()
        .copied()
        .find(|ip| ip.is_ipv6() == addr.is_ipv6())
        .ok_or_else(|| io::Error::new(io::ErrorKind::AddrNotAvailable, NoFamily))
}

static PINS: AtomicU64 = AtomicU64::new(0);

/// Sockets pinned by this process so far, for tests that show a socket
/// constructor goes through [`pin`].
pub fn pins() -> u64 {
    PINS.load(Ordering::Relaxed)
}

/// A [`Guard::pin`] while the guard's last check found the interface
/// unusable: the caller waits for it to come back ([`is_while_down`]).
#[derive(Debug)]
struct WhileDown;

impl fmt::Display for WhileDown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the crawl's network interface is down")
    }
}

impl std::error::Error for WhileDown {}

#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
fn while_down() -> io::Error {
    io::Error::new(io::ErrorKind::NetworkDown, WhileDown)
}

/// Whether a pin failed only because the guard has the interface down:
/// nothing to hold, the crawl waits for it as it does for any drop.
pub fn is_while_down(e: &io::Error) -> bool {
    inner(e).get_ref().is_some_and(|i| i.is::<WhileDown>())
}

/// The interface has no address of the socket's family.
#[derive(Debug)]
struct NoFamily;

impl fmt::Display for NoFamily {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the network interface has no address of this family")
    }
}

impl std::error::Error for NoFamily {}

/// A pin's failure: the socket couldn't be tied to the interface. It
/// keeps the error it wraps ([`pin_failure`]), so a caller can tell it
/// from a bind or connect error of the same kind.
#[derive(Debug)]
struct Pinned(io::Error);

impl Pinned {
    fn wrap(e: io::Error) -> io::Error {
        io::Error::new(e.kind(), Pinned(e))
    }
}

impl fmt::Display for Pinned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "couldn't tie the socket to the network interface: {}",
            self.0
        )
    }
}

impl std::error::Error for Pinned {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

/// The error a pin failed with, if `e` is a pin's failure.
pub fn pin_failure(e: &io::Error) -> Option<&io::Error> {
    e.get_ref()?.downcast_ref::<Pinned>().map(|p| &p.0)
}

/// `e`, or the error inside it if it's a pin's failure.
fn inner(e: &io::Error) -> &io::Error {
    pin_failure(e).unwrap_or(e)
}

/// Whether a pin failed only because the interface has no address of the
/// socket's family: that socket is skipped, and nothing is wrong with the
/// interface.
pub fn is_no_family(e: &io::Error) -> bool {
    inner(e).get_ref().is_some_and(|i| i.is::<NoFamily>())
}

/// Whether a socket error may mean the interface it's pinned to went away,
/// so the guard should look again now rather than at its next check
/// ([`Guard::trip`]): `ENETDOWN` everywhere; `ENODEV` on Linux; on Windows
/// also `WSAEADDRNOTAVAIL`, the main sign the bound address went. Linux's
/// `EADDRNOTAVAIL` doesn't count: it's also what running out of ephemeral
/// ports gives.
pub fn is_gone(e: &io::Error) -> bool {
    let e = inner(e);
    // Nothing new: the guard already has it down.
    if is_no_family(e) || is_while_down(e) {
        return false;
    }
    e.kind() == io::ErrorKind::NetworkDown
        || (cfg!(target_os = "linux") && e.raw_os_error() == Some(19))
        || (cfg!(windows) && e.kind() == io::ErrorKind::AddrNotAvailable)
}

/// Whether `e` is a pin refused outright: a pin's failure ([`pin_failure`])
/// that isn't a missing family. The device is missing, pinning isn't
/// allowed (Linux before 5.7 without `CAP_NET_RAW`) or isn't supported
/// here. The crawl can't use the interface, so it stays down
/// ([`Guard::hold`]). A bind's own error (a port below 1024, a port in
/// use) isn't one, nor is a pin while the guard has it down
/// ([`is_while_down`]).
pub fn is_refused(e: &io::Error) -> bool {
    pin_failure(e).is_some() && !is_no_family(e) && !is_while_down(e)
}

/// Why the interface can't be used. [`code`](Self::code) is the stable
/// code the API gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Down {
    /// No interface has that name.
    Missing,
    /// It exists but its link is down.
    Down,
    /// It has no address to bind (Windows).
    NoAddress,
    /// The crawl's sockets can't be pinned to it ([`Guard::hold`]).
    BindFailed,
    /// This platform can't pin a socket to an interface.
    Unsupported,
    /// Windows: weak-host send or forwarding is on, or those settings
    /// couldn't be read, so a pinned socket could leave by another route
    /// ([`crate::host_model`]). Its code is the [`HostModel`]'s own.
    ///
    /// [`HostModel`]: crate::host_model::HostModel
    HostModel(crate::host_model::HostModel),
}

impl Down {
    pub const fn code(self) -> &'static str {
        match self {
            Down::Missing => "missing",
            Down::Down => "down",
            Down::NoAddress => "no_address",
            Down::BindFailed => "bind_failed",
            Down::Unsupported => "unsupported",
            Down::HostModel(why) => why.code(),
        }
    }

    fn into_io(self) -> io::Error {
        let kind = match self {
            Down::Unsupported => io::ErrorKind::Unsupported,
            Down::NoAddress => io::ErrorKind::AddrNotAvailable,
            _ => io::ErrorKind::NotFound,
        };
        io::Error::new(kind, format!("network interface {}", self.code()))
    }
}

/// What a check saw of a usable interface: its index and its addresses,
/// at most one per family. Two checks that see different links (a new
/// index: the interface was made again; a new address) mean the old
/// sockets are stale.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Link {
    pub index: Option<u32>,
    pub addrs: Vec<IpAddr>,
}

/// `iface`'s addresses as [`Link::addrs`] keeps them: link-local and
/// unspecified ones left out (a link-local v6 address needs a scope id the
/// crawl's sockets don't carry, and can't reach the DHT), then the lowest
/// of each family, so the same one each time.
#[cfg(any(target_os = "linux", windows))]
fn usable_addrs(mine: &[if_addrs::Interface]) -> Vec<IpAddr> {
    let mut addrs: Vec<IpAddr> = mine
        .iter()
        .map(|i| i.ip())
        .filter(|ip| match ip {
            IpAddr::V4(v4) => !v4.is_unspecified() && !v4.is_link_local(),
            IpAddr::V6(v6) => !v6.is_unspecified() && !v6.is_unicast_link_local(),
        })
        .collect();
    addrs.sort();
    let v4 = addrs.iter().copied().find(IpAddr::is_ipv4);
    let v6 = addrs.iter().copied().find(IpAddr::is_ipv6);
    v4.into_iter().chain(v6).collect()
}

/// An interface that's up, for someone to choose from ([`list`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub name: String,
    /// One address, IPv4 where it has one.
    pub addr: IpAddr,
    /// A tunnel, as VPNs make, rather than a network card. A guess.
    pub tunnel: bool,
}

/// The interfaces the crawl could be limited to now, loopback left out, by
/// name: [`Interface::parse`] takes the name, so no address label such as
/// `eth0:1`, and [`check`] doesn't call it missing, down or without an
/// address. Empty where the system won't say, or where the crawl can't be
/// limited to one ([`check`]).
pub fn list() -> Vec<Found> {
    list_os()
}

#[cfg(any(target_os = "linux", windows))]
fn list_os() -> Vec<Found> {
    let Ok(all) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let mut by_name = std::collections::BTreeMap::<String, Vec<if_addrs::Interface>>::new();
    for i in all.into_iter().filter(|i| !i.is_loopback()) {
        by_name.entry(i.name.clone()).or_default().push(i);
    }
    by_name
        .into_iter()
        .filter_map(|(name, mine)| {
            let iface = Interface::parse(&name).ok()?;
            if let Err(Down::Missing | Down::Down | Down::NoAddress) = check(&iface) {
                return None;
            }
            let addr = *usable_addrs(&mine).first()?;
            let tunnel = looks_like_a_vpn(&name, mine.iter().any(|i| i.is_p2p));
            Some(Found { name, addr, tunnel })
        })
        .collect()
}

#[cfg(not(any(target_os = "linux", windows)))]
fn list_os() -> Vec<Found> {
    Vec::new()
}

/// Whether it's likely a VPN's. A `ppp` device is as often the home's own
/// broadband, dialled from this computer, so it isn't one. Nor is Windows'
/// point-to-point kind by itself: that has dial-up in it, and Teredo.
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
fn looks_like_a_vpn(name: &str, point_to_point: bool) -> bool {
    let dialled = cfg!(windows) || name.starts_with("ppp");
    named_like_a_tunnel(name) || (point_to_point && !dialled)
}

/// VPN programs that make something other than a point-to-point device: a
/// bridge (`tap0`), or on Windows an adapter with their name.
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
fn named_like_a_tunnel(name: &str) -> bool {
    let name = name.to_lowercase();
    ["wg", "tun", "tap"].iter().any(|p| {
        name.strip_prefix(p)
            .is_some_and(|rest| rest.chars().all(|c| c.is_ascii_digit()))
    }) || [
        "vpn",
        "wireguard",
        "wintun",
        "nordlynx",
        "mullvad",
        "tailscale",
        "warp",
    ]
    .iter()
    .any(|p| name.contains(p))
}

/// Checks the interface now.
///
/// - **Linux:** `/sys/class/net/<name>`: `IFF_UP` set, `operstate` not
///   `down`, `lowerlayerdown`, `notpresent` or `dormant` (tunnels report
///   `unknown`), and no `carrier` of 0 where the kernel reports one. A
///   WireGuard tunnel with no live peer still reads up: the kernel can't
///   tell; its packets still go nowhere else.
///   Its addresses come from the system's list (`getifaddrs`).
/// - **Windows:** an adapter with that friendly name, operationally up,
///   and weak-host send and forwarding off on every connected interface
///   of the families it has addresses of ([`crate::host_model`]).
///
/// An interface with no usable address is down (`no_address`): a socket
/// pinned to it would send with another interface's source address.
pub fn check(iface: &Interface) -> Result<Link, Down> {
    check_os(iface)
}

#[cfg(target_os = "linux")]
fn check_os(iface: &Interface) -> Result<Link, Down> {
    // The name passed `check_linux_name`, so it's one path segment.
    let read =
        |file: &str| std::fs::read_to_string(format!("/sys/class/net/{}/{file}", iface.name()));
    let flags = read("flags").map_err(|_| Down::Missing)?;
    let flags = u32::from_str_radix(flags.trim().trim_start_matches("0x"), 16)
        .map_err(|_| Down::Missing)?;
    const IFF_UP: u32 = 0x1;
    if flags & IFF_UP == 0 {
        return Err(Down::Down);
    }
    let oper = read("operstate").map_err(|_| Down::Missing)?;
    if matches!(
        oper.trim(),
        "down" | "lowerlayerdown" | "notpresent" | "dormant"
    ) {
        return Err(Down::Down);
    }
    if read("carrier").is_ok_and(|c| c.trim() == "0") {
        return Err(Down::Down);
    }
    let index = read("ifindex")
        .map_err(|_| Down::Missing)?
        .trim()
        .parse()
        .map_err(|_| Down::Missing)?;
    let all = if_addrs::get_if_addrs().map_err(|_| Down::Missing)?;
    let mine: Vec<_> = all.into_iter().filter(|i| i.name == iface.name()).collect();
    let addrs = usable_addrs(&mine);
    if addrs.is_empty() {
        return Err(Down::NoAddress);
    }
    Ok(Link {
        index: Some(index),
        addrs,
    })
}

/// Windows: the adapter's link, then the host model
/// ([`crate::host_model`]): with weak-host send or forwarding on, a
/// pinned socket could still leave by another route, so the interface is
/// unusable until they're off.
#[cfg(windows)]
fn check_os(iface: &Interface) -> Result<Link, Down> {
    crate::host_model::checked(windows_link(iface)?, crate::host_model::read_for_check)
}

#[cfg(windows)]
fn windows_link(iface: &Interface) -> Result<Link, Down> {
    let all = if_addrs::get_if_addrs().map_err(|_| Down::Missing)?;
    // Windows compares adapter names without regard to case.
    let mine: Vec<_> = all
        .into_iter()
        .filter(|i| i.name.eq_ignore_ascii_case(iface.name()))
        .collect();
    if mine.is_empty() {
        return Err(Down::Missing);
    }
    if !mine
        .iter()
        .any(|i| i.oper_status == if_addrs::IfOperStatus::Up)
    {
        return Err(Down::Down);
    }
    let addrs = usable_addrs(&mine);
    if addrs.is_empty() {
        return Err(Down::NoAddress);
    }
    Ok(Link {
        index: windows_index(
            &mine.iter().map(|i| (i.ip(), i.index)).collect::<Vec<_>>(),
            &addrs,
        ),
        addrs,
    })
}

/// The one index the kept addresses' entries share: Windows gives IPv4
/// entries the adapter's `IfIndex` and IPv6 ones its `Ipv6IfIndex`, the
/// same number since Vista. If they ever differ (or one is missing), none:
/// every pin is then refused ([`unicast_index`]), never pinned to the
/// wrong index.
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_index(mine: &[(IpAddr, Option<u32>)], addrs: &[IpAddr]) -> Option<u32> {
    let mut indices = addrs.iter().map(|a| {
        mine.iter()
            .find(|(ip, _)| ip == a)
            .and_then(|(_, index)| *index)
    });
    let first = indices.next()??;
    indices.all(|i| i == Some(first)).then_some(first)
}

#[cfg(not(any(target_os = "linux", windows)))]
fn check_os(_: &Interface) -> Result<Link, Down> {
    Err(Down::Unsupported)
}

/// The interface as the crawl sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Usable. `generation` changes each time it comes (back) up or its
    /// link changes; sockets made under an older one are stale.
    Up {
        generation: u64,
    },
    Down(Down),
}

impl State {
    pub fn is_up(self) -> bool {
        matches!(self, State::Up { .. })
    }
}

type Probe = dyn Fn(&Interface) -> Result<Link, Down> + Send + Sync;

/// Watches one interface for the crawl: [`check`]s it every
/// [`CHECK_EVERY`] ([`run`](Self::run)), marks it down at once when a
/// socket reports it may be gone ([`trip`](Self::trip)) and has `run`
/// check it again straight away, and holds it down while the crawl's
/// sockets can't be pinned to it ([`hold`](Self::hold)).
pub struct Guard {
    iface: Interface,
    probe: Box<Probe>,
    state: watch::Sender<State>,
    seen: std::sync::Mutex<Seen>,
    /// One check at a time, so an older probe's answer can't overwrite a
    /// newer one's.
    probing: std::sync::Mutex<()>,
    /// Wakes [`run`](Self::run) for a check after a trip.
    wake: Arc<tokio::sync::Notify>,
    generation: AtomicU64,
    trips: AtomicU64,
}

#[derive(Default)]
struct Seen {
    /// The link last seen usable; `None` while it isn't.
    link: Option<Link>,
    /// Down for this reason whatever the checks say, until released.
    held: Option<Down>,
    /// Bumped by each trip: a check that started before one doesn't bring
    /// the interface back up on its own answer.
    tripped: u64,
}

impl fmt::Debug for Guard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Guard")
            .field("iface", &self.iface)
            .field("state", &*self.state.borrow())
            .finish_non_exhaustive()
    }
}

impl Guard {
    /// A guard that has checked `iface` once already.
    pub fn new(iface: Interface) -> Arc<Guard> {
        Guard::with_probe(iface, check)
    }

    /// With another probe, for tests.
    pub fn with_probe(
        iface: Interface,
        probe: impl Fn(&Interface) -> Result<Link, Down> + Send + Sync + 'static,
    ) -> Arc<Guard> {
        let guard = Arc::new(Guard {
            iface,
            probe: Box::new(probe),
            state: watch::Sender::new(State::Down(Down::Missing)),
            seen: std::sync::Mutex::default(),
            probing: std::sync::Mutex::new(()),
            wake: Arc::new(tokio::sync::Notify::new()),
            generation: AtomicU64::new(0),
            trips: AtomicU64::new(0),
        });
        guard.poll();
        guard
    }

    pub fn interface(&self) -> &Interface {
        &self.iface
    }

    pub fn state(&self) -> State {
        *self.state.borrow()
    }

    pub fn subscribe(&self) -> watch::Receiver<State> {
        self.state.subscribe()
    }

    /// Times the published state went from up to down.
    pub fn trips(&self) -> u64 {
        self.trips.load(Ordering::Relaxed)
    }

    fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The generation of the link last seen usable, held or not: a node
    /// started now is stale once the state's generation differs.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    /// Whether the last check found the interface usable, held or not.
    pub fn link_up(&self) -> bool {
        self.seen().link.is_some()
    }

    /// Whether the last check found an address of `ip`'s family on the
    /// interface: a connection to `ip` through it would otherwise carry
    /// another interface's source address. False while it's down. An
    /// IPv4-mapped IPv6 address counts as the IPv4 address it carries (a
    /// v6 socket sends it as IPv4).
    pub fn has_family(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();
        self.seen()
            .link
            .as_ref()
            .is_some_and(|l| l.addrs.iter().any(|a| a.is_ipv6() == ip.is_ipv6()))
    }

    /// [`pin`] for the crawl's sockets, from the last check: its addresses
    /// (Windows binds one; both check the socket's family), and refused
    /// ([`is_while_down`]) while that check found the interface unusable,
    /// so a drop between a caller's state check and its pin sends nothing.
    pub fn pin(&self, socket: &Socket, addr: SocketAddr) -> io::Result<SocketAddr> {
        PINS.fetch_add(1, Ordering::Relaxed);
        let link = self.seen().link.clone();
        let link = match &link {
            Some(link) => PinLink::Seen(link),
            None => PinLink::Down,
        };
        pin_os(socket, &self.iface, addr, link).map_err(Pinned::wrap)
    }

    /// With `seen` locked: publishes what `seen` now says.
    fn publish(&self, seen: &Seen) {
        let next = match (seen.held, &seen.link) {
            (Some(why), _) => State::Down(why),
            (None, Some(_)) => State::Up {
                generation: self.generation.load(Ordering::Relaxed),
            },
            // Down for whatever reason the state already says.
            (None, None) => return,
        };
        self.publish_state(next);
    }

    fn publish_state(&self, next: State) {
        let was_up = self.state.borrow().is_up();
        let changed = self.state.send_if_modified(|s| {
            let changed = *s != next;
            *s = next;
            changed
        });
        if changed && was_up && !next.is_up() {
            self.trips.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Checks the interface now and publishes what changed. A link that
    /// differs from the last one seen (a new index or address) is a new
    /// generation: the old sockets are stale. One check runs at a time;
    /// a check that a trip overtook doesn't bring the interface back up.
    /// It can block (sysfs reads; Windows lists every adapter): from async
    /// code, call it on the blocking pool, as [`run`](Self::run) does.
    pub fn poll(&self) -> State {
        let _one = self.probing.lock().unwrap_or_else(|e| e.into_inner());
        let tripped = self.seen().tripped;
        let probed = (self.probe)(&self.iface);
        let mut seen = self.seen();
        match probed {
            Ok(_) if seen.tripped != tripped => {
                // A trip came in while probing: check again.
                self.wake.notify_one();
            }
            Ok(now) => {
                if seen.link.as_ref() != Some(&now) {
                    seen.link = Some(now);
                    self.generation.fetch_add(1, Ordering::Relaxed);
                }
                self.publish(&seen);
            }
            Err(why) => {
                seen.link = None;
                self.publish_state(State::Down(seen.held.unwrap_or(why)));
            }
        }
        drop(seen);
        self.state()
    }

    /// A pinned socket failed: when the error says the interface may be
    /// gone ([`is_gone`]), the crawl goes down now (`down`) and
    /// [`run`](Self::run) checks again at once. That check decides: gone
    /// stays down; there (or made again) is up under a new generation, so
    /// every socket is made again. It never blocks, and a burst of such
    /// errors marks it down once.
    pub fn trip(&self, e: &io::Error) {
        if !is_gone(e) {
            return;
        }
        let mut seen = self.seen();
        seen.tripped += 1;
        if seen.link.take().is_some() {
            self.publish_state(State::Down(seen.held.unwrap_or(Down::Down)));
        }
        drop(seen);
        self.wake.notify_one();
    }

    /// The crawl's sockets can't be pinned ([`is_refused`]): down for
    /// `why`, whatever the checks say, until [`release`](Self::release).
    pub fn hold(&self, why: Down) {
        let mut seen = self.seen();
        seen.held = Some(why);
        self.publish(&seen);
    }

    /// Ends a [`hold`](Self::hold): up again if the last check found the
    /// interface usable, under the same generation; otherwise down for the
    /// reason the next check gives.
    pub fn release(&self) {
        let mut seen = self.seen();
        if seen.held.take().is_some() {
            if seen.link.is_none() {
                drop(seen);
                self.wake.notify_one();
                return;
            }
            self.publish(&seen);
        }
    }

    /// Checks every `every`, and at once after a trip, until the last
    /// strong reference goes. Each check runs on the blocking pool.
    pub async fn run(self: Arc<Guard>, every: Duration) {
        let (weak, wake) = (Arc::downgrade(&self), self.wake.clone());
        drop(self);
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            // Only the notifier is held while waiting, so dropping the
            // guard ends the loop at its next wake.
            tokio::select! {
                _ = tick.tick() => {}
                () = wake.notified() => {}
            }
            let Some(guard) = weak.upgrade() else { break };
            let _ = tokio::task::spawn_blocking(move || {
                guard.poll();
            })
            .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_model::HostModel;
    use std::sync::Mutex;

    #[test]
    fn a_vpns_usual_names_are_told_from_network_cards() {
        for vpn in [
            "wg0",
            "tun0",
            "tap1",
            "wg",
            "NordLynx",
            "ProtonVPN",
            "WireGuard Tunnel",
            "wg0-mullvad",
            "Tailscale",
            "CloudflareWARP",
        ] {
            assert!(named_like_a_tunnel(vpn), "{vpn}");
        }
        for card in [
            "eth0",
            "enp3s0",
            "wlan0",
            "Wi-Fi",
            "Ethernet 2",
            "docker0",
            "tunnels",
        ] {
            assert!(!named_like_a_tunnel(card), "{card}");
        }
    }

    #[test]
    fn dialled_broadband_isnt_offered_as_a_vpn() {
        for home in ["ppp0", "ppp1"] {
            assert!(!looks_like_a_vpn(home, true), "{home}");
        }
        assert!(looks_like_a_vpn("wg0", true) && looks_like_a_vpn("wg0", false));
        assert_eq!(looks_like_a_vpn("work", true), !cfg!(windows));
        assert!(!looks_like_a_vpn("eth0", false));
    }

    #[test]
    fn the_list_leaves_out_loopback_and_names_each_once() {
        let found = list();
        assert!(
            found
                .iter()
                .all(|i| !i.addr.is_loopback() && !i.name.is_empty())
        );
        for i in &found {
            let usable = check(&Interface::parse(&i.name).unwrap());
            assert!(
                !matches!(usable, Err(Down::Missing | Down::Down | Down::NoAddress)),
                "{i:?}"
            );
        }
        let mut names: Vec<_> = found.iter().map(|i| &i.name).collect();
        names.dedup();
        assert_eq!(names.len(), found.len());
    }

    #[test]
    fn linux_names_follow_the_kernels_rule() {
        // `$(x)` is visible ASCII, so valid; the name never reaches a
        // shell, only a socket option and one sysfs path segment.
        for ok in [
            "wg0",
            "tun0",
            "eth0.100",
            "br-1a2b3c4d5e6f",
            "a",
            "x_y-z",
            "$(x)",
        ] {
            assert_eq!(check_linux_name(ok), Ok(()), "{ok}");
        }
        for bad in [
            "",
            ".",
            "..",
            "wg/0",
            "wg:0",
            "wg 0",
            "sixteen-bytes-xx",
            "tab\t",
            "nul\0",
            "é",
        ] {
            assert_eq!(check_linux_name(bad), Err(InvalidName), "{bad:?}");
        }
    }

    #[test]
    fn windows_names_allow_friendly_names_only() {
        for ok in [
            "WireGuard Tunnel",
            "Ethernet 2",
            "Local Area Connection* 1",
            "wg0",
        ] {
            assert_eq!(check_windows_name(ok), Ok(()), "{ok}");
        }
        let long = "x".repeat(MAX_NAME + 1);
        for bad in ["", " wg0", "wg0 ", "a\nb", "a\0b", long.as_str()] {
            assert_eq!(check_windows_name(bad), Err(InvalidName), "{bad:?}");
        }
        assert_eq!(check_windows_name(&"é".repeat(MAX_NAME)), Ok(()));
    }

    #[test]
    fn down_codes_are_stable() {
        let codes: Vec<_> = [
            Down::Missing,
            Down::Down,
            Down::NoAddress,
            Down::BindFailed,
            Down::Unsupported,
            Down::HostModel(HostModel::WeakHostSend),
            Down::HostModel(HostModel::Forwarding),
            Down::HostModel(HostModel::Unreadable),
        ]
        .map(Down::code)
        .into();
        assert_eq!(
            codes,
            [
                "missing",
                "down",
                "no_address",
                "bind_failed",
                "unsupported",
                "weak_host_send",
                "forwarding",
                "host_model_unreadable",
            ]
        );
    }

    #[test]
    fn gone_errors_are_recognised() {
        assert!(is_gone(&io::Error::from(io::ErrorKind::NetworkDown)));
        // Windows: the bound address went. Linux: it's also what running
        // out of ephemeral ports gives, so not a sign the interface went.
        assert_eq!(
            is_gone(&io::Error::from(io::ErrorKind::AddrNotAvailable)),
            cfg!(windows)
        );
        let no_family = io::Error::new(io::ErrorKind::AddrNotAvailable, NoFamily);
        assert!(!is_gone(&no_family), "a missing family never trips");
        // Seen through a pin's wrapper too.
        assert!(is_gone(&Pinned::wrap(io::Error::from(
            io::ErrorKind::NetworkDown
        ))));
        assert!(!is_gone(&io::Error::from(io::ErrorKind::ConnectionRefused)));
        assert!(!is_gone(&io::Error::from(io::ErrorKind::TimedOut)));
        assert_eq!(
            is_gone(&io::Error::from_raw_os_error(19)),
            cfg!(target_os = "linux")
        );
    }

    // Windows' `Link` has addresses too; elsewhere the update is empty.
    #[allow(clippy::needless_update)]
    fn link(index: u32) -> Link {
        Link {
            index: Some(index),
            ..Link::default()
        }
    }

    /// A guard over a probe the test sets.
    fn scripted(first: Result<Link, Down>) -> (Arc<Guard>, Arc<Mutex<Result<Link, Down>>>) {
        let seen = Arc::new(Mutex::new(first));
        let s = seen.clone();
        let guard = Guard::with_probe(Interface::parse("wg0").unwrap(), move |_| {
            s.lock().unwrap().clone()
        });
        (guard, seen)
    }

    #[test]
    fn the_guard_follows_the_link_and_changes_generation_on_each_return() {
        let (guard, seen) = scripted(Err(Down::Missing));
        assert_eq!(guard.state(), State::Down(Down::Missing), "starts down");
        *seen.lock().unwrap() = Ok(link(7));
        assert_eq!(guard.poll(), State::Up { generation: 1 });
        assert_eq!(guard.poll(), State::Up { generation: 1 }, "same link");
        *seen.lock().unwrap() = Err(Down::Down);
        assert_eq!(guard.poll(), State::Down(Down::Down));
        assert_eq!(guard.trips(), 1);
        *seen.lock().unwrap() = Ok(link(7));
        assert_eq!(guard.poll(), State::Up { generation: 2 }, "back: rebind");
        // Made again with a new index while we weren't looking: stale.
        *seen.lock().unwrap() = Ok(link(9));
        assert_eq!(guard.poll(), State::Up { generation: 3 });
        assert_eq!(guard.trips(), 1, "no down in between");
    }

    #[test]
    fn a_trip_marks_it_down_at_once_and_the_next_check_decides() {
        let (guard, seen) = scripted(Ok(link(3)));
        assert_eq!(guard.state(), State::Up { generation: 1 });
        guard.trip(&io::Error::from(io::ErrorKind::ConnectionReset));
        assert!(guard.state().is_up(), "an ordinary error isn't a trip");
        guard.trip(&io::Error::from(io::ErrorKind::NetworkDown));
        assert_eq!(
            guard.state(),
            State::Down(Down::Down),
            "down without a probe"
        );
        // A burst marks it down once.
        for _ in 0..100 {
            guard.trip(&io::Error::from(io::ErrorKind::NetworkDown));
        }
        assert_eq!(guard.trips(), 1);
        // Still there: back up under a new generation, so every socket is
        // made again.
        assert_eq!(guard.poll(), State::Up { generation: 2 });
        // Gone: the check keeps it down, for its own reason.
        guard.trip(&io::Error::from(io::ErrorKind::NetworkDown));
        *seen.lock().unwrap() = Err(Down::Missing);
        assert_eq!(guard.poll(), State::Down(Down::Missing));
    }

    #[test]
    fn a_check_a_trip_overtook_doesnt_bring_it_back_up() {
        // The probe itself trips the guard, as a socket error arriving
        // mid-check would: the check's "up" must not stand.
        let me: Arc<std::sync::OnceLock<std::sync::Weak<Guard>>> = Arc::default();
        let trip_next = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (m, t) = (me.clone(), trip_next.clone());
        let guard = Guard::with_probe(Interface::parse("wg0").unwrap(), move |_| {
            if t.swap(false, Ordering::SeqCst)
                && let Some(g) = m.get().and_then(std::sync::Weak::upgrade)
            {
                g.trip(&io::Error::from(io::ErrorKind::NetworkDown));
            }
            Ok(link(1))
        });
        me.set(Arc::downgrade(&guard)).unwrap();
        assert!(guard.state().is_up());
        guard.trip(&io::Error::from(io::ErrorKind::NetworkDown));
        trip_next.store(true, Ordering::SeqCst);
        assert_eq!(
            guard.poll(),
            State::Down(Down::Down),
            "overtaken: stays down"
        );
        assert_eq!(
            guard.poll(),
            State::Up { generation: 2 },
            "the next check decides"
        );
    }

    #[test]
    fn a_hold_stays_down_through_checks_until_released() {
        let (guard, seen) = scripted(Ok(link(3)));
        guard.hold(Down::BindFailed);
        assert_eq!(guard.state(), State::Down(Down::BindFailed));
        for _ in 0..3 {
            assert_eq!(guard.poll(), State::Down(Down::BindFailed), "held");
        }
        assert!(guard.link_up(), "the link itself is fine");
        assert_eq!(guard.trips(), 1, "one trip for the whole hold");
        guard.release();
        assert_eq!(guard.state(), State::Up { generation: 1 }, "same link");
        // Released while the interface is gone: down for that reason.
        guard.hold(Down::BindFailed);
        *seen.lock().unwrap() = Err(Down::Missing);
        assert_eq!(guard.poll(), State::Down(Down::BindFailed));
        guard.release();
        assert_eq!(guard.poll(), State::Down(Down::Missing));
    }

    #[test]
    fn only_a_pins_own_failure_is_a_refusal() {
        let e = Pinned::wrap(io::Error::new(io::ErrorKind::AddrNotAvailable, NoFamily));
        assert!(is_no_family(&e) && !is_gone(&e) && !is_refused(&e));
        assert!(!is_no_family(&io::Error::from(
            io::ErrorKind::AddrNotAvailable
        )));
        let denied = Pinned::wrap(io::Error::from(io::ErrorKind::PermissionDenied));
        assert!(is_refused(&denied));
        assert_eq!(
            pin_failure(&denied).map(io::Error::kind),
            Some(io::ErrorKind::PermissionDenied)
        );
        // A bind's own EACCES (a port below 1024) is the bind's, not a pin's.
        assert!(!is_refused(&io::Error::from(
            io::ErrorKind::PermissionDenied
        )));
        assert!(!is_refused(&io::Error::from(io::ErrorKind::AddrInUse)));
    }

    #[test]
    fn a_family_the_interface_lacks_has_no_socket() {
        let v4_only = Link {
            index: Some(1),
            addrs: vec!["10.64.0.2".parse().unwrap()],
        };
        assert_eq!(
            family(&v4_only, "0.0.0.0:0".parse().unwrap()).unwrap(),
            "10.64.0.2".parse::<IpAddr>().unwrap()
        );
        let e = family(&v4_only, "[::]:0".parse().unwrap()).unwrap_err();
        assert!(is_no_family(&e), "{e}");
    }

    #[test]
    fn has_family_follows_the_last_link() {
        let (guard, seen) = scripted(Ok(Link {
            index: Some(1),
            addrs: vec!["10.64.0.2".parse().unwrap()],
        }));
        guard.poll();
        assert!(guard.has_family("203.0.113.9".parse().unwrap()));
        assert!(!guard.has_family("2001:db8::66".parse().unwrap()));
        assert!(
            guard.has_family("::ffff:203.0.113.9".parse().unwrap()),
            "IPv4-mapped: IPv4 on the wire"
        );
        *seen.lock().unwrap() = Err(Down::Down);
        guard.poll();
        assert!(!guard.has_family("203.0.113.9".parse().unwrap()), "down");
    }

    /// A pin while the last check found the interface unusable is refused,
    /// whatever made a caller try: a device up with no address would
    /// otherwise send with another interface's source address. It's a
    /// wait, not a hold.
    #[cfg(any(target_os = "linux", windows))]
    #[test]
    fn a_pin_while_the_guard_is_down_is_refused_as_a_wait() {
        let guard = Guard::with_probe(Interface::parse("lo").unwrap(), |_| Err(Down::NoAddress));
        assert_eq!(guard.poll(), State::Down(Down::NoAddress));
        let socket = Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None).unwrap();
        let e = guard
            .pin(&socket, "0.0.0.0:0".parse().unwrap())
            .unwrap_err();
        assert!(
            is_while_down(&e) && !is_refused(&e) && !is_no_family(&e),
            "{e}"
        );
        assert!(!is_gone(&e), "no trip: the guard already has it down");
        assert!(pin_failure(&e).is_some(), "still marked as a pin's");
    }

    /// Linux: a guard whose link has only an IPv4 address refuses an IPv6
    /// socket, which would otherwise leave through the interface with
    /// another interface's source address.
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_refuses_a_family_the_interface_has_no_address_of() {
        let guard = Guard::with_probe(Interface::parse("lo").unwrap(), |_| {
            Ok(Link {
                index: Some(1),
                addrs: vec!["127.0.0.1".parse().unwrap()],
            })
        });
        let Ok(v6) = Socket::new(socket2::Domain::IPV6, socket2::Type::DGRAM, None) else {
            println!("skipped: this host has no IPv6 sockets");
            return;
        };
        let e = guard.pin(&v6, "[::]:0".parse().unwrap()).unwrap_err();
        assert!(is_no_family(&e) && !is_refused(&e), "{e}");
        let v4 = Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None).unwrap();
        guard.pin(&v4, "0.0.0.0:0".parse().unwrap()).unwrap();
    }

    #[test]
    fn subscribers_see_each_change_once() {
        let (guard, seen) = scripted(Ok(link(1)));
        let mut rx = guard.subscribe();
        rx.borrow_and_update();
        guard.poll();
        assert!(!rx.has_changed().unwrap(), "no change, no wake");
        *seen.lock().unwrap() = Err(Down::Missing);
        guard.poll();
        guard.poll();
        assert!(rx.has_changed().unwrap());
        assert_eq!(*rx.borrow_and_update(), State::Down(Down::Missing));
        guard.poll();
        assert!(!rx.has_changed().unwrap(), "still down: no second wake");
    }

    #[tokio::test]
    async fn run_polls_until_the_guard_is_dropped() {
        let (guard, seen) = scripted(Err(Down::Missing));
        let task = tokio::spawn(guard.clone().run(Duration::from_millis(10)));
        let mut rx = guard.subscribe();
        *seen.lock().unwrap() = Ok(link(1));
        tokio::time::timeout(Duration::from_secs(10), rx.wait_for(|s| s.is_up()))
            .await
            .expect("up within 10 s")
            .unwrap();
        drop(rx);
        drop(guard);
        tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("stops once dropped")
            .unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_missing_interface_fails_the_pin_and_the_check() {
        let iface = Interface::parse("lsnone0").unwrap();
        assert_eq!(check(&iface), Err(Down::Missing));
        let s = Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None).unwrap();
        let before = pins();
        let e = pin(&s, &iface, "0.0.0.0:0".parse().unwrap()).unwrap_err();
        let os = pin_failure(&e).expect("a pin's failure");
        assert_eq!(os.raw_os_error(), Some(19), "ENODEV: {e}");
        assert!(is_gone(&e) && is_refused(&e));
        assert!(pins() > before);
    }

    /// The first interface that isn't loopback and checks up.
    #[cfg(target_os = "linux")]
    fn other_interface() -> Option<Interface> {
        let mut names: Vec<String> = std::fs::read_dir("/sys/class/net")
            .ok()?
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .collect();
        names.sort();
        names
            .iter()
            .filter(|n| *n != "lo")
            .filter_map(|n| Interface::parse(n).ok())
            .find(|i| check(i).is_ok())
    }

    /// The pin overrides the routing table: a loopback server, which the
    /// table reaches through `lo`, can't be reached by a socket pinned to
    /// another interface, and can by one pinned to `lo` or not pinned.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_pinned_socket_uses_only_its_interface() {
        use std::net::TcpListener;
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let to: SocketAddr = server.local_addr().unwrap();
        let dial = |iface: Option<&Interface>| {
            let s = Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
            if let Some(i) = iface {
                pin(&s, i, "0.0.0.0:0".parse().unwrap()).unwrap();
            }
            s.connect_timeout(&to.into(), Duration::from_secs(10))
        };
        dial(None).expect("unpinned reaches loopback");
        let lo = Interface::parse("lo").unwrap();
        assert!(check(&lo).is_ok(), "lo is always up");
        dial(Some(&lo)).expect("pinned to lo reaches loopback");
        let Some(other) = other_interface() else {
            println!("skipped the second half: no interface but lo is up here");
            return;
        };
        assert!(
            dial(Some(&other)).is_err(),
            "a socket pinned to {other} reached loopback through lo"
        );
    }

    /// `IP_UNICAST_IF` takes the index in network byte order,
    /// `IPV6_UNICAST_IF` in host order (Winsock's documented contract), on
    /// the two options' own levels.
    #[test]
    fn unicast_if_byte_order() {
        let (level, name, value) = unicast_if(false, 0x0102_0304);
        assert_eq!((level, name), (0, 31), "IPPROTO_IP, IP_UNICAST_IF");
        assert_eq!(value.to_ne_bytes(), [1, 2, 3, 4], "network order");
        let (level, name, value) = unicast_if(true, 0x0102_0304);
        assert_eq!((level, name), (41, 31), "IPPROTO_IPV6, IPV6_UNICAST_IF");
        assert_eq!(value, 0x0102_0304, "host order");
    }

    /// The local constants are Winsock's own.
    #[cfg(windows)]
    #[test]
    fn unicast_if_constants_are_winsocks() {
        use windows_sys::Win32::Networking::WinSock as ws;
        let (level, name, _) = unicast_if(false, 1);
        assert_eq!((level, name), (ws::IPPROTO_IP, ws::IP_UNICAST_IF));
        let (level, name, _) = unicast_if(true, 1);
        assert_eq!((level, name), (ws::IPPROTO_IPV6, ws::IPV6_UNICAST_IF));
    }

    /// An IPv4-mapped address is a refused pin; IPv4 and ordinary IPv6
    /// addresses, the unspecified ones included, aren't.
    #[test]
    fn a_mapped_address_is_a_refused_pin() {
        let e = Pinned::wrap(no_mapped("::ffff:10.64.0.2".parse().unwrap()).unwrap_err());
        assert!(is_unicast_if(&e) && is_refused(&e) && !is_gone(&e), "{e}");
        for ok in ["10.64.0.2", "0.0.0.0", "::", "2001:db8::2", "::1"] {
            assert!(no_mapped(ok.parse().unwrap()).is_ok(), "{ok}");
        }
    }

    /// A link with no index, or index 0 (Windows' "unset"), can't be
    /// pinned: a refused pin, never a socket left on any route.
    #[test]
    fn a_missing_index_is_a_refused_pin() {
        for index in [None, Some(0)] {
            let e = unicast_index(&Link {
                index,
                addrs: vec!["127.0.0.1".parse().unwrap()],
            })
            .map_err(Pinned::wrap)
            .unwrap_err();
            assert!(is_unicast_if(&e) && is_refused(&e), "{e}");
            assert!(!is_gone(&e) && !is_no_family(&e) && !is_while_down(&e));
        }
        assert_eq!(unicast_index(&link(7)).unwrap(), 7);
        // Windows' own refusal of the address (WSAEADDRNOTAVAIL) still
        // trips the guard there, as every such error does; others don't.
        let gone = Pinned::wrap(unicast_if_failed(io::Error::from(
            io::ErrorKind::AddrNotAvailable,
        )));
        assert!(is_unicast_if(&gone) && is_refused(&gone));
        assert_eq!(is_gone(&gone), cfg!(windows));
        let invalid = Pinned::wrap(unicast_if_failed(io::Error::from(
            io::ErrorKind::InvalidInput,
        )));
        assert!(is_refused(&invalid) && !is_gone(&invalid));
    }

    /// The index pinned is the one every kept address's entry shares;
    /// entries that disagree, or lack one, give none (every pin refused).
    #[test]
    fn the_windows_index_is_the_one_both_families_share() {
        let v4: IpAddr = "10.64.0.2".parse().unwrap();
        let v6: IpAddr = "2001:db8::2".parse().unwrap();
        let other: IpAddr = "fe80::1".parse().unwrap();
        let mine = [(other, Some(9)), (v4, Some(12)), (v6, Some(12))];
        assert_eq!(windows_index(&mine, &[v4, v6]), Some(12));
        assert_eq!(windows_index(&mine, &[v4]), Some(12));
        assert_eq!(
            windows_index(&[(v4, Some(12)), (v6, Some(13))], &[v4, v6]),
            None
        );
        assert_eq!(
            windows_index(&[(v4, None), (v6, Some(12))], &[v4, v6]),
            None
        );
        assert_eq!(
            windows_index(&[(v4, Some(12)), (v6, None)], &[v4, v6]),
            None
        );
        assert_eq!(windows_index(&mine, &[]), None);
    }

    /// Windows: loopback's own address and index for one family, as the
    /// system lists them.
    #[cfg(windows)]
    fn windows_loopback(v6: bool) -> Option<Link> {
        let lo = if_addrs::get_if_addrs()
            .unwrap()
            .into_iter()
            .find(|i| i.is_loopback() && i.ip().is_ipv6() == v6)?;
        Some(Link {
            index: Some(lo.index.expect("loopback has an index")),
            addrs: vec![lo.ip()],
        })
    }

    /// Windows: a pin to loopback's index sets the option (setsockopt
    /// succeeds for each family), binds loopback's own address, and the
    /// socket still reaches a loopback server.
    #[cfg(windows)]
    #[test]
    fn windows_pins_each_family_to_the_interface_index() {
        use std::net::UdpSocket;
        for v6 in [false, true] {
            let lo = windows_loopback(v6).expect("Windows lists loopback for both families");
            let (ip, index) = (lo.addrs[0], lo.index.unwrap());
            let guard = Guard::with_probe(Interface::parse("Loopback").unwrap(), move |_| {
                Ok(lo.clone())
            });
            let server = UdpSocket::bind(SocketAddr::new(ip, 0)).unwrap();
            server
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let domain = if v6 {
                socket2::Domain::IPV6
            } else {
                socket2::Domain::IPV4
            };
            let socket = Socket::new(domain, socket2::Type::DGRAM, None).unwrap();
            let any: SocketAddr = if v6 { "[::]:0" } else { "0.0.0.0:0" }.parse().unwrap();
            let bind = guard.pin(&socket, any).unwrap();
            assert_eq!(bind.ip(), ip, "binds the interface's own address");
            socket.bind(&bind.into()).unwrap();
            let socket: UdpSocket = socket.into();
            socket
                .send_to(b"pinned", server.local_addr().unwrap())
                .unwrap();
            let mut buf = [0; 16];
            let (n, from) = server.recv_from(&mut buf).expect("within 10 s");
            assert_eq!(&buf[..n], b"pinned");
            assert_eq!(from.ip(), ip);
            println!("unicast_if set for v6={v6}: index {index}");
        }
    }

    /// Windows: a TCP socket, as peer-wire dials, pinned to loopback's
    /// index: the option is set on a stream socket too, and the pinned
    /// socket connects to a loopback server within 10 s.
    #[cfg(windows)]
    #[test]
    fn windows_pins_a_tcp_dial_to_the_interface_index() {
        use std::net::TcpListener;
        for v6 in [false, true] {
            let lo = windows_loopback(v6).expect("Windows lists loopback for both families");
            let (ip, index) = (lo.addrs[0], lo.index.unwrap());
            let guard = Guard::with_probe(Interface::parse("Loopback").unwrap(), move |_| {
                Ok(lo.clone())
            });
            let server = TcpListener::bind(SocketAddr::new(ip, 0)).unwrap();
            let domain = if v6 {
                socket2::Domain::IPV6
            } else {
                socket2::Domain::IPV4
            };
            let socket = Socket::new(domain, socket2::Type::STREAM, None).unwrap();
            let any: SocketAddr = if v6 { "[::]:0" } else { "0.0.0.0:0" }.parse().unwrap();
            let bind = guard.pin(&socket, any).unwrap();
            assert_eq!(bind.ip(), ip, "binds the interface's own address");
            socket.bind(&bind.into()).unwrap();
            socket
                .connect_timeout(
                    &server.local_addr().unwrap().into(),
                    Duration::from_secs(10),
                )
                .expect("a pinned dial reaches loopback within 10 s");
            let (_, from) = server.accept().unwrap();
            assert_eq!(from.ip(), ip);
            println!("unicast_if set on a TCP dial for v6={v6}: index {index}");
        }
    }

    /// Windows: the option's family is the address's, as every caller makes
    /// its socket from that address. A caller that mixed them still gets no
    /// usable socket: an IPv4 socket given an IPv6 address either has its
    /// pin refused or can't bind what the pin returns, before any packet.
    /// (Winsock answers `IPV6_V6ONLY` on an IPv4 socket too, so the socket
    /// can't be asked its family without `unsafe`.)
    #[cfg(windows)]
    #[test]
    fn windows_a_socket_of_the_other_family_gets_no_usable_pin() {
        let lo = windows_loopback(true).expect("Windows lists loopback for both families");
        let guard = Guard::with_probe(Interface::parse("Loopback").unwrap(), move |_| {
            Ok(lo.clone())
        });
        let v4 = Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None).unwrap();
        match guard.pin(&v4, "[::]:0".parse().unwrap()) {
            Err(e) => {
                println!("unicast_if refused a mixed pin: {e}");
                assert!(is_refused(&e), "{e}");
            }
            Ok(bind) => {
                let e = v4
                    .bind(&bind.into())
                    .expect_err("an IPv6 address on an IPv4 socket");
                println!("unicast_if mixed pin: bind refused: {e}");
            }
        }
        assert!(v4.local_addr().is_err(), "nothing bound");
    }

    /// Windows: an index no interface has is refused by the stack itself
    /// (so the call reached it), and the pin fails closed. The socket is
    /// left unbound; what guarantees nothing is sent is that every caller
    /// drops a socket whose pin failed, before bind or connect.
    #[cfg(windows)]
    #[test]
    fn windows_refuses_a_pin_to_an_index_no_interface_has() {
        for v6 in [false, true] {
            let mut lo = windows_loopback(v6).expect("Windows lists loopback for both families");
            lo.index = Some(0x00FF_FFFF);
            let guard = Guard::with_probe(Interface::parse("Loopback").unwrap(), move |_| {
                Ok(lo.clone())
            });
            assert!(guard.state().is_up(), "the probe says up");
            let domain = if v6 {
                socket2::Domain::IPV6
            } else {
                socket2::Domain::IPV4
            };
            let socket = Socket::new(domain, socket2::Type::DGRAM, None).unwrap();
            let any: SocketAddr = if v6 { "[::]:0" } else { "0.0.0.0:0" }.parse().unwrap();
            let e = guard.pin(&socket, any).unwrap_err();
            let os = pin_failure(&e).expect("a pin's failure");
            println!("unicast_if refused for v6={v6}: {os}");
            assert!(is_unicast_if(&e) && is_refused(&e), "{e}");
            assert!(socket.local_addr().is_err(), "nothing bound");
        }
    }

    /// Windows: a link without an index is refused before any option is
    /// set, through the guard as the crawl's sockets are. As above, the
    /// callers drop the socket, so nothing is sent from it.
    #[cfg(windows)]
    #[test]
    fn windows_refuses_a_pin_without_an_index() {
        let guard = Guard::with_probe(Interface::parse("Loopback").unwrap(), |_| {
            Ok(Link {
                index: None,
                addrs: vec!["127.0.0.1".parse().unwrap()],
            })
        });
        let socket = Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None).unwrap();
        let e = guard
            .pin(&socket, "0.0.0.0:0".parse().unwrap())
            .unwrap_err();
        assert!(is_unicast_if(&e) && is_refused(&e) && !is_gone(&e), "{e}");
        assert!(socket.local_addr().is_err(), "nothing bound");
    }
}
