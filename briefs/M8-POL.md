# M8-POL (builder brief, 2026-12-11)

**Slice:** M8-POL (its runner/slices.yaml entry is on main). Core, Opus. Fresh Opus review plus /security-review.
**Branch:** `slice/M8-POL` from current `main`.
**PR title (exact):** `M8-POL: Politeness audit: every 1.0 plugin's manifest caps, per-host limiter, back-off and schedule windows, tested`
**Owns:** `crates/sources-plugins/tests/politeness_audit.rs`, `docs/gates/v1/audits/politeness.md`. Anything else (for example a missing cap or a limiter bug the audit finds) is a step-0 question: report it, don't fix it here.

## Source
docs/architecture.md §18.1 and §18.9; runner records r24 and owner-decisions §2.93 (D1: the plugins that ship in 1.0 are all merged; v0.7 tails and v0.8 plugins moved to 1.1 are out of scope, but list any that are compiled in and switched off).

## Do
1. Enumerate every source plugin that ships in 1.0 (read crates/sources-plugins and the registry), and for each its manifest caps (request rate, concurrency, page/size limits), per-host limiter, back-off on errors and 429/503 (and Retry-After where the plan requires it), and schedule windows.
2. `politeness_audit.rs`: one test row per plugin and cap that exercises it through the plugin's real code path against a local mock server (no network). A plugin with no testable cap is a gap: record it, don't paper over it. No fixed sleeps; use the crate's test clock or condition waits with a ≥10 s deadline.
3. `docs/gates/v1/audits/politeness.md`: a table of plugin × cap → value, where it's enforced (file), the test that proves it, and pass/gap. Plain, short. Follow the format of any existing file in docs/gates/v1/audits/.
4. Run /security-review (or a forked equivalent) on the diff. No benchmarks or CPU load runs 06:00Z–15:00Z.
