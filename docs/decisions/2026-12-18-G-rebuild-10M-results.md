# G-rebuild-10M decisions (results, #1541)

The record of testerbox's r4 run (`docs/operations/imports/pilots/rebuild-10m/README.md`, "Results (r4, 2026-12-17)"; `results/r4-rebuild10m.json`, `results/r4-run.json`). The verdict and calls 1 to 3 below are the runner's, each flagged to the owner under `docs/owner-decisions.md` §2.19 (2 and 3 also under §2.26).

## Verdict
- **G-rebuild-10M passes on correctness and resilience.**
  - The checker passed before and after, and both unindexed blocks reconciled.
  - Both interrupted legs resumed: SIGINT lost 0 s, SIGKILL 8.5 s.
  - The swap took 50.2 s, with the probe's longest gap 0.339 s and 0 failures. The catch-up found 50 of 50, and the rule check matched a fresh index.
  - There was no OOM. The build phase's RSS peaked at 7,248 MiB and the swap phase's at 5,544 MiB; run 3 was killed at 14,412 MiB.

## Calls (runner, flagged to the owner)
1. **The fresh-index comparison counts queries exact on both sides only.** `compare.same_total` was 242 of 300. The other 58 had an approximate total on one side, which can't be compared exactly; `same_total_exact_both` was 242 of 242. The sheet's Expected line now says so. A measurement call, not a miss.
2. **Serving p95 during the rebuild is recorded as a miss.** Keyword at 4 clients was 181.6 ms (line 30), and the file clause at 1 and 4 clients 356.1 and 566.8 ms (line 150). Field was within its line. It's CPU-bound (busy 0.93 to 0.98, iowait at most 0.007), so it isn't "fail on SATA".
   - **For 1.0, the owner's lines (§1.6) are steady-state targets.** A rebuild, which shows its banner and is temporary, may exceed them.
   - **Follow-up `X-rebuild-cpu-share`** gives serving a guaranteed share of the CPU during a rebuild, and re-measures at the 50M gate.
3. **The 1 GB idle line (`docs/owner-decisions.md` §1.6.3) is read on anon plus shmem: 243 MB 10 minutes after the swap, a pass.** File-backed memory (3,027 MB) is reported beside it. It grew from 1.90 GB at 60 s to 3.03 GB at 600 s with nothing running but the server; `X-rebuild-cpu-share` looks at why.

## Recorded, not called
- **The old index v5-t1 was kept at the swap,** per design (architecture: deleted once no lease holds it, or within 61 minutes). Deletion after the swap wasn't measured: testerbox removed the run's work folder at clean-up. `X-rebuild-cpu-share` checks the old index is deleted on an idle server.
- **The rebuild took 4,458 s,** 2,277.8 torrents/s active. That's about 6.1 h at 50M at the same rate, reported for the risk, not as a line.
- **The disk high-water was 13.35 GB:** the old index (3.98 GB) plus the building index at its peak (9.34 GB, 1.8× its finished 5.29 GB).
