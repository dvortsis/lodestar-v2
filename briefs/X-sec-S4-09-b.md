# X-sec-S4-09-b (runner brief, 2026-12-06)

**Slice:** X-sec-S4-09-b. Opus (held security fix; network).
**Branch:** `slice/X-sec-S4-09-b` from current `main`.
**PR title (exact):** `X-sec-S4-09-b: S4-09 fix, part 2 (important, network; detail held)`
**Owns:** `crates/lodestar/src/**` except `crates/lodestar/src/logging/**` (slot 2 holds it now), `crates/cluster/**`, `docs/decisions/*-X-sec-S4-09-b.md`. Owns stay at component level (docs/security/v1/README.md §5).

## Source
S4-09 (important, network), part 2. Part 1 merged with X-sec-cr-dht (#1278). The runner sends the detail by message. No file on any branch holds it.

## Rules
- **Held text:** commit subjects and bodies, comments, test names, the decisions file and the PR body give only id, severity, surface and a generic description. Branch history reaches main with the merge commit, so every commit is public.
- **Step 0:** send the runner your plan (files, approach, tests, size) by message before building. The runner answers with a go or changes.
- **Review:** /security-review, a fresh Opus review and an unanchored second read.
- **Concurrency:** this touches the node runtime. Follow the house rules on locks and channels, and use no fixed sleeps in tests (conditions with deadlines of at least 10 s).

## Checks
`cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and the cluster and lodestar tests you touch, with CI running the full workspace.

## Size
Estimate at step 0. Keep it under 1,500 lines.
