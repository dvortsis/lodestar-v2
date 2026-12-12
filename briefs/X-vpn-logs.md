# X-vpn-logs (builder brief, 2026-12-12)

**Slice:** X-vpn-logs, follow-ups from #1418 (X-vpn-node-id-reset) and #1417 (X-svc-config-reason-log). Core, Opus. Fresh Opus review.
**Branch:** `slice/X-vpn-logs` from current `main`.
**PR title (exact):** `X-vpn-logs: the log says when a crawl interface change resets the node, and why a worker refused its interface`
**Owns:** `crates/dht/src/node/actor.rs` (the cold-start-on-binding-change point only), `crates/lodestar/src/worker/dht.rs` (same, if it needs its own line), `crates/lodestar/src/cli/worker.rs` (its LODESTAR_DHT_INTERFACE / --interface / dht.interface refusal logging and message only), `crates/lodestar/src/settings/golden/logs_catalog.txt`, `web/src/lib/features/settings/logging/messages/{en,zh}.json`, `web/src/lib/features/settings/logging/event-names/*.ts` (the files for the events you add), tests, `docs/decisions/2026-12-12-X-vpn-logs.md`, and this slice's own `runner/slices.yaml` entry (kind core, model opus) and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`).

## Do
1. **Node reset line** (docs/decisions/2026-12-12-X-vpn-node-id-reset.md, "log line" deferred): when a saved dht-state.bin is not used because its crawl-interface binding differs from this run's, log one catalogued info event with a fixed reason (e.g. "saved DHT state is from another crawl interface; starting with a fresh node id"). Never log the interface name or its digest. Follow how existing DHT events are catalogued, named and translated (en, zh).
2. **Worker refusal reason** (docs/decisions/2026-12-12-X-svc-config-reason-log.md follow-ups): the worker's own crawl-interface refusals (cli/worker.rs) log only their kind, and the worker's config refusal shows serve's "saved in the app" reset hint, which is wrong for a worker. Log the fixed reason text and give the worker its own correct hint (flag, variable or its config.toml). Never log the raw value; reuse the fixed-text approach #1417 used.
3. Tests that fail on main for both; the logs catalog golden test passes; no change to when anything refuses or resets; no new unsafe or dependencies.
4. Before-pushing set: cargo one at a time with CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0; run tests for touched crates locally (`-p lodestar-dht`, `-p lodestar`) rather than the whole workspace (CI runs it); the web set for the message files.

## Runner grant after step 0 (2026-12-12T06:10Z)
Owns widened: (a) `crates/dht/src/log_events.rs` (one entry, `dht.state_other_interface`); (b) `crates/lodestar/src/windows/service.rs` (`fixed_config_refusals`, its worker load mapping, tests); (c) `crates/lodestar/src/config.rs` (the hint constants and `crawl_interface`) and `crates/lodestar/src/main.rs` (the worker's config-load error mapping). Build all three items in one PR as step 0 proposed; record the grant in the decisions file.
