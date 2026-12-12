//! Windows, weak-host send: the option keeps a bound socket on its
//! interface (X-vpn-bind-win-proof,
//! `docs/decisions/2026-12-11-X-vpn-bind-win-proof.md`).
//!
//! Under Windows' default strong-host send, a socket's bound address
//! already decides where it can send (`windows_unicast_if.rs`). With
//! weak-host send or forwarding on, it doesn't: a socket bound to one
//! interface's address may leave by another interface's route. That is
//! the path `IP_UNICAST_IF` / `IPV6_UNICAST_IF` closes (X-vpn-bind-win).
//!
//! This test turns those settings on for the two non-loopback adapters,
//! the routed one ("eth") and a "vEthernet" adapter with no default route
//! ("veth"), and measures, for UDP and TCP, a send to a documentation
//! address off this machine from a socket bound to veth's address:
//!
//! - **no option (the control):** expected to leave by eth's route (a UDP
//!   send accepted; a TCP dial unanswered, not refused). If it doesn't,
//!   the pass shows nothing about the option, and says so;
//! - **pinned to veth through [`Guard::pin`], then bound, as every crawl
//!   socket is (the claim):** refused by the stack, so it never leaves by
//!   eth;
//! - pinned to eth: recorded only.
//!
//! Three passes: the settings as found, weak-host send on, and forwarding
//! on. It changes system settings, so it runs only on a GitHub-hosted
//! runner (ephemeral), in an elevated process, and skips with a printed
//! reason anywhere else. The settings are restored, and the restore read
//! back, before the test ends, also on a panic. The test is alone in its
//! own test binary, so no other test in the binary runs while they're
//! changed. Every wait has a deadline of 10 s; no external network is
//! needed.

#![cfg(any(windows, target_os = "linux"))]
#![cfg_attr(not(windows), allow(dead_code))]

mod common;

use common::{
    Bind, Case, Dest, Expect, Fam, HostModel, Outcome, Proto, Role, default_routes, family, line,
    poll_route, powershell, print_entries, print_weak_host, set_host_model, table,
};

/// Why this process may not change system settings, if it may not.
fn may_change_settings() -> Result<(), String> {
    let var = |name: &str| std::env::var(name).unwrap_or_default();
    if var("GITHUB_ACTIONS") != "true" {
        return Err("not on GitHub Actions (GITHUB_ACTIONS isn't \"true\")".to_owned());
    }
    if var("RUNNER_ENVIRONMENT") != "github-hosted" {
        return Err(
            "not a GitHub-hosted runner (RUNNER_ENVIRONMENT isn't \"github-hosted\")".to_owned(),
        );
    }
    let elevated = powershell(
        "([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent())\
            .IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)",
    )
    .map_err(|why| format!("the elevation check failed: {why}"))?;
    if elevated.trim() != "True" {
        return Err(format!(
            "the process isn't elevated ({:?})",
            elevated.trim()
        ));
    }
    Ok(())
}

/// Changed host-model settings, restored on [`Changed::restore`] or, if
/// that never ran, on drop.
struct Changed {
    v6: bool,
    /// Each changed interface's index, alias role and original settings.
    saved: Vec<(u32, Role, HostModel)>,
    restored: bool,
}

impl Changed {
    fn read(fam: &Fam, roles: &[Role]) -> Result<Changed, String> {
        let saved = fam
            .host_models(roles)?
            .into_iter()
            .map(|(role, m)| (fam.entry(role).index, role, m))
            .collect();
        Ok(Changed {
            v6: fam.v6,
            saved,
            restored: false,
        })
    }

    /// Sets each interface's weak-host send and forwarding to `send` and
    /// `fwd` (`None`: as found), and waits until they read back.
    fn set(&mut self, send: Option<&'static str>, fwd: Option<&'static str>) -> Result<(), String> {
        self.restored = false;
        for (index, _, was) in &self.saved {
            let to = HostModel {
                weak_host_send: send.unwrap_or(was.weak_host_send),
                forwarding: fwd.unwrap_or(was.forwarding),
            };
            set_host_model(*index, self.v6, &to)?;
        }
        Ok(())
    }

    /// Puts every original setting back and reads each back. Tries every
    /// interface even when one fails.
    fn restore(&mut self) -> Result<(), String> {
        let errors: Vec<String> = self
            .saved
            .iter()
            .filter_map(|(index, _, was)| set_host_model(*index, self.v6, was).err())
            .collect();
        if errors.is_empty() {
            self.restored = true;
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }
}

impl Drop for Changed {
    fn drop(&mut self) {
        if !self.restored {
            match self.restore() {
                Ok(()) => line("settings restored and read back after an early exit"),
                Err(why) => line(&format!("RESTORE FAILED after an early exit: {why}")),
            }
        }
    }
}

fn cases() -> Vec<Case> {
    let mut all = Vec::new();
    for proto in [Proto::Udp, Proto::Tcp] {
        for opt in [None, Some(Role::Veth), Some(Role::Eth)] {
            all.push(Case {
                proto,
                bind: Bind::Veth,
                opt,
                dest: Dest::Off,
            });
        }
    }
    all
}

/// The claim: bound to veth and pinned to veth, nothing leaves this
/// machine. The rest is recorded, and the control read after the table.
fn expect(case: &Case) -> Expect {
    match case.opt {
        Some(Role::Veth) => Expect::Blocked,
        _ => Expect::Observe,
    }
}

/// One pass's result for one protocol: whether the control left by eth's
/// route, and whether the claim held.
struct Row {
    pass: &'static str,
    proto: Proto,
    control_left: bool,
}

/// Runs one pass's table and returns its rows.
fn pass(fam: &Fam, title: &'static str, failed: &mut Vec<String>) -> Vec<Row> {
    let all = cases();
    let outcomes: Vec<Outcome> = table(fam, title, &all, expect, failed);
    all.iter()
        .zip(&outcomes)
        .filter(|(c, _)| c.opt.is_none())
        .map(|(c, o)| Row {
            pass: title,
            proto: c.proto,
            control_left: o.left(),
        })
        .collect()
}

/// Polls, within 10 s, a route lookup off this machine for a socket
/// bound to veth with no option until `want` says yes (a setting has
/// taken effect), and prints what it saw under `what`.
fn route_check(fam: &Fam, what: &str, want: impl Fn(&Outcome) -> bool) {
    let control = Case {
        proto: Proto::Udp,
        bind: Bind::Veth,
        opt: None,
        dest: Dest::Off,
    };
    let seen = poll_route(fam, &control, want);
    line(&format!(
        "{} {what}: veth, no option, a route off this machine: {seen}",
        family(fam.v6)
    ));
}

#[cfg(windows)]
#[test]
fn windows_weak_host_send_a_pinned_socket_stays_on_its_interface() {
    run_all();
}

fn run_all() {
    if let Err(why) = may_change_settings() {
        line(&format!("SKIP every weak-host pass: {why}"));
        return;
    }
    print_weak_host();
    print_entries();
    let mut failed = Vec::new();
    let mut rows = Vec::new();
    for v6 in [false, true] {
        let fam = match Fam::find(v6) {
            Ok(fam) => fam,
            Err(why) => {
                line(&format!("SKIP {}: {why}", family(v6)));
                continue;
            }
        };
        let veth = match &fam.veth {
            Ok(veth) => veth,
            Err(why) => {
                line(&format!("SKIP {}: {why}", family(v6)));
                continue;
            }
        };
        if !fam.routed {
            line(&format!("SKIP {}: no route off this machine", family(v6)));
            continue;
        }
        match default_routes(v6) {
            Ok(routes) if routes.contains(&veth.index) => {
                line(&format!(
                    "SKIP {}: veth (index {}) has a default route of its own",
                    family(v6),
                    veth.index
                ));
                continue;
            }
            Ok(_) => {}
            Err(why) => {
                line(&format!("SKIP {}: the default routes: {why}", family(v6)));
                continue;
            }
        }
        line(&format!(
            "{}: eth is {:?}, index {}; veth is {:?}, index {}",
            family(v6),
            fam.eth.name,
            fam.eth.index,
            veth.name,
            veth.index
        ));
        let mut changed = match Changed::read(&fam, &[Role::Eth, Role::Veth]) {
            Ok(changed) => changed,
            Err(why) => {
                failed.push(format!("{}: reading the settings: {why}", family(v6)));
                continue;
            }
        };
        for (index, role, was) in &changed.saved {
            line(&format!(
                "{}: {role:?} (index {index}) as found: {was}",
                family(v6)
            ));
        }
        rows.extend(pass(&fam, "pass 1: as found", &mut failed));
        let passes: [(&'static str, Option<&'static str>, Option<&'static str>); 2] = [
            ("pass 2: weak-host send on", Some("Enabled"), None),
            ("pass 3: forwarding on", None, Some("Enabled")),
        ];
        for (title, send, fwd) in passes {
            if let Err(why) = changed.set(send, fwd) {
                failed.push(format!(
                    "{} {title}: changing the settings: {why}",
                    family(v6)
                ));
                break;
            }
            line(&format!("{} {title}: set and read back", family(v6)));
            route_check(&fam, title, |o| matches!(o, Outcome::Accepted(_)));
            rows.extend(pass(&fam, title, &mut failed));
            // Back to as found before the next pass, so each pass changes
            // one setting.
            if let Err(why) = changed.restore() {
                failed.push(format!("{} {title}: restoring: {why}", family(v6)));
                break;
            }
        }
        match changed.restore() {
            Ok(()) => {
                line(&format!(
                    "{}: every setting restored and read back as found",
                    family(v6)
                ));
                route_check(&fam, "after the restore", |o| !o.left());
            }
            Err(why) => failed.push(format!("{}: restoring: {why}", family(v6))),
        }
    }
    line("Summary (the claim holds in every pass unless a row above says FAIL):");
    let mut proven = 0;
    for row in &rows {
        let proto = match row.proto {
            Proto::Udp => "UDP",
            Proto::Tcp => "TCP",
        };
        let what = if row.control_left {
            proven += usize::from(row.pass != "pass 1: as found");
            "the control left by eth's route, so the pinned row tests the option"
        } else {
            "the control didn't leave, so this pass shows nothing about the option"
        };
        line(&format!("  {} {proto}: {what}", row.pass));
    }
    if proven == 0 {
        line("UNPROVEN: no weak-host pass had a control that left by eth's route");
    }
    assert!(
        failed.is_empty(),
        "{} problem(s):\n{}",
        failed.len(),
        failed.join("\n")
    );
}
