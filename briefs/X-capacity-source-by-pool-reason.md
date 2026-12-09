# X-capacity-source-by-pool-reason (builder brief, 2026-12-09)

**Slice:** X-capacity-source-by-pool-reason (its runner/slices.yaml entry is on main; don't edit it except its own `gates`/`placement` lines if any). Opus (DHT and peer pool, concurrency). Fresh Opus review.
**Branch:** `slice/X-capacity-source-by-pool-reason` from current `main`.
**PR title (exact):** `X-capacity-source-by-pool-reason: Split the DHT's capacity rejections by the pool's own reason for asking`
**Owns:** `crates/sources/src/plugin.rs`, `crates/sources/src/pool.rs`, `crates/dht/src/node/actor.rs`, `crates/dht/src/node/mod.rs`, `crates/pipeline/src/dht.rs`, `crates/lodestar/src/worker/dht.rs`, `crates/lodestar/src/metrics.rs`, `docs/metrics.md`, `docs/decisions/2026-12-09-X-capacity-source-by-pool-reason.md`. If a file outside this list must change (the "finders" the slice entry mentions), keep it minimal and name it and why in the PR body.

## Source
runner records r49 (`docs/decisions/2026-12-09-runner-records-r49.md`) and #1372's decisions file (X-capacity-rejection-source): on the shipped defaults every capacity refusal lands in `source=final`, because coordinated admission and streaming are off, so the split #1372 added says nothing useful by default.

## Do
1. Read #1372's change and the r49 entry. Carry the pool's own wait kind and class on `PeerRequest` (or the nearest existing request type) so that when the DHT refuses for capacity, the refusal's metric label names the pool's reason for asking.
2. Label values are a fixed set taken from the code (enums), never from network input. Keep the label cardinality small and documented in `docs/metrics.md` (follow its existing format and contract rules).
3. Counts only: no behaviour change to admission, scheduling or the pool. Say so in the decisions file and show it in tests.
4. Tests: unit tests that each reason lands in its own label on the defaults (the case r49 names), and that existing labels/series names are unchanged where `docs/metrics.md` promises them.
5. Decisions file: what was split, the label set, and that behaviour is unchanged.
6. No benchmarks or CPU load tests between 06:00Z and 15:00Z.
