# M8-CHAOS-1: the chaos harness for coordinator and workers
**Model:** Opus. **Branch:** `slice/M8-CHAOS-1`. **PR title:** `M8-CHAOS-1: <title>`.

## What
A seeded, deterministic chaos harness on the crawler simulator:
- a coordinator plus N workers;
- a fault injector: worker kills, network partitions, coordinator restarts, delayed or duplicated messages, stale tokens;
- funnel reconciliation after each run: harvested = Σ terminal outcomes + in flight.

A short seed set runs in `cargo test`; long seeds run in M8-CI later. The harness is frozen after this slice: later chaos targets add their own helper files by `#[path]`.

## Spec
- `runner/slices.yaml` entry `M8-CHAOS-1`, and `runner/standards.md`.
- Architecture §19.8, the tests list: exactly-once outside lease expiry, fencing, politeness caps, placement failover, revocation, spool replay idempotence, and version skew.
- The existing `crates/crawler-sim/tests/` (`sim/`, `e2e/`, `pool_model.rs`) and the cluster crates' test helpers.

## Owns
- `crates/crawler-sim/tests/chaos/**`;
- `crates/crawler-sim/tests/chaos_smoke.rs`;
- `crates/crawler-sim/Cargo.toml`;
- `Cargo.lock` (only what the dev-dependencies need);
- `docs/decisions/*-M8-CHAOS-1.md`.

Nothing in `crates/cluster/**`, `crates/lodestar/src/cluster/**` or `crates/lodestar/tests/cluster_chaos/**`: a held fix slice owns those. If the harness needs a hook there, ask the runner.

## Findings
- A failure the harness finds in the coordinator or workers is a finding, not a fix.
- Send it to the runner with its seed. Security-relevant ones (fencing, revocation, isolation) go by message only, and stay out of any public text.
- A failing seed is not committed as a test until its fix lands. Keep it in your notes.

## Step 0 (no code before the runner's ruling)
- The design: how the simulator hosts the coordinator and N workers in-process, the fault model, determinism (seeded clock and scheduler), and the reconciliation check.
- Which §19.8 properties this slice asserts, and which it leaves to later targets.
- The smoke seed set's run time in CI: keep it under 60 s.
- The size; split if over about 1,500 lines.

## Process
- `.claude/skills/steward/SKILL.md`. No fixed sleeps.
- Run `/security-review` before `ready-local`.
- `ready-local` before the first push, then `ready <PR> <full sha>`.
