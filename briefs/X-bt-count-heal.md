# X-bt-count-heal (builder brief, 2026-12-09)

**Slice:** X-bt-count-heal (its runner/slices.yaml entry is on main). Opus (storage). Fresh Opus review.
**Branch:** `slice/X-bt-count-heal` from current `main`.
**PR title (exact):** `X-bt-count-heal: BitTorrent caps: correct the kept counts if they ever drift, as the usenet cap does`
**Owns:** `crates/store/src/unverified.rs`, `crates/store/tests/**` (not `crates/store/tests/api_keys*`, which another open PR touches), `docs/decisions/2026-12-09-X-bt-count-heal.md`. No schema change unless one is truly needed; if it is, stop and say so in the PR body rather than adding a migration.

## Source
runner records r49 (`docs/decisions/2026-12-09-runner-records-r49.md`), from #1373 (X-unverified-count-heal): `cap_bt`, `cap_bt_source` and V21's per-source counts trust their kept counts the way usenet's did before #1373 healed it.

## Do
1. Read #1373's usenet heal (when a recount is due, how it recounts, how it corrects). Reuse the same recount rules for the BitTorrent caps (`cap_bt`, `cap_bt_source`) and the per-source counts, sharing code rather than copying where it's clean.
2. A recount at the 2M cap is a cost on a default-on path. Measure it (wall time and rows touched for a recount at the cap, on a synthetic store) and put the numbers in the decisions file and PR body as a §2.26 call for the runner: say whether the recount timing matches usenet's or needs a different trigger. Measuring is fine now; never run benchmarks or CPU load tests between 06:00Z and 15:00Z.
3. Tests: drifted counts (too high, too low, per source) are corrected when the recount is due; counts that agree are left alone; the cap still enforces correctly after a heal.
4. Decisions file: the recount rule, the measured cost, and what drift now does.
