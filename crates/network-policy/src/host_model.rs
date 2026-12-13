//! Windows' host model, as a crawl pinned to an interface needs it
//! (X-vpn-weak-host-check, `docs/decisions/2026-12-12-X-vpn-weak-host-check.md`).
//!
//! Under Windows' default strong-host send, a socket bound to the crawl
//! interface's address sends only by that interface. With weak-host send
//! or forwarding enabled on an interface, a socket bound to the VPN
//! adapter's address and pinned with `IP_UNICAST_IF` can still leave the
//! machine by the default route. So on Windows the guard's check counts
//! either setting, on any connected interface of a family the crawl uses,
//! as the interface being unusable ([`checked`]): the crawl pauses as for
//! any VPN down, and the guard's next check after the setting is off
//! brings it back.
//!
//! The settings come from Windows' IP interface table ([`read`], the
//! crate's second `unsafe` block, owner's decision of 2026-12-12). Failing
//! to read them is down too ([`HostModel::Unreadable`]). Linux and other
//! platforms don't call this.

use std::io;

use crate::iface::{Down, Link};

/// One interface of Windows' IP interface table, as the check reads it:
/// one row per interface and family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IpInterface {
    /// The row's family: IPv6, or IPv4.
    pub v6: bool,
    /// Connected to a network (`Connected`). A disconnected interface
    /// carries no packets, so its settings don't count.
    pub connected: bool,
    /// Weak-host send (`WeakHostSend`).
    pub weak_host_send: bool,
    /// Forwarding (`ForwardingEnabled`).
    pub forwarding: bool,
}

/// Why the host model makes the crawl interface unusable.
/// [`code`](Self::code) is a fixed reason for the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostModel {
    /// A connected interface of a family the crawl uses has weak-host
    /// send enabled.
    WeakHostSend,
    /// A connected interface of a family the crawl uses has forwarding
    /// enabled.
    Forwarding,
    /// The settings couldn't be read.
    Unreadable,
}

impl HostModel {
    pub const fn code(self) -> &'static str {
        match self {
            HostModel::WeakHostSend => "weak_host_send",
            HostModel::Forwarding => "forwarding",
            HostModel::Unreadable => "host_model_unreadable",
        }
    }
}

/// Whether Windows' host model lets a socket pinned to `link` leave by
/// another interface: any connected interface of a family `link` has an
/// address of, with weak-host send or forwarding enabled. Weak-host send
/// is named first when both are on, in any families. A table that couldn't be read
/// ([`HostModel::Unreadable`]) or has no row of a family the link uses
/// fails closed too: the loopback interface always has one.
pub fn judge(link: &Link, rows: &io::Result<Vec<IpInterface>>) -> Result<(), HostModel> {
    let Ok(rows) = rows else {
        return Err(HostModel::Unreadable);
    };
    let used = |v6: bool| link.addrs.iter().any(|a| a.is_ipv6() == v6);
    if [false, true]
        .into_iter()
        .any(|v6| used(v6) && !rows.iter().any(|r| r.v6 == v6))
    {
        return Err(HostModel::Unreadable);
    }
    let on = || rows.iter().filter(|r| r.connected && used(r.v6));
    if on().any(|r| r.weak_host_send) {
        return Err(HostModel::WeakHostSend);
    }
    if on().any(|r| r.forwarding) {
        return Err(HostModel::Forwarding);
    }
    Ok(())
}

/// `link`, if the host model ([`judge`]) over what `read` gives allows it;
/// otherwise its down reason ([`Down::HostModel`]). The guard's Windows
/// check calls it with [`read`] on every poll, so turning the setting off
/// brings the crawl back without a restart.
pub fn checked(
    link: Link,
    read: impl FnOnce() -> io::Result<Vec<IpInterface>>,
) -> Result<Link, Down> {
    judge(&link, &read()).map_err(Down::HostModel)?;
    Ok(link)
}

/// The table as the guard's Windows check reads it: [`read`], or in this
/// crate's tests the rows a test set on its own thread ([`tests::FAKE`]),
/// so a test can show the check reads it.
#[cfg(windows)]
pub(crate) fn read_for_check() -> io::Result<Vec<IpInterface>> {
    #[cfg(test)]
    if let Some(rows) = tests::FAKE.with(|f| f.borrow().clone()) {
        return Ok(rows);
    }
    read()
}

/// Every row of Windows' IP interface table, both families
/// (`GetIpInterfaceTable`, `AF_UNSPEC`). The table Windows allocates is
/// freed before this returns, on every path.
#[cfg(windows)]
pub fn read() -> io::Result<Vec<IpInterface>> {
    use windows_sys::Win32::Foundation::NO_ERROR;
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        FreeMibTable, GetIpInterfaceTable, MIB_IPINTERFACE_ROW, MIB_IPINTERFACE_TABLE,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC};
    let mut table: *mut MIB_IPINTERFACE_TABLE = std::ptr::null_mut();
    // SAFETY: `GetIpInterfaceTable` writes only `table`, a local pointer
    // that starts null. On success it points at a table Windows allocated:
    // `NumEntries` then the rows, laid out as `MIB_IPINTERFACE_TABLE`
    // (repr(C)), so each of the `NumEntries` rows from `Table`'s first is
    // in that allocation. Fields are read through raw pointers, never a
    // reference, and each `BOOLEAN` field as the byte it is, so a value
    // other than 0 or 1 can't make an invalid `bool`. Nothing between the
    // call and `FreeMibTable` returns or panics: `reserve_exact` asks for
    // fewer bytes than the table itself holds. The table is freed once,
    // whenever the pointer isn't null, and never read after.
    #[allow(unsafe_code)]
    let (rc, rows) = unsafe {
        let rc = GetIpInterfaceTable(AF_UNSPEC, &raw mut table);
        let mut rows = Vec::new();
        if rc == NO_ERROR && !table.is_null() {
            let n = (&raw const (*table).NumEntries).read() as usize;
            let first = (&raw const (*table).Table).cast::<MIB_IPINTERFACE_ROW>();
            rows.reserve_exact(n);
            for i in 0..n {
                let row = first.add(i);
                let family = (&raw const (*row).Family).read();
                let flag = |field: *const bool| field.cast::<u8>().read() != 0;
                if family == AF_INET || family == AF_INET6 {
                    rows.push(IpInterface {
                        v6: family == AF_INET6,
                        connected: flag(&raw const (*row).Connected),
                        weak_host_send: flag(&raw const (*row).WeakHostSend),
                        forwarding: flag(&raw const (*row).ForwardingEnabled),
                    });
                }
            }
        }
        if !table.is_null() {
            FreeMibTable(table.cast_const().cast());
        }
        (rc, rows)
    };
    if rc != NO_ERROR {
        return Err(io::Error::from_raw_os_error(rc as i32));
    }
    if table.is_null() {
        return Err(io::Error::other("Windows returned no IP interface table"));
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iface::{Guard, Interface, State};
    use std::sync::{Arc, Mutex};

    thread_local! {
        /// Rows the guard's Windows check reads on this thread instead of
        /// Windows' table ([`read_for_check`]); `None` reads the real one.
        pub(super) static FAKE: std::cell::RefCell<Option<Vec<IpInterface>>> =
            const { std::cell::RefCell::new(None) };
    }

    fn v4_link() -> Link {
        Link {
            index: Some(7),
            addrs: vec!["10.64.0.2".parse().unwrap()],
        }
    }

    fn dual_link() -> Link {
        Link {
            index: Some(7),
            addrs: vec!["10.64.0.2".parse().unwrap(), "2001:db8::2".parse().unwrap()],
        }
    }

    /// A strong-host table: loopback and two adapters, each family,
    /// connected, every setting off.
    fn strong() -> Vec<IpInterface> {
        let mut rows = Vec::new();
        for v6 in [false, true] {
            for _ in 0..3 {
                rows.push(IpInterface {
                    v6,
                    connected: true,
                    ..IpInterface::default()
                });
            }
        }
        rows
    }

    #[test]
    fn host_model_codes_are_stable() {
        let codes = [
            HostModel::WeakHostSend,
            HostModel::Forwarding,
            HostModel::Unreadable,
        ]
        .map(HostModel::code);
        assert_eq!(
            codes,
            ["weak_host_send", "forwarding", "host_model_unreadable"]
        );
    }

    #[test]
    fn strong_host_with_forwarding_off_is_up() {
        assert_eq!(judge(&v4_link(), &Ok(strong())), Ok(()));
        assert_eq!(judge(&dual_link(), &Ok(strong())), Ok(()));
        assert_eq!(checked(v4_link(), || Ok(strong())), Ok(v4_link()));
    }

    #[test]
    fn weak_host_send_on_any_connected_interface_is_down() {
        for i in 0..3 {
            let mut rows = strong();
            rows[i].weak_host_send = true;
            assert_eq!(
                judge(&v4_link(), &Ok(rows.clone())),
                Err(HostModel::WeakHostSend),
                "IPv4 row {i}"
            );
            assert_eq!(
                checked(v4_link(), || Ok(rows)),
                Err(Down::HostModel(HostModel::WeakHostSend))
            );
        }
    }

    #[test]
    fn forwarding_on_any_connected_interface_is_down() {
        for i in 0..3 {
            let mut rows = strong();
            rows[i].forwarding = true;
            assert_eq!(
                judge(&v4_link(), &Ok(rows.clone())),
                Err(HostModel::Forwarding),
                "IPv4 row {i}"
            );
            assert_eq!(
                checked(v4_link(), || Ok(rows)),
                Err(Down::HostModel(HostModel::Forwarding))
            );
        }
    }

    #[test]
    fn weak_host_send_is_named_first_when_both_are_on() {
        let mut rows = strong();
        rows[0].forwarding = true;
        rows[1].weak_host_send = true;
        assert_eq!(judge(&v4_link(), &Ok(rows)), Err(HostModel::WeakHostSend));
    }

    #[test]
    fn a_settings_read_error_is_down() {
        let e = || Err(io::Error::from(io::ErrorKind::PermissionDenied));
        assert_eq!(judge(&v4_link(), &e()), Err(HostModel::Unreadable));
        assert_eq!(
            checked(v4_link(), e),
            Err(Down::HostModel(HostModel::Unreadable))
        );
    }

    #[test]
    fn a_table_without_a_family_the_crawl_uses_is_down() {
        assert_eq!(
            judge(&v4_link(), &Ok(Vec::new())),
            Err(HostModel::Unreadable)
        );
        let v4_only: Vec<_> = strong().into_iter().filter(|r| !r.v6).collect();
        assert_eq!(judge(&v4_link(), &Ok(v4_only.clone())), Ok(()));
        assert_eq!(
            judge(&dual_link(), &Ok(v4_only)),
            Err(HostModel::Unreadable)
        );
    }

    #[test]
    fn only_the_families_the_crawl_uses_count() {
        // An IPv6 interface forwarding: the IPv4-only crawl can't use it.
        let mut rows = strong();
        rows[4].forwarding = true;
        rows[5].weak_host_send = true;
        assert_eq!(judge(&v4_link(), &Ok(rows.clone())), Ok(()));
        // A crawl on both families can.
        assert_eq!(judge(&dual_link(), &Ok(rows)), Err(HostModel::WeakHostSend));
    }

    #[test]
    fn a_disconnected_interface_doesnt_count() {
        let mut rows = strong();
        rows[2] = IpInterface {
            v6: false,
            connected: false,
            weak_host_send: true,
            forwarding: true,
        };
        assert_eq!(judge(&v4_link(), &Ok(rows.clone())), Ok(()));
        rows[2].connected = true;
        assert_eq!(judge(&v4_link(), &Ok(rows)), Err(HostModel::WeakHostSend));
    }

    #[test]
    fn weak_host_send_is_named_first_across_families() {
        let mut rows = strong();
        rows[0].forwarding = true;
        rows[4].weak_host_send = true;
        assert_eq!(judge(&dual_link(), &Ok(rows)), Err(HostModel::WeakHostSend));
    }

    /// Through the guard, as the Windows check composes it: each setting
    /// pauses the crawl at the next poll and turning it off resumes it,
    /// under a new generation, without a restart.
    #[test]
    fn the_guard_pauses_while_a_setting_is_on_and_resumes_when_it_is_off() {
        let table: Arc<Mutex<io::Result<Vec<IpInterface>>>> = Arc::new(Mutex::new(Ok(strong())));
        let t = table.clone();
        let guard = Guard::with_probe(Interface::parse("wg0").unwrap(), move |_| {
            checked(v4_link(), || match &*t.lock().unwrap() {
                Ok(rows) => Ok(rows.clone()),
                Err(e) => Err(io::Error::new(e.kind(), e.to_string())),
            })
        });
        assert_eq!(guard.state(), State::Up { generation: 1 }, "all off: up");
        let set = |rows: io::Result<Vec<IpInterface>>| *table.lock().unwrap() = rows;

        let mut weak = strong();
        weak[1].weak_host_send = true;
        set(Ok(weak));
        assert_eq!(
            guard.poll(),
            State::Down(Down::HostModel(HostModel::WeakHostSend)),
            "weak-host send on"
        );
        set(Ok(strong()));
        assert_eq!(guard.poll(), State::Up { generation: 2 }, "off again: up");

        let mut fwd = strong();
        fwd[0].forwarding = true;
        set(Ok(fwd));
        assert_eq!(
            guard.poll(),
            State::Down(Down::HostModel(HostModel::Forwarding)),
            "forwarding on"
        );
        set(Ok(strong()));
        assert_eq!(guard.poll(), State::Up { generation: 3 }, "off again: up");

        set(Err(io::Error::from(io::ErrorKind::PermissionDenied)));
        assert_eq!(
            guard.poll(),
            State::Down(Down::HostModel(HostModel::Unreadable)),
            "read error"
        );
        set(Ok(strong()));
        assert_eq!(guard.poll(), State::Up { generation: 4 }, "readable: up");
        assert_eq!(guard.trips(), 3);
    }

    /// Windows: the interface check and a pin that looks the interface up
    /// both read the host model. An adapter the check finds usable is
    /// down while a connected interface forwards or sends weak-host, and
    /// a pin to it is refused.
    #[cfg(windows)]
    #[test]
    fn windows_check_and_pin_read_the_host_model() {
        use crate::iface::{check, is_refused, pin};
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                FAKE.with(|f| *f.borrow_mut() = None);
            }
        }
        let _reset = Reset;
        let fake = |rows: Vec<IpInterface>| FAKE.with(|f| *f.borrow_mut() = Some(rows));
        fake(strong());
        // An adapter this check finds usable with every setting off,
        // IPv4 (loopback, at least, on CI's runner).
        let (iface, link) = if_addrs::get_if_addrs()
            .expect("the adapter list")
            .into_iter()
            .filter_map(|i| Interface::parse(&i.name).ok())
            .find_map(|iface| {
                let link = check(&iface).ok()?;
                link.addrs
                    .iter()
                    .any(|a| a.is_ipv4())
                    .then_some((iface, link))
            })
            .expect("an adapter with an IPv4 address the check finds usable");
        for (what, row, why) in [
            (
                "weak-host send",
                IpInterface {
                    v6: false,
                    connected: true,
                    weak_host_send: true,
                    forwarding: false,
                },
                HostModel::WeakHostSend,
            ),
            (
                "forwarding",
                IpInterface {
                    v6: false,
                    connected: true,
                    weak_host_send: false,
                    forwarding: true,
                },
                HostModel::Forwarding,
            ),
        ] {
            let mut rows = strong();
            rows[1] = row;
            fake(rows);
            assert_eq!(check(&iface), Err(Down::HostModel(why)), "{what}: {iface}");
            let socket =
                socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, None).unwrap();
            let e = pin(&socket, &iface, "0.0.0.0:0".parse().unwrap()).unwrap_err();
            assert!(is_refused(&e), "{what}: {e}");
        }
        fake(strong());
        assert_eq!(check(&iface), Ok(link), "every setting off again");
    }

    /// Windows: the real table reads, with an IPv4 row at least (the
    /// loopback interface's).
    #[cfg(windows)]
    #[test]
    fn windows_reads_the_ip_interface_table() {
        let rows = read().expect("GetIpInterfaceTable");
        assert!(rows.iter().any(|r| !r.v6), "no IPv4 row");
    }
}
