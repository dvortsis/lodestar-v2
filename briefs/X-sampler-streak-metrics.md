# X-sampler-streak-metrics (builder brief, 2026-12-09)

**Slice:** X-sampler-streak-metrics (runner/slices.yaml). Opus, core (DHT). A fresh Opus reviewer checks it.
**Branch:** `slice/X-sampler-streak-metrics` from current `main`.
**PR title (exact):** `X-sampler-streak-metrics: Export the sampler's failure, streak and known-node counters`
**Owns:** `crates/dht/src/node/sampler.rs`, `crates/dht/src/node/sampler/**`, `crates/lodestar/src/metrics.rs`, `docs/metrics.md`, `docs/decisions/2026-12-09-X-sampler-streak-metrics.md`; refine at step 0 (a test file in `crates/dht/tests/**` may be added). If a file outside owns is needed (for example node/mod.rs to plumb a snapshot), stop and return the question.

## Source
`docs/decisions/2026-11-23-runner-records-r14.md` (L3 lane): the escalation lane's stall left about 85k streak records that no metric shows. Make the sampler's failure counts, streak records and known-node counts visible.

## Do
1. Step 0 (yourself): read the sampler's state (failure counters, streak/cooldown records, known-node set, per X-sampler-cooldown-split's decisions file) and list what to export. Label sets are fixed and named from the code, never from network input; no per-node or per-address labels.
2. Counts only, no behaviour change: no new waits, no change to rates, caps, bounds or eviction. Gauges for sizes, counters for events; say which and why in the decisions file. Follow how #1372 (X-capacity-rejection-source) wired DHT counts into crates/lodestar/src/metrics.rs.
3. `docs/metrics.md` describes each new series. Tests show each counter moves on its event and each gauge tracks its size.
4. No CPU load tests 06:00Z-15:00Z. No fixed sleeps. Checks: CLAUDE.md "Before pushing" Rust checks.
