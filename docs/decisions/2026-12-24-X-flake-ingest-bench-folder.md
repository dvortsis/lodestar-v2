# X-flake-ingest-bench-folder decisions

- **What failed:** `the_smoke_lands_everything_and_judges_no_time` (`bench/tests/ingest_bench.rs`), once, because `ingest-bench` had left its temporary folder behind.
- **Cause:** a segment merge of the search index was still writing. The bench dropped its `Serving`, which stops the live indexer but doesn't wait for merges, and then removed the folder. A file the merge creates in a folder that was just emptied makes the removal fail, and `TempDir` says nothing of it. It's the cause of `2026-11-30-X-bench-scratch-race.md`, in another bench.
- **Fix, in the bench:** each phase ends its index with `Serving::shutdown_and_finish` before its folder goes. That waits for the merges, then up to 60 s for a title build, which could write there too. A title build that's still going fails the run with a message. No retry around the removal.
- **`Serving::shutdown_and_finish` is new** (`crates/search/src/rebuild.rs`), because the live indexer is private there. It uses `LiveIndexer::stop_and_finish` and `Titles::close`, as `search-bench` does. The server's own stop, `shutdown` and `stop`, is as before and waits for neither.
- **Shown:** system calls traced on `main`, a merge thread created files up to the removal and tried another 49 ms after it began. With 2 or 5 ms added to each file removal (`strace -e inject=unlinkat:delay_enter`), `main` left the folder in 10 of 24 smokes, each time with the files of a merge, and the fix in none of 24. Without the delay, neither failed in 25 runs on a busy machine: the removal takes about 7 ms.
- **No test catches the merges' wait being undone.** Tantivy has no hook to hold a merge, so a test could only fail now and then. The traced runs above stand in for one, and `stop_and_finish` has its own test in `live.rs`. The end of the title builds is tested.
- **The figures in `2026-12-23-M8-PERF-2.md` stand.** Only the `max` phase could be touched, since it follows `paced`, whose last merge could run into its start. Eight full runs each way, in mixed order (Intel Xeon, 4 cores, a cloud VM):

| Figure, median (range) | Before | After |
|---|---|---|
| Ingest at the maximum, torrents/s | 2,749 (2,594–2,955) | 2,618 (2,496–3,060) |
| Its mean | 2,759 | 2,735 |
| Store alone at the maximum, torrents/s | 7,928 (7,606–8,354) | 8,029 (6,635–8,405) |
| Grant p95 at the maximum, ms | 10.12 (8.82–10.98) | 10.56 (9.47–11.44) |
| Grant p95 at 1,000/s, ms | 3.38 (3.24–3.53) | 3.29 (3.00–3.55) |

  The differences are smaller than the spread between runs of the same build. Three pairs before these, the old build always first, read 2,767–2,815 before and 2,438–2,632 after; the mixed order didn't repeat that. All 22 runs passed the gate.
