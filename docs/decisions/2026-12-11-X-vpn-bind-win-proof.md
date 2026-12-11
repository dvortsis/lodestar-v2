# X-vpn-bind-win-proof decisions (PR pending)

Follow-up to X-vpn-bind-win (`2026-11-29-X-vpn-bind-win.md`, #1199), which queued "a behavioural test" (runner, review of #1199). The unit tests there show `IP_UNICAST_IF` / `IPV6_UNICAST_IF` is set and accepted. This slice measures what it does. It adds no `unsafe` and no product code: two integration tests in `crates/network-policy/tests/` and the helpers they share (`tests/common/mod.rs`), all through the public `Guard::pin` (owner §2.90 is unchanged).

## What the tests prove
Every crawl socket on Windows is made, pinned (`Guard::pin` sets the option) and then bound to the interface's own address, which the pin returns (`dht/src/node/mod.rs`, `peer-wire/src/fetch.rs` `pinned_dial`, `tracker-scrape/src/udp.rs`). No caller pins after a bind, so the tests have no bind-then-pin case.

The interfaces are found on the runner: loopback ("lo"), the interface the routing table uses off the machine ("eth"), and a second adapter, Hyper-V's "vEthernet", found by name ("veth"), which CI's Windows runners have with no default route. The destinations are a loopback server and a documentation address (RFC 5737 `192.0.2.1`, RFC 3849 `2001:db8::1`) that nothing answers. "Refused" means the stack refused the bind, connect or send; a UDP send it accepts, or a TCP dial that times out instead of being refused, counts as leaving.

1. **Strong-host send (Windows' default): bound to an interface's address, a send leaves only by that interface or is refused, whatever the option** (`windows_unicast_if.rs`, `windows_a_socket_bound_to_an_interface_sends_only_by_it`). For UDP and TCP, with no option, lo's index, eth's index or veth's index:
   - bound to lo, nothing leaves the machine;
   - bound to eth, nothing reaches loopback;
   - bound to veth, nothing leaves the machine (eth's default route isn't used).

   These rows are asserted only where weak-host send and forwarding are disabled on every interface they use, and, for veth, where veth has no default route and eth has one. Both preconditions are read with `Get-NetIPInterface` and `Get-NetRoute` and printed; where one doesn't hold, its rows are recorded only, with the reason.
2. **The option's own effect, on a wildcard bind** (same test). Only the option differs from the controls: pinned to lo, nothing leaves the machine; pinned to eth, nothing reaches loopback; pinned to veth, nothing leaves the machine. The controls (no option, or the index of the interface the route uses) reach loopback or have their UDP send accepted.
3. **Weak-host send and forwarding: the option keeps a socket bound to veth off eth's route** (`windows_weak_host.rs`, `windows_weak_host_send_a_pinned_socket_stays_on_its_interface`). The test turns weak-host send on for eth and veth (pass 2), then forwarding (pass 3), and in each pass sends off the machine from a socket bound to veth's address:
   - with no option (the control), the send is expected to leave by eth's route. The test prints, per pass and protocol, whether it did; a pass whose control didn't leave is printed as showing nothing about the option;
   - pinned to veth, then bound (the claim), the stack refuses it in every pass;
   - pinned to eth, recorded only.

   This is the path X-vpn-bind-win's option exists for (owner §2.90; the weak-host send path of `2026-11-28-X-vpn-bind.md`).

## How the weak-host test changes settings
- **Only where that's safe to do:** on GitHub Actions (`GITHUB_ACTIONS=true`), on a GitHub-hosted runner (`RUNNER_ENVIRONMENT=github-hosted`, an ephemeral machine), in an elevated process (checked with `WindowsPrincipal.IsInRole`). Anywhere else it prints why and skips every pass. No `unsafe` is added: the settings go through `Set-NetIPInterface` in PowerShell.
- **Short and restored:** each pass changes one setting on eth and veth for one family, waits until it reads back, runs its six rows at once (a TCP dial waits at most 10 s), and puts the settings back as found before the next pass. The final restore is read back and asserted; a drop guard restores them on any early exit, and the test also checks that veth's unpinned route lookup off the machine is refused again.
- **Alone in its test binary,** so no other test in that binary runs while the settings are changed. `cargo test` runs test binaries one after another.

## What earlier rounds of this PR showed (CI's Windows runner, 2026-12-11Z)
The first version claimed the option overrides a specific bound address: bound to loopback and pinned to eth's index, a send can't reach loopback; bound to eth and pinned to loopback's index, it can't leave the machine. Windows didn't do that: both reached their destination by the bound address's interface. A second round added veth, and showed the same with two ordinary adapters: bound to eth and pinned to veth, a send off the machine was accepted from eth; bound to veth, it was refused with any option or none. On a wildcard bind the option decided in every case. Every interface had weak-host send, weak-host receive and forwarding disabled. Under strong-host send the bound address already confines the socket, so the option adds nothing there; that matches X-vpn-bind-win's claim, which is about the weak-host path. The first version's expectation was wrong, not the product.

## What isn't claimed
- **Which error Windows gives.** It may refuse at the bind, connect or send, with "network unreachable", "host unreachable" or "address not available". Every outcome is printed past libtest's capture.
- **IPv6 on CI.** CI's Windows runners have no IPv6 address besides loopback and no IPv6 route off the machine, so each IPv6 part is skipped with a printed reason. Each family runs where the runner has what it needs.
- **A real VPN adapter** with Internet Connection Sharing on. The `getsockopt` read-back stays with owner queue item 48.

## Skips are printed, and never a pass on their own
- `windows_unicast_if` fails if no family had an interface besides loopback. A refused pin fails either test, since every claim needs the option set.
- `windows_weak_host` skips only for a printed reason (not a GitHub-hosted runner, not elevated, no veth, veth has a default route, no route off the machine), and prints `UNPROVEN` if no pass had a control that left by eth's route.

## Where it runs
- **Windows only** (`#[cfg(windows)]` tests). The files are built on Linux too (`#![cfg(any(windows, target_os = "linux"))]`), so the workspace's Linux `check` and `clippy` type-check everything but the two test wrappers; macOS lacks `if-addrs`. Both targets join the CI `test` job's integration-test shards like any new target (`test_shards.py`, default weight).
- **No external network and no fixed sleep.** Every wait polls a condition with a deadline of 10 s (runner/standards.md §2).
