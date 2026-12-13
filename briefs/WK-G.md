# WK-G: the §19.8 workers gate

Runner brief, 2026-12-13. Opus, core. Fresh Opus review plus /security-review.

- **Who decided:** the owner gave orchestration back to the runner (2026-12-13). WK-G is the slice that unblocks the most work: M8-CHAOS-1 to -4, M8-PERF-2, M8-PURGE, M8-SEC-6, M8-DR and the v0.6 workers exit.
- **Slice:** read its `runner/slices.yaml` entry on main. It lists the plan questions Q6, Q7, Q9 and Q11 and the notes from WK-20. The entry stays as it is: don't add or edit one.
- **Branch:** `slice/WK-G` from current `main`.
- **PR title (exact):** `WK-G: §19.8 gate: exactly-once, fencing, security, placement, spool, re-verification, skew, parity, budgets`
- **Owns:** as the entry:
  - `crates/lodestar/tests/cluster_gate.rs`;
  - `bench/tests/cluster_ingest.rs`;
  - `bench/tests/worker_rss.rs`;
  - `bench/tests/cluster_grant_latency.rs`;
  - `web/e2e/workers.spec.ts`;
  - `docs/decisions/*-WK-G.md`.

  A held fix runs beside you in other parts of `crates/lodestar/tests`. Edit no other file there.
- **Spec:** architecture §19.8 and §3; `docs/owner-decisions.md` §1.6.5; build-plan §0.6 ("§19.8 chaos gates (workers)").

## Do
1. **Step 0:** map each §19.8 gate item to a test, and name the existing tests that already cover an item (cite them; don't duplicate them). Give the budgets each bench asserts, with their §3 source. List anything you can't test in-process and why. Message the runner and wait for `go`.
2. **Write the gate tests.**
   - Follow the WK-20 notes: `cluster_gate.rs` is `#[path]`-included into the binary tests; the runtime's clock and timers aren't settable through Wiring.
   - Include the fleet-wide per-remote-IP politeness check.
   - Run axe on insights-workers, insights-marginal and the status pill with a fleet present.
3. **No fixed sleeps.** Every wait has a deadline of at least 10 s (CLAUDE.md). The gate must pass on the Windows runner.
4. **Checks:** `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and the affected crates' tests. Run the web set for the e2e spec (`npm run check`, then Playwright for `workers.spec.ts`, with `PW_CHROMIUM_PATH=/opt/pw-browsers/chromium`).
5. **A gate that fails is a finding,** not something to weaken. Report it to the runner with the failing case, and leave the assertion as the spec sets it. Fixes are separate slices.
6. **Decisions file:** `docs/decisions/2026-12-13-WK-G.md`.

## Rules
Follow `.claude/skills/steward/SKILL.md`, and message the runner `ready <PR> <full sha>`. The runner merges.
