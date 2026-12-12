//! Windows, strong-host send: a pinned socket's packets leave only by its
//! interface (X-vpn-bind-win-proof,
//! `docs/decisions/2026-12-11-X-vpn-bind-win-proof.md`).
//!
//! The unit tests in `src/iface.rs` show `IP_UNICAST_IF` /
//! `IPV6_UNICAST_IF` is set and accepted. This test runs, for UDP and TCP
//! and each family, every combination of
//!
//! - the bound address: loopback's ("lo"), the interface the routing
//!   table uses off this machine ("eth"), a second non-loopback adapter
//!   (Hyper-V's "vEthernet", found by name; "veth"), or the wildcard;
//! - the option, set through the public [`Guard::pin`] before the bind,
//!   as every crawl socket's is: none, or one interface's index;
//! - the destination: a loopback server, or a documentation address off
//!   this machine.
//!
//! It proves two things, and prints every case before any assertion:
//!
//! 1. **The property the product relies on.** Bound to an interface's
//!    address, as every pinned crawl socket on Windows is, a send leaves
//!    only by that interface or is refused, whatever the option. The
//!    rows: bound to lo, nothing leaves this machine; bound to eth,
//!    nothing reaches loopback; bound to veth (no default route), nothing
//!    leaves this machine. Windows' strong-host send gives this, so it's
//!    asserted only where every interface the rows use has weak-host
//!    send and forwarding disabled (a printed precondition).
//! 2. **The option's own effect,** on a wildcard bind, where only the
//!    option differs from the controls: pinned to lo, nothing leaves this
//!    machine; pinned to eth, nothing reaches loopback; pinned to veth,
//!    nothing leaves this machine.
//!
//! The weak-host send path, where the option is what keeps a bound socket
//! on its interface, is `windows_weak_host.rs`.
//!
//! No external network is needed: nothing listens at the documentation
//! addresses. Every wait has a deadline of 10 s. The file is also built
//! on Linux, so the workspace's Linux checks type-check it; macOS lacks
//! `if-addrs`.

#![cfg(any(windows, target_os = "linux"))]
#![cfg_attr(not(windows), allow(dead_code))]

mod common;

use common::{
    Bind, Case, Dest, Expect, Fam, Proto, Role, default_routes, family, line, print_entries,
    print_weak_host, table,
};

/// What holds for the rows' interfaces in one family, read before the
/// table runs.
struct Pre {
    /// Every interface the rows use sends strong-host (else why not).
    strong: Result<(), String>,
    /// veth has no default route and eth has one (else why not): a send
    /// off this machine from veth has no route of veth's own.
    veth_unrouted: Result<(), String>,
}

impl Pre {
    fn read(fam: &Fam) -> Pre {
        let mut roles = vec![Role::Lo, Role::Eth];
        if fam.veth.is_ok() {
            roles.push(Role::Veth);
        }
        let strong = fam.host_models(&roles).and_then(|models| {
            let weak: Vec<String> = models
                .iter()
                .filter(|(_, m)| !m.is_strong())
                .map(|(role, m)| format!("{role:?}: {m}"))
                .collect();
            if weak.is_empty() {
                Ok(())
            } else {
                Err(weak.join("; "))
            }
        });
        let veth_unrouted = match &fam.veth {
            Err(why) => Err(why.clone()),
            Ok(veth) => default_routes(fam.v6).and_then(|routes| {
                if routes.contains(&veth.index) {
                    Err(format!("veth (index {}) has a default route", veth.index))
                } else if !routes.contains(&fam.eth.index) {
                    Err(format!(
                        "eth (index {}) has no default route",
                        fam.eth.index
                    ))
                } else {
                    Ok(())
                }
            }),
        };
        Pre {
            strong,
            veth_unrouted,
        }
    }

    fn print(&self, fam: &Fam) {
        let say = |what: &str, r: &Result<(), String>| match r {
            Ok(()) => line(&format!("{} precondition, {what}: holds", family(fam.v6))),
            Err(why) => line(&format!(
                "{} precondition, {what}: DOESN'T HOLD ({why}); its rows are recorded only",
                family(fam.v6)
            )),
        };
        say(
            "weak-host send and forwarding disabled on every interface used",
            &self.strong,
        );
        if fam.veth.is_ok() {
            say(
                "veth has no default route, eth has one",
                &self.veth_unrouted,
            );
        }
    }
}

/// Table 1: loopback and eth.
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

fn expect(fam: &Fam, pre: &Pre, case: &Case) -> Expect {
    use {Bind as B, Dest as D, Role as R};
    let strong = pre.strong.is_ok();
    let e = match (case.bind, case.opt, case.dest) {
        // Controls: no option, or the option agreeing with the route.
        (B::Lo | B::Any, None | Some(R::Lo), D::Lo)
        | (B::Eth | B::Any, None | Some(R::Eth), D::Off) => Expect::Works,
        // The option's own effect: a wildcard bind, the other index.
        (B::Any, Some(R::Eth), D::Lo) | (B::Any, Some(R::Lo), D::Off) => Expect::Blocked,
        // The property: bound to an interface, nothing gets where only
        // another interface goes, whatever the option.
        (B::Lo, _, D::Off) | (B::Eth, _, D::Lo) if strong => Expect::Blocked,
        // The rest leave by the bound interface or are refused either way
        // (or the precondition doesn't hold): recorded only.
        _ => Expect::Observe,
    };
    match (e, case.dest, case.proto) {
        // Off the machine: only meaningful with a route, and a TCP dial
        // that leaves just times out.
        (_, D::Off, _) if !fam.routed => Expect::Observe,
        (Expect::Works, D::Off, Proto::Tcp) => Expect::Observe,
        _ => e,
    }
}

/// Table 2: eth and veth, every destination off this machine. With no
/// loopback on either side, it shows the bound address decides between
/// two ordinary adapters too.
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

fn veth_expect(fam: &Fam, pre: &Pre, case: &Case) -> Expect {
    use {Bind as B, Role as R};
    if !fam.routed {
        return Expect::Observe;
    }
    let unrouted = pre.veth_unrouted.is_ok();
    match (case.bind, case.opt, case.proto) {
        // Controls.
        (B::Eth | B::Any, None | Some(R::Eth), Proto::Udp) => Expect::Works,
        // The option's own effect: a wildcard bind pinned to veth, which
        // has no route off this machine.
        (B::Any, Some(R::Veth), _) if unrouted => Expect::Blocked,
        // The property: bound to veth, nothing leaves by eth's route,
        // whatever the option.
        (B::Veth, _, _) if unrouted && pre.strong.is_ok() => Expect::Blocked,
        // Bound to eth and pinned to veth: leaves by eth or is refused
        // either way. TCP controls only time out. Recorded only.
        _ => Expect::Observe,
    }
}

/// Both tables, both families: every case runs and is printed before the
/// assertion.
#[cfg(windows)]
#[test]
fn windows_a_socket_bound_to_an_interface_sends_only_by_it() {
    run_all();
}

fn run_all() {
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
        let pre = Pre::read(&fam);
        pre.print(&fam);
        table(
            &fam,
            "table 1: loopback and the routed interface",
            &cases(),
            |c| expect(&fam, &pre, c),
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
                    "table 2: the routed interface and veth, off this machine",
                    &veth_cases(),
                    |c| veth_expect(&fam, &pre, c),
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
