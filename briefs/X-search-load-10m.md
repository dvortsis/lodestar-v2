# X-search-load-10m: search p95 under concurrent load at 10M on 4 cores

Runner brief, 2026-12-16. Opus, core (search). Slot 4. It keeps G-import-10M open until its re-measure passes.

- **Why:** G-import-10M's R3b run on testerbox (4 cores, i5-7400, `docs/operations/imports/pilots/10m/README.md` "Results (R3b)" and `docs/decisions/2026-12-16-G-import-10M-r3b-results.md`) put two rows over their lines, both CPU-bound (machine 94 % busy, 97.5 % of it the server, no iowait, no major faults; a nice-10 client changed nothing):
  - keyword p95 at 4 clients: 57.7 ms warm (line 30);
  - file clause p95 at 4 clients: 230.9 ms warm (line 150).
  - At 1 client warm, keyword p95 is 8.8 ms and file 78.0 ms. File p50 goes from 52.7 ms at 1 client to 148.3 ms at 4: contention. One query can use `SEARCH_THREADS = 4` (`crates/search/src/index.rs`), so a file query can hold every core while keyword queries wait.
- **Goal:** on the R3b query mix and the same 4-core budget, warm p95 at 4 clients under 30 ms for keyword and under 150 ms for the file clause. 1-client p95 for every class may not get worse by more than 5 %. Results, ranking, counts and pagination unchanged; the relevance fixture (NDCG@10 ≥ 0.9176) is a regression check.
- **Branch:** `slice/X-search-load-10m`, from current main. **PR title:** `X-search-load-10m: <title>`.
- **Owns:** `crates/search/**`, `bench/**` and `docs/decisions/*-X-search-load-10m.md`. Ask the runner before editing anything else (for example `crates/api/**` if a per-request budget needs plumbing). No index format change, no `SCHEMA_VERSION` or tokenizer bump without the runner's go. The runner adds the `runner/slices.yaml` entry; don't edit it.
- **Step 0, before coding:** reproduce first, then send the runner a plan.
  1. A way to measure locally that stands in for testerbox: `search-bench` (or a sibling) with N concurrent clients over the R3b mix's classes (keyword = mid tokens and common+mid pairs, file = half `file:(<mid>)` and half `file:(ext:flac size:>50MB) <common>`, rare, common, field), CPU limited to 4 cores (`taskset -c 0-3` or a cgroup), on a synthetic 10M corpus with about 18 % of torrents carrying a file list, as the import had. Report p50/p95 per class at 1 and 4 clients.
  2. A profile of the 4-client run: where file-clause CPU goes, and how much is parallel overhead versus work.
  3. Options with their expected effect, for example: a shared search pool sized to the cores, with per-query parallelism only on idle cores; fair scheduling so short queries aren't queued behind long file scans; cheaper file-clause evaluation (the id-set cache, early exits, segment pruning). Recommend one or two.
- **Bar:** `runner/standards.md`. fmt, clippy `-D warnings`, `cargo test -p lodestar-search` (and each crate you touch); property or golden tests where query paths change; no fixed sleeps in tests (a condition with a deadline of at least 10 s). Before/after numbers from the same local setup go in the PR and the decisions file. Send the runner the head before every push, and push once per round.
- **After merge:** the runner writes a testerbox run entry for a re-measure with the R3b driver's warm phases. You may be asked for a short sheet section for it.
- **Process:** follow `.claude/skills/steward/SKILL.md`, and message the runner `ready <PR> <full sha>`. The runner merges.
