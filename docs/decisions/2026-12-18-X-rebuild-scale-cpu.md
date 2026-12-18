# X-rebuild-scale-cpu decisions

Part B of X-rebuild-scale (runner brief `briefs/X-rebuild-scale.md`): a rebuild leaves cores to search, and its merging is bounded. It builds on X-rebuild-scale-mem (`2026-12-18-X-rebuild-scale-mem.md`, #1552), which found merges to be the part of a rebuild's memory that grows with the corpus.

## What changes
- **Each of the rebuild's writers runs one merge at a time** (`BUILD_MERGE_THREADS` = 1, the runner's call).
  - **Which writers:** the build's writers, torrents and files, and the swap's catch-up writer. They used tantivy's default of four (`MERGE_THREADS`), which live writers keep.
  - **What it bounds:** one merge holds memory in proportion to its input, capped at `POLICY_MAX_DOCS` (10M) documents: about 0.5 GB on the torrent index and about 0.22 GB on the file index. So the build's merging holds at most about 0.72 GB, against about 2.9 GB with four per writer. The 50M projection drops from about 3.5 GB to about 1.2–1.5 GB anon.
  - **How:** `SearchIndex::writer_merging(heap, merge_threads)` sets tantivy's `num_merge_threads`; `SearchIndex::writer` keeps four.
- **The rebuild yields to searches.**
  - **The signal:** searches count themselves while they run their CPU work (`searching::SEARCHES`). That covers the segment-parallel passes (`count::per_segment`, `sorted::search_cancellable`, the lease's `field_top`, and the file index's piece and health passes) plus `SearchIndex::page` and `matching_ids`.
  - **The wait:** before each step, the feeder waits while one runs, for up to `ServingConfig::rebuild_yield`. The default is `searching::YIELD_AT_MOST`, 50 ms (the runner's call). A condvar wakes it as the last search ends.
  - **Why one gauge per process:** a process serves one index at a time, and the rebuild yields to whichever index serves.
- **No change** to the on-disk format, the index version or `crates/lodestar`.

## The thread budget
- **The brief:** rebuild indexing and merge threads capped at max(1, cores − 1), yielding to search.
- **How it's met:** by the threads' structure rather than a permit pool (pending the runner's ruling). A rebuild runs:
  - one feeder (`index-rebuild`), which yields to search;
  - per build writer, one tantivy indexing thread and one merge thread.
- **Why not a permit pool:** tantivy's indexing, merge and docstore-compression threads run outside this crate's code, so a pool could only gate the feeder.
- **Measured share** (1M with file lists, 4 cores; table below): the rebuild used 1.2–1.6 cores in all, under cores − 1 = 3.
- **The case to watch is a 2-core host,** where a rebuild could want about 1.6 cores of 2. The yield still gives running searches the cores first.

## Measurements
- **Setup:**
  - fixture: 1,000,000 torrents, every one with a file list (10.5M file docs);
  - harness: `bench/examples/mem-rebuild.rs` with `--features mimalloc-override` (the release allocator);
  - search load: 4 search threads of G-rebuild-10M's query mix (`SEARCH=4`);
  - machine: a 4-core, 16 GB container.

| Setting | Rebuild to the swap | Searches/s | Search p50 / p95 | Rebuild CPU |
|---|---|---|---|---|
| merge 1, yield 50 ms (this PR) | 300 s, 3,333 docs/s | 1,228 | 2.4 / 9.1 ms | 1.18 cores |
| merge 1, no yield | 219 s, 4,566 docs/s | 1,047 | 2.8 / 10.7 ms | 1.58 cores |
| main: merge 4, no yield | 264 s, 3,788 docs/s | 958 | n/a | 1.55 cores |
| merge 1, no search | 206 s, 4,854 docs/s | n/a | n/a | 1.83 cores |
| main, no search | 188 s, 5,319 docs/s | n/a | n/a | 2.00 cores |

- **What the rebuild CPU counts:** the CPU time of the feeder, tantivy's indexing threads, the merge threads and the docstore compressors, per second of rebuild (`/proc/<pid>/task/*/stat`).
- **What the yield buys:** under constant search, the rebuild runs at 73 % of its rate without the yield. That is above the runner's floor of half. Search throughput rises 17 %, and p95 falls from 10.7 to 9.1 ms.
- **Against r4:** r4 rebuilt at 2,277.8 docs/s at 10M on an i5-7400, so it isn't the same scale. The 50M rebuild on testerbox gives the like-for-like rate and the merge-bounded peaks.

## The old index after the swap (goal 3)
- **No change:** `wait_released` already deletes the old index as soon as nothing holds it: no lease and no query in flight. Only a holder that isn't a lease waits out the lease limit (`max_age`, 3600 s) plus `RELEASE_SLACK` (60 s).
- **The test:** `with_nothing_holding_it_the_old_index_goes_right_after_the_swap` proves it with no lease held, waiting on the condition with a 60 s deadline.
- **r4's kept old index is inside the design bound.** r4 looked 600 s after the swap and found v5-t1 still there.
  - **Why it was still there:** the driver's paged searches take leases, which live `ttl` (600 s) after their last use. The sweeper drops them within 1.25 × `ttl`.
  - **When it goes:** the clean-up deletes any older complete version once the new one is complete (`clean_once`), so v5-t1 goes once those leases lapse, at most `max_age` + 60 s after the swap.
  - **No change is needed.**

## File-backed growth while idle (goal 4)
<!-- filled from the idle run -->

## Calls for the runner (§2.19 flag)
- **One merge thread per build writer.** It bounds the build's merging at about 0.72 GB, as well as freeing CPU.
- **Each rebuild step waits up to 50 ms while a search runs.**
- **The cores − 1 budget is met structurally,** as measured above, with no permit pool (pending the runner's ruling).
