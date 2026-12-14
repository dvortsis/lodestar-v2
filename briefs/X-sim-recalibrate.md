# X-sim-recalibrate: the simulator without the lookup-limit lift

Runner brief, 2026-12-14. Opus. Fresh Opus review.

- **Who decided:** the runner, building again on the owner's word (2026-12-13, "Continue as the orchestrator with up to 4 slots"). #1456 let the simulator's live-lookup scenario lift the DHT lookup limits through the testing-only `LiftLookupLimits`, because the simulated network didn't model the limits' effect. This slice makes the simulator realistic enough to run with the real limits.
- **Slice:** the runner adds its `runner/slices.yaml` entry in a records PR. Don't add or edit one.
- **Branch:** `slice/X-sim-recalibrate` from current `main`.
- **PR title (exact):** `X-sim-recalibrate: Simulator without the lookup-limit lift`
- **Owns:** `crates/crawler-sim/**`, `docs/decisions/*-X-sim-recalibrate.md`. Not `crates/dht/**`: the crawler's own code and limits don't change. Ask the runner first if you find you need anything outside this.

## Goal
1. Remove the live-lookup scenario's use of `LiftLookupLimits`, and drop the testing-only lift itself if nothing else uses it (that part is in `crates/dht`; ask the runner for a one-line grant if so).
2. Model the simulated network closely enough that the CR-0 targets and bands hold with the real limits. **The targets and bands don't change.** If they can't hold, report to the runner with the numbers rather than widening anything.
3. Re-bless the goldens only where the model change explains the shift, and say so for each one.

## Starting point
The runner sends a seed by message: an earlier patch to the simulated replies and two screened variants of the stale-contact model, with their results. Read it before step 0.

## Do
1. **Step 0:** after reading the seed, measure where the scenario's metrics land with the lift removed. Give your modelling plan and the size, then message the runner and wait for `go`.
2. Model, measure, iterate. Give each run's numbers against the bands in the PR body.
3. **Tests:** no fixed sleeps; deterministic seeds; any calibration screens stay `#[ignore]`.
4. **Checks:** `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test -p lodestar-crawler-sim` (plus the ignored screens you used, run by hand).

## Rules
- Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`. The runner merges.
- One PR, under 1,500 changed lines.
