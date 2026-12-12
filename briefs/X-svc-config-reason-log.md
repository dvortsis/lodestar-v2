# X-svc-config-reason-log (builder brief, 2026-12-12)

**Slice:** X-svc-config-reason-log, follow-up from #1410 (docs/decisions/2026-12-11-X-vpn-serve-env.md). Core, Opus (Windows service code). Fresh Opus review.
**Branch:** `slice/X-svc-config-reason-log` from current `main`.
**PR title (exact):** `X-svc-config-reason-log: the Windows service logs why it refused its config`
**Owns:** `crates/lodestar/src/windows/service.rs` (the config-refusal logging path only), its tests, `docs/decisions/2026-12-12-X-svc-config-reason-log.md`, and this slice's own `runner/slices.yaml` entry (kind core, model opus) and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`).

## Problem
When the Windows service refuses to start because of its configuration (for example a blank or invalid LODESTAR_DHT_INTERFACE), it logs only the failure kind, so a user reading Event Viewer or the log file can't tell what to fix. The console path already prints the reason.

## Do
1. Log the fixed reason text (the same wording the console path uses) for config refusals. Never log untrusted values raw: if a reason carries a user-supplied value, log it only through the existing escaping/truncation the console path uses, or leave it out, and say which in the decisions file.
2. Tests that fail on main (a refusal produces a log line with the reason). No new unsafe, no new dependencies, no change to when the service refuses.
3. Before-pushing set with one cargo at a time. No CPU load tests 06:00Z–15:00Z.
