# X-vpn-logs-polish (builder brief, 2026-12-12)

**Slice:** X-vpn-logs-polish, follow-up from #1423 review (X-vpn-logs). Helper slice, Opus worker. Fresh Opus review.
**Branch:** `slice/X-vpn-logs-polish` from current `main`.
**PR title (exact):** `X-vpn-logs-polish: tidy the VPN log tests and the worker interface hint`
**Owns:** the test code #1423 added in `crates/service/src/service.rs` (tests only), `worker_interface_hint.rs` and its tests (find it in step 0), the config-loading helper in the CLI module if step 3 uses it, and this slice's own `runner/slices.yaml` entry and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`).

## Do
1. Read #1423's decisions file (X-vpn-logs). In the service.rs test that uses a documentation address as a marker, use a unique marker string instead, so the assertion can't match an unrelated line.
2. Where the worker interface hint test waits for output, give the wait a deadline of at least 10 s (CLAUDE.md: no fixed sleeps, no unbounded waits).
3. If the hint loads the config by hand, switch it to the CLI's existing config-loading helper (the `load_config_on` path) when that is a small, behaviour-preserving change; otherwise leave it and say why.
4. No behaviour change; no new log events; tests must still fail if the feature they cover is removed (show it). Rust set for touched crates only: cargo fmt --check, cargo clippy -p <crate> --all-targets -- -D warnings, cargo test -p <crate>. CI runs the workspace.
