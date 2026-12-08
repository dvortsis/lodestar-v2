# X-capacity-rejection-source (builder brief, 2026-12-08)

**Slice:** X-capacity-rejection-source (runner/slices.yaml). Opus, core (DHT). A fresh Opus reviewer checks it.
**Branch:** `slice/X-capacity-rejection-source` from current `main`.
**PR title (exact):** `X-capacity-rejection-source: Label DHT capacity rejections by source`
**Owns:** `crates/dht/src/node/actor.rs`, `crates/dht/src/node/mod.rs`, `crates/lodestar/src/metrics.rs`, `docs/metrics.md`, `docs/decisions/2026-12-08-X-capacity-rejection-source.md`; refine at step 0 (a test file in `crates/dht/tests/**` may be added).

## Source
`docs/decisions/2026-11-23-runner-records-r14.md` (L2 lane): `dht_peer_rejection_reasons_total{reason=capacity}` ran 3.8 to 6.1 M an hour on four lanes and isn't fetch admission. Make the next lane able to say who is turned away.

## Do
1. Step 0 (yourself): find every caller that ends in a capacity rejection. Name a fixed source label set from the code (which caller asked), never from network input. If a file outside owns is needed, stop and return the question.
2. Counts only, no behaviour change: no new waits, no change to rates, caps or bounds. Keep the existing metric's meaning (add a label or a sibling metric; say which and why in the decisions file).
3. `docs/metrics.md` describes the new label/metric. Tests show each source increments its own label.
4. No CPU load tests 06:00Z-15:00Z. No fixed sleeps. Checks: CLAUDE.md "Before pushing" Rust checks.
