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
- **How it's met: structurally, with no permit pool (the runner's call).** A rebuild runs:
  - one feeder (`index-rebuild`), which yields to search;
  - per build writer, one tantivy indexing thread and one merge thread.
- **Why tantivy's own threads sit outside a permit pool:** tantivy spawns and schedules its indexing threads, merge pool and docstore compressors itself. This crate only hands it documents and commits, so a pool here could gate only the feeder.
- **The measured share per part** (1M with file lists, CPU seconds over the rebuild, from `/proc/<pid>/task/*/stat`):

| Run | Feeder | Indexing (2 writers) | Merges | Docstore compression | In all |
|---|---|---|---|---|---|
| 4 cores, 4 searches, yield 50 ms | 153 s | 157 s | 25 s | 20 s | 1.18 of 4 cores over 300 s |
| 4 cores, no search | 180 s | 191 s | 27 s | 20 s | 2.03 of 4 cores over 206 s |
| 2 cores, 2 searches, yield 50 ms | 158 s | 163 s | 26 s | 21 s | 0.96 of 2 cores over 383 s |

- **The 2-core case (runner's check).** Pinned to two cores (`taskset -c 0,1`) with 2 search threads:
  - **During the rebuild:** 2,611 docs/s; 466 searches/s; p50 2.8 ms, p95 13.1 ms.
  - **The same searches after the swap, with no rebuild running:** 1,004 searches/s; p50 1.5 ms, p95 5.6 ms.
  - **Against the runner's line:** p95 under a rebuild is 2.3× the no-rebuild p95, under 3×, so nothing more is added.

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
- **The yield's cost is accepted** (the runner, 2026-12-18Z).
- **Against r4:** r4 rebuilt at 2,277.8 docs/s at 10M on an i5-7400, so it isn't the same scale. The 50M rebuild on testerbox gives the like-for-like rate and the merge-bounded peaks.

## The old index after the swap (goal 3)
- **No change:** `wait_released` already deletes the old index as soon as nothing holds it: no lease and no query in flight. Only a holder that isn't a lease waits out the lease limit (`max_age`, 3600 s) plus `RELEASE_SLACK` (60 s).
- **The test:** `with_nothing_holding_it_the_old_index_goes_right_after_the_swap` proves it with no lease held, waiting on the condition with a 60 s deadline.
- **r4's kept old index is inside the design bound.** r4 looked 600 s after the swap and found v5-t1 still there.
  - **Why it was still there:** the driver's paged searches take leases, which live `ttl` (600 s) after their last use. The sweeper drops them within 1.25 × `ttl`.
  - **When it goes:** the clean-up deletes any older complete version once the new one is complete (`clean_once`), so v5-t1 goes once those leases lapse, at most `max_age` + 60 s after the swap.
  - **No change is needed.**

## File-backed growth while idle (goal 4)
**What reads the index after the swap is the new live writer's first purge pass: expected, and reclaimable page cache. Nothing changes.**
- **The search crate alone** (`mem-rebuild` with `IDLE_S=600`, 1M with file lists): file-backed memory stays at 16 MB, none of it dirty, for the 600 s after the swap.
- **The server** (`serve` on the same fixture; the child's smaps by mapped path, every 30 s after the swap):

| Seconds after the swap | Index files | Store | Hot columns | Other files | Dirty (all files) |
|---|---|---|---|---|---|
| 0–270 | 1–2 MB | 1–2 MB | 0 | 36 MB | 1 MB |
| 300 | 25 MB | 1 MB | 0 | 36 MB | 1 MB |
| 330–600 | 372 MB | 1 MB | 0 | 36 MB | 1 MB |

- **What reads it:** the step at 300 s is the live writer's first purge pass (`FIRST_PURGE_AFTER`, 300 s after the writer opens, which for the new live writer is the swap).
  - **Why it reads the whole index:** a writer doesn't know across an open which segments hold removed torrents, so it queues every segment with deleted documents (`Side::new`). Its rewrites read them through the mmap, then the segment files are read again as the readers reload.
  - **Why the pages are reclaimable:** they are clean, so the kernel takes them back under memory pressure without writing anything.
- **For r4,** the same pass at 10M is the likely cause of file-backed memory growing from 1.90 GB at 60 s to 3.03 GB at 600 s (inferred from this 1M run, not measured there). That sits beside the anon line (243 MB), as the G-rebuild-10M results already read it (anon plus shmem against the 1 GB line).
- **What could change it:** recording which segments hold removed torrents across a writer's open would make the first pass smaller. That is an on-disk change outside this slice; I'm noting it, not proposing it.

## Calls for the runner (§2.19 flag)
- **One merge thread per build writer.** It bounds the build's merging at about 0.72 GB, as well as freeing CPU.
- **Each rebuild step waits up to 50 ms while a search runs.**
- **The cores − 1 budget is met structurally,** with no permit pool (the runner's ruling). On 2 cores, search p95 is 2.3× its no-rebuild figure.
- **The 50M figures come from testerbox.** The 50M rebuild there gives the rate and peaks at scale; these are 1M figures.
