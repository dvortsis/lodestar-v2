# G-import-10M R3c results decisions

The runner's calls on R3c, the 10M search re-measure on testerbox (`docs/operations/imports/pilots/10m/README.md`, "Results (R3c, 2026-12-17)"). Made under `docs/owner-decisions.md` §2.26 (performance; the runner decides).

## Calls
- **G-import-10M passes** (build-plan §0.6).
  - **Import, size, memory, cold start, restore and removal** pass as R3 recorded them (`docs/decisions/2026-12-16-G-import-10M-r3.md`).
  - **Search** passes as R3c measured it, on SATA. Keyword p95 is 24.3 ms cold and 8.7 ms warm at 1 client, and 25.4 and 20.9 ms at 4 clients (line 30 ms). File-clause p95 at 4 clients is 40.6 ms cold and 39.6 ms warm (line 150 ms).
- **Relevance holds:** the binary is #1518's merge, which passed CI's required relevance check.
- **R3b's "fail on SATA" call for keyword at 1 client is moot:** that row is under its line cold too.
- **R3's Insights caveat is closed.** With an Insights round every second at 4 clients, all-query p95 rose 1.2 % warm and 0.6 % cold, and the file clause's own p95 at most 2.5 %, within the +5 % line. Rare tokens' own p95 rose 5.9 % cold in one 20 s sample; the line is on all-query p95.
- **R3c ran at #1518's merge (`32266327`), without #1519.** Step 3 had started when the later entry came, and that entry let a started run carry on. #1519 changes only eviction past 64 segments in one cache entry and how nested passes share one query's joins. The runner accepts R3c for the code with it, and the next measured run on testerbox includes it.
- **Memory under load is higher than R3's** (2.12 GB total at the 4-client peak against R3's 1.85 GB, and 2.13 against 1.88 with Insights), and the rise is file-backed. The 1 GB line is the steady state, idle (owner §1.6), and R3's 413 MB stands. The 50M stage reports file-backed memory under load beside the steady state.
- **Step 4 ran as a transient `systemd-run` unit,** the sheet's command verbatim, with no runtime limit and the exit code written after the command. The R3c entry allowed that.

## Dashboard
- **`runner/dashboard.yaml`:** the import-scale gate's measure carries the 10M result.
