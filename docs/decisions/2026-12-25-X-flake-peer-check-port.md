# X-flake-peer-check-port decisions (PR pending)

- **What failed:** two tests of `crates/integrations/tests/peer_check.rs`, together, once in a full local run. `a_destination_on_this_machine_behind_a_proxy_is_refused` got a timeout where the connection had to be refused, and `a_proxy_on_this_machine_is_judged_ahead_of_its_handshake` timed out waiting for its connections to close.
- **Cause: one port for both.** The first bound a port, let it go and counted on nobody listening there. The second, running beside it, was given that port for its server. So the first reached a server that never answers it, and the second saw one connection more than it made.
- **Fix, in the tests:** they hold the port with `refused_addr`, which the client tests use already. It keeps a connection open on the port with no listener, so nobody else is given it, and a new connection is refused on every system.
- **Not a bound socket that doesn't listen:** macOS leaves a connection to one unanswered until it times out.
- **The same in four more tests, fixed the same way:** `an_unreachable_proxy_fails_without_a_direct_fallback` (`tests/net_route.rs`), `tcp_connection_failures_are_connect_errors` (`src/net.rs`), `plaintext_without_a_login_works_and_connection_failures_are_retried` (`src/notify/email.rs`), and `only_the_childs_own_listener_counts` (`crates/companions/tests/supervise.rs`).
- **`refused_addr` has a file of its own** (`tests/support/refused.rs`), which the crate's unit tests and the companions' tests include too.
- **Left as they are:** `crates/companions/tests/gate.rs` takes free ports too, but runs its tests one at a time and gives the port to a program of its own, as `supervise.rs` does in the same test. `tests/detect.rs` hands out ports the system never does.
- **Shown:** with the second test made to take the first one's port, both fail on `main` with the messages seen. That isn't in the repository.
