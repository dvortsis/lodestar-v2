# M8-CHAOS-2: Exactly-once, fencing, spool replay and version skew under kills, partitions and coordinator restarts

**Model:** Opus. **Kind:** core. **Branch:** `slice/M8-CHAOS-2`.

## What
The second chaos target on M8-CHAOS-1's harness (merged as #1571). G-v1-chaos needs it for 1.0. It asserts, under seeded faults:
1. **Spool replay is idempotent** on the real `pipeline::spool`. M8-CHAOS-1's worker outbox only stands in for it. Cover kills between spool write, send and ack.
2. **Version skew is rejected cleanly:** an unsupported protocol version is refused with a clear reason and no state change. A supported older minor keeps working (see minor 3 against `Ended`, minor 4, in `crates/lodestar/tests/cluster_chaos/scenarios.rs`).
3. **Exactly-once in depth:** record the expiries the coordinator really made and excuse only those, closing M8-CHAOS-1's "known limit" (its TTL excuse is only a gap in base time).
4. **Coordinator crash restarts:** a restart without the clean save and flush. The restarts in M8-CHAOS-1 are clean.
5. **Fencing** holds under all of the above.

## Read first
- `docs/decisions/2026-12-19-M8-CHAOS-1.md`, all of it: the design, the checker's rules, findings F1 and F2, and what was left to this slice.
- Architecture §19.8 (the tests list) and `runner/standards.md`.
- `git log` for the fixes since: X-cluster-reconcile-keys and its `-b` part (F1), X-wk-fetched-lease and any F2 fix. Work out whether the harness's F1 allowance and its F2 wait are still needed. If a fix has landed, this target's own checks must be strict there.

## Owns
- `crates/crawler-sim/tests/chaos_exactly_once.rs`, `crates/crawler-sim/tests/chaos_x2/**`;
- `docs/decisions/<date>-M8-CHAOS-2.md`;
- this slice's own entries in `runner/slices.yaml` and `runner/dashboard.yaml`, if any are needed.

The harness (`crates/crawler-sim/tests/chaos/**`) is frozen: include it by `#[path]`. If you need a change there, in `crates/cluster/**` or in the product, ask the runner at step 0.

## Findings
- A failure in the coordinator or workers is a finding, not something to fix here. Send it to the runner with its seed.
- Security-relevant findings (fencing, isolation, anything a hostile worker could use) go by message only. Keep them out of commits, PR text and comments.
- Don't commit a failing seed as a test before its fix lands.

## Step 0: no code before the runner's ruling
Send the runner, in one message:
- the design, and how each of the five points is injected and checked;
- what F1 and F2 mean for this target today;
- anything needed outside the owned files;
- the smoke set's run time in CI (budget: 60 s together with M8-CHAOS-1's), and the long-seed form (same `LODESTAR_CHAOS_SEEDS` contract, so M8-CI can run both);
- the size. Split it if it's over about 1,500 lines.

## Done when
- The smoke seeds pass 20 times in a row locally, and the long seeds you ran are listed with their range.
- Each check is shown to fail on a deliberately broken input (for example, a replay counted twice). No fixed sleeps; waits have a deadline of at least 10 s.
- CLAUDE.md's Rust checks and /security-review pass, and CI is green on all platforms.
