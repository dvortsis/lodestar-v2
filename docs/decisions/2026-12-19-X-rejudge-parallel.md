# X-rejudge-parallel decisions

The core re-judge's first two phases now read and judge stored torrents on reader threads, off the writer. Every write stays on the writer, in id order, made by the same code as before. The runner approved the plan at step 0 (2026-12-18Z) and set the conditions below; B1 (X-pack-switch-prompt-b, #1564) merged first, and this builds on it.

## What the code does
- **The pool** (`core_rejudge::Prefetch`, `crates/pipeline/src/core_rejudge/parallel.rs`) is owned by the writer's `CoreSweep`.
  - **Readers:** one fewer than the machine's cores, at most 4 (`MAX_READERS`), at least 1. Each opens its own read-only connection (`Store::open_reader`).
  - **When it runs:** phases 1 and 2 only, on a store on disk. It starts once a batch has shown a pass under way, not at every start. The stalled-range retries (`RETRY_PHASE`), a pass going one torrent at a time after failures, and a store in memory stay serial, as today.
  - **When it stops:** at the end of phase 2, on a store error, at the writer's stop (before the checkpoint), and while the pass goes one at a time. A start after a stop puts it back from where the pass stands.
- **Chunks.** A reader claims the next 2,048 ids (`CHUNK`, eight of the writer's 256-id batches) after the last one claimed.
  - **One read transaction per chunk:** begun at the claim, under the pool's lock, so chunks are claimed in id order. It first reads the rules' generation (`class_gen`) and the `reindex_log` head: the chunk's snapshot.
  - **Judging:** every row as the serial pass judges it (`judge_one`, which is the serial pass's per-torrent code, `catch_unwind` included).
  - **The transaction ends before the result goes back,** so no reader keeps the WAL pinned while it waits.
  - **Read time:** a chunk of 50-file torrents takes about 140 ms to read (67.7 µs a row, measured at step 0) and about as long again to judge.
- **The claim window.** A reader claims only while fewer than 2·N chunks are claimed and not yet committed (N readers). Otherwise it waits on the writer's commit signal. Tested: with one chunk held at a barrier, two readers claim four chunks, judge the three past it, and stop.
- **In order.** The writer takes only the chunk that starts where the pass stands (`after`).
  - **One batch per call,** in batches of the writer's 256, each written by the same `commit` as the serial pass. That covers the breaker, B1's `put_aside_under_gate` and the stall before `after` moves, then `set_core_rejudge`, which raises B1's gate mark.
  - **So the breaker trips where it did,** over the same 256-id batches. A 2,048-id batch would hold most of a run of damaged rows where the serial pass keeps it as a stall.
  - **One difference:** a serial batch also ends at `BATCH_TIME` (250 ms), so on a slow store its batches can be shorter than 256 and the breaker counts over fewer rows. A pooled batch is always 256, since its rows were judged off the writer.
  - **A chunk judged early waits;** one late or lost holds the pass where it is. A batch whose chunk isn't judged yet writes nothing: the writer waits up to 50 ms (`WAIT`), then does its other work.
- **Changed since read.** Before each batch, the writer reads the `reindex_log` entries past what it has looked at for that chunk. A row among them is judged again on the writer, as it reads now, before the batch commits.
  - **The rules:** a correction moves `class_gen`, so the batch is rejected as the serial one is. The pool then starts again from where the pass stands.
  - **Entries gone:** if entries past the chunk's head may be gone (`reindex_pruned_through` above what was read), every row left in the chunk is judged on the writer.
  - **The writes that count:** every store write to what a judgment reads is listed, with how it reaches a chunk read before it. The list is checked against the store crate's source (`every_write_a_judgment_reads_reaches_a_chunk_read_before_it`). A new write fails the test until it's listed, and a listed write that stops logging fails it too.
- **The pool keeps the log from being pruned under it** (a refinement found while building it; the runner was told at 2026-12-19Z).
  - **Why:** the live index prunes `reindex_log` on every commit, and the re-judge logs an entry for every row it refiles. A chunk can wait about a second in the window at 50 files, so the "entries gone" fallback would have run for most chunks.
  - **How:** the writer records the oldest head of a chunk not yet committed as a reindex reader, `reindex_reader:core_rejudge` (`READER_KEY`), with `Store::set_setting_i64`. The floor already takes the lowest of every `reindex_reader:*` key, so there's no store change.
  - **Ordering:** a restart writes the record (the log's head) before any reader claims. Heads are recorded under the claim lock, and the record is raised, never lowered, as chunks commit.
  - **Removed:** when the pool stops, when the pass ends, and whenever a batch runs with no pool (a start, a pass going one at a time, readers turned off), so a crash can't hold the floor for good.
- **Falling back** to the serial pass for one batch, with the pool restarted from where the pass stands:
  - a chunk judged by an engine since reloaded, whether the reload came before the writer took it or part way through it;
  - a chunk whose read failed (a reader error that isn't one torrent's own);
  - the pass somewhere the pool didn't expect (a rejected batch, an error);
  - the end of a phase.
  - **Turning off:** three failed chunks in a row, or readers that won't open, turn the pool off for the run, and the serial pass judges on.
- **Searches first.** Each reader calls a yield hook before each chunk (`PipelineConfig::rejudge_yield`). The binary wires it to `SEARCHES.yield_to_searches(YIELD_AT_MOST)` (50 ms) in `services.rs`. The pipeline can't call search itself, since search depends on the pipeline.
- **The partner lookup** (`pairs.rs`, runner grant): `Store::swarm_partners`, through `outside()`, uses a `UNION ALL` lookup and drops repeats itself.
  - **Why:** a plain `UNION` builds a temporary table on every call, about five times slower once two or more readers run it.
  - **Unchanged:** the other `UNION` callers (slot 3's and the snapshots') stay as they are.
  - **Tested:** pairs stored both ways round and reversed each come back once.

## Rates
| Rows | Serial | Pooled | Speed-up |
|---|---|---|---|
| 100,000 (half with 3,000-character names) | 25.2 s | 8.1 s (3 readers) | ×3.1 |

- **Machine:** 4 cores, release build (`pooled_rate`, ignored, run by hand).
- **Step 0's 1M runs (prototype, 4 readers):**
  - 1 file a torrent: 53 s down to 7.8 s;
  - 50 files: 194 s down to 40 s.
- **At 50 million torrents, projected:**
  - 1 file: about 43 minutes down to about 6.5;
  - 50 files: about 146 minutes down to about 34.
  - The writer's own share stays at about 1 to 2 minutes.

## Out of scope
- **`judge_pending`** (the re-judge after a list change) stays serial. The pool's id source is a parameter (`Setup::ids`), so a later slice can feed it `list_pending` ids, and slot 3 may share the pool for a parallel pack scan.

## Known limits
- **A pair recorded after a torrent was read** isn't seen by that chunk's judgment. A pair is recorded with the verified row it comes from, and that write logs the row. The other torrent of the pair is judged as it would be if the pair had been recorded just after a serial batch.
- **The record is removed best-effort.** A failed removal leaves the floor held until the next batch with no pool, or the next start.
- **The floor gauges don't name the pool.** `LogStatus` (`crates/store/src/reindex_prune.rs`) has pins for `live` and `rebuild` only. While the pool holds the floor, the gauges show it held with no holder named. Adding a `core_rejudge` pin, and the gauge for it, is outside this slice's files (runner, 2026-12-19Z). Follow-up: X-pending-parallel, which adds the pool's second reader record and names both holders together.
