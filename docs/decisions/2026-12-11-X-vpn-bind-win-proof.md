# X-vpn-bind-win-proof decisions (PR pending)

**Status (2026-12-11Z): diagnostic round.** CI's Windows runner didn't meet the claim below in its first run, so the test currently runs a matrix (bound address × option × destination, UDP and TCP, each family), prints every case and each interface's weak-host settings, and fails on any control or claim case that didn't hold. This file's claim is revised once the results are read.

Follow-up to X-vpn-bind-win (`2026-11-29-X-vpn-bind-win.md`, #1199), which queued "a behavioural test" (runner, review of #1199). The unit tests there show `IP_UNICAST_IF` / `IPV6_UNICAST_IF` is set and accepted. This slice shows it takes effect. It adds no `unsafe` and no product code: one integration test, `crates/network-policy/tests/windows_unicast_if.rs`, through the public `Guard::pin` (owner §2.90 is unchanged).

## What the test claims Windows guarantees
- **A pinned socket's packets leave only by the pinned interface's routes, whatever its bound address would otherwise pick.** Microsoft documents both options as setting "the outgoing interface" for the socket's sends. The test checks it as two A/B pairs. In each pair the socket is made, pinned and bound to what the pin returns, as every crawl socket is (`Domain::for_address`, `Guard::pin`, then `bind`), and only the index the pin sets differs:
  1. **Another interface's index can't reach loopback.** Bound to loopback's own address (`127.0.0.1`, `::1`), a socket pinned to loopback's index reaches a loopback server. The same socket pinned to another interface's index doesn't.
     - UDP: the bind or the send is refused, or the send is accepted and the datagram never arrives. "Never arrives" is shown, not timed: a marker sent after it, by the A socket along the path the datagram would have taken, arrives first, and nothing is queued after the marker.
     - TCP: the dial fails within 10 s, and the server's accept queue is empty. A handshake that reached the server would complete, since the server's replies aren't pinned.
  2. **Loopback's index can't leave the machine.** Bound to the address of the interface the routing table uses off this machine, a socket pinned to that interface's index has a route to a documentation address (RFC 5737 `192.0.2.1`, RFC 3849 `2001:db8::1`). A UDP `connect` looks the route up and sends nothing. The same socket pinned to loopback's index is refused by the stack:
     - UDP: at the bind, the connect or the send. A send the stack accepts fails the test.
     - TCP: the dial is refused, not timed out. A timeout would mean the handshake left by the routing table unanswered, and fails the test.
- **Why both directions.** Part 1 shows the option overrides the route that the bound address and the destination would pick on their own. Part 2 shows it blocks the case the option exists for (owner §2.90, the weak-host send path of `2026-11-28-X-vpn-bind.md`): an address that has a route off the machine, on a socket pinned to an interface that has none.
- **What it doesn't claim:** the exact error Windows gives. It may refuse at the bind, connect or send, with "network unreachable", "host unreachable" or "address not available". Each run's outcome is logged as a CI notice (`X-vpn-bind-win-proof`), past libtest's capture. The guarantee is only that nothing arrives or leaves.

## Skips are printed, and never a pass on their own
- **Each family is a part of its own.** A part that needs something the runner lacks is skipped with a printed reason: part 1 with no interface besides loopback that has an index for the family, part 2 with no route off the machine for the family (expected for IPv6 on CI runners without IPv6). An IPv6 link-local route source is skipped the same way, since it can't be bound without a scope id.
- **Each test fails if every family was skipped,** so neither can pass having proved nothing. CI's Windows runners have an IPv4 adapter with a default route, so there IPv4 runs both parts.
- **A refused pin fails the test.** Every part needs the option set, so a pin that fails can't count as "the packet didn't go".

## Where it runs
- **Windows only** (`#[cfg(windows)]` tests). The file is built on Linux too (`#![cfg(any(windows, target_os = "linux"))]`), so the workspace's Linux `check` and `clippy` type-check it; macOS lacks `if-addrs` (a dependency on Windows and Linux only). It joins the CI `test` job's integration-test shards like any new target (`test_shards.py`, default weight).
- **No external network and no fixed sleep.** Every wait is a deadline of 10 s (runner/standards.md §2). Nothing listens at the documentation addresses; a datagram or a handshake would only leave for one of them if the pin were broken, and the test would then fail.
- **Not covered, as before:** a real VPN adapter with forwarding or Internet Connection Sharing on. The `getsockopt` read-back stays with owner queue item 48.
