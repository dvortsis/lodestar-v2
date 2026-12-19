# X-cluster-funnel-commit: credit a committed row whose lease has ended

Fix slice for finding **F2** from M8-CHAOS-1 (PR #1571, its decisions file): the funnel stays one short when a fetched-lease expiry races the writer's commit. Public finding, not held. Core cluster and pipeline correctness work: Opus.

- **Branch:** `slice/X-cluster-funnel-commit` from the latest `main`. PR title `X-cluster-funnel-commit: <title>`.
- **What happens (reproduced by the chaos harness):**
  1. A worker's results for a key are accepted at intake.
  2. Before the writer commits them, the coordinator's tick ends the lease under the "fetched mark without commit for a TTL" rule (X-wk-fetched-lease) and may re-grant the key.
  3. The writer then commits the row, but the commit's lease release under the old token finds nothing, so no Stored is counted.
  4. After a clean coordinator restart, the restore skips the key because it's stored.
  5. The funnel ends at harvested N, stored N−1, lost 0, in flight 0, so `harvested = Σ terminal + in flight` (§19.8, §10.17) is broken for good.
- **Recipe:** in `crates/crawler-sim/tests/chaos/mod.rs` `Harness::advance`, remove the "accepted results to commit" wait at its top, then run smoke seed 0x8 (`Shape::SMOKE`) in a loop of 12 or more. It fails about 1 run in 4. Steps involved: 1 Find{w0,[10,15], also (1,15)}; 3 Work{w0}, accepted at intake; 4 Expire (+601 s); 7 RestartCoordinator.
- **Goal:** a row the writer commits is counted as Stored exactly once, whatever happened to its lease meanwhile. An expiry or re-grant of a key whose accepted results are waiting to commit never leaves the key in no funnel state, and never double-counts. Exactly-once and fencing (§19.8) still hold.
- **Owns (the runner confirms at step 0):** the coordinator's lease and funnel accounting in `crates/cluster/**`, the writer's commit-to-lease release in `crates/pipeline/src/writer.rs` if needed (it's free now), their tests, the chaos harness's commit wait (remove it once fixed, so smoke seed 0x8 runs without it), and `docs/decisions/<date>-X-cluster-funnel-commit.md`.
- **Depends on:** #1571 (M8-CHAOS-1) merging first, for the harness. Step 0 can start before then.
- **Step 0:** reply to the runner with the root cause in code, the fix, owns, the test plan (a unit test in cluster and the harness seed without the wait) and the size. Write no code before the ruling.
- Follow `.claude/skills/steward/SKILL.md`. The runner merges.
