# X-insights-reconcile-test (builder brief, 2026-12-08)

**Slice:** X-insights-reconcile-test (runner/slices.yaml). Opus, test only. A fresh Opus reviewer checks it.
**Branch:** `slice/X-insights-reconcile-test` from current `main`.
**PR title (exact):** `X-insights-reconcile-test: Insights strip numbers reconcile with the stage pages`
**Owns:** `crates/api/tests/insights_reconcile.rs`, `docs/decisions/2026-12-08-X-insights-reconcile-test.md`.

## Source
`docs/decisions/2026-11-23-runner-records-r14.md` (API lane item 25) and `docs/decisions/2026-11-22-X-insights-story-stages.md`: the reconcile there was done by reading the code. The funnel counts a discovery cohort and the stage pages count events in the range, so they differ by time base; serve isn't comparable.

## Do
1. Seed one store through the existing test helpers (look at other `crates/api/tests/*.rs` for the pattern). Call the Insights strip endpoint and each stage page's endpoint for the same range.
2. Assert the numbers that should match do match (same time base), and assert the documented differences are what the decisions file says (cohort against range), with a comment naming each. Serve is left out, with a comment why.
3. Test only: no production code changes. If a real mismatch turns up, don't fix it: stop and report it.
4. No fixed sleeps. Checks: CLAUDE.md "Before pushing" Rust checks.
