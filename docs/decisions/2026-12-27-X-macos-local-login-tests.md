# X-macos-local-login-tests decisions

- **Two tests of the Prowlarr source run on Linux only** (runner). Lodestar sends a login or a key to a program on this computer only when it can tell which program is listening. macOS doesn't say, so Lodestar refuses there, as it's meant to, and a test that waits for an answer from that program can't pass. `crates/companions/tests/loopback.rs` and `supervise.rs` already split by platform the same way.
- **What Lodestar does on macOS keeps its own tests:** the refusal is checked in `crates/companions` and `crates/integrations`.
- **macOS runs only in the nightly workflow,** so a pull request doesn't show this. The rule for new tests is in the runner's lessons: a test in which Lodestar sends a login to 127.0.0.1 names the platforms it can run on.
