# X-rejudge-parallel decisions

The core re-judge's first two phases now read and judge stored torrents on reader threads, off the writer. Every write stays on the writer, in id order, made by the same code as before. The runner approved the plan at step 0 (2026-12-18Z) and set the conditions below; B1 (X-pack-switch-prompt-b, #1564) merged first, and this builds on it.

## What the code does
- **The pool** (`core_rejudge::Prefetch`, `crates/pipeline/src/core_rejudge/parallel.rs`) is owned by the writer's `CoreSweep`.
  - **Readers:** one fewer than the machine's cores, at most 4 (`MAX_READERS`), at least 1. Each opens its own read-only connection (`Store::open_reader`).
  - **When it runs:** phases 1 and 2 only, on a store on disk. It starts once a batch has shown a pass under way, and only when the pass in the store (`core_rejudge_due`) is in one of those phases, so it isn't started and stopped for a retry, a wait for the engine or a failed batch. The stalled-range retries (`RETRY_PHASE`), a pass going one torrent at a time after failures, and a store in memory stay serial, as today.
  - **When it stops:** at the end of phase 2, at the writer's stop (before the checkpoint), and while the pass goes one at a time. It runs on through a wait for the engine and a store error, which the next batch tries again. A start after a stop puts it back from where the pass stands.
- **Chunks.** A reader claims the next 2,048 ids (`CHUNK`, eight of the writer's 256-id batches) after the last one claimed.
  - **The claim** is made under the pool's lock, so chunks are claimed in id order. It reads the rules' generation (`class_gen`), then the `reindex_log` head: the chunk's snapshot. Each is read on its own; no transaction is held.
  - **Short read transactions (runner ruling, 2026-12-19Z, after the fresh review on b019f817).** A reader reads its rows in groups, each in one read transaction ended after 25 ms (`READ_SLICE`) or 1,024 rows, whichever comes first. Only then does it judge them, with no transaction open.
    - **Why:** the WAL scrub after a delete (`scrub_wal`, run after a commit that holds torrents and by the hourly purge) waits 100 ms (`SCRUB_WAIT`) for every reader to be done with the WAL. The first build held one transaction per chunk, about 280 ms for 50-file torrents, back to back across the readers: the reviewer's model had none of 40 scrubs succeed. A held torrent's deleted frames would have stayed in the WAL for the whole pass, against the owner's decision that deleted data is overwritten, and each failed scrub stalled the writer 100 ms.
    - **The split:** the serial pass's per-torrent code is now two steps, `read_row` (every store read of a judgment) and `judge_read` (no store read), with `judge_row` calling both. Readers use the two apart; the serial pass is unchanged.
    - **Staleness stays covered:** every row is read after the claim read the head. A write committed after that read logs its torrent past the head, in the same transaction, so the writer judges it again; one committed before it is what the reader reads. A rules change moves the generation, and the batch is rejected.
    - **The WAL resets during a pooled pass:** with no reader holding a transaction longer than the scrub waits, the scrub's TRUNCATE checkpoint succeeds. `the_readers_leave_the_wal_scrub_room_to_run` checks it: with readers judging slowly (15 ms a torrent) and reading on, a held torrent's name is gone from the WAL as soon as its batch commits. Judged inside one transaction per chunk, as before, the same test fails.
    - **Every user of the pool keeps to this,** X-pack-switch-scan-c's reuse included; the module doc says so.
  - **Judging:** every row as the serial pass judges it, `catch_unwind` included, for the read and for the judgment.
  - **Read time:** a chunk of 50-file torrents takes about 140 ms to read (67.7 µs a row, measured at step 0) and about as long again to judge, spread over about six read transactions.
- **The claim window.** A reader claims only while fewer than 2·N chunks are claimed and not yet committed (N readers). Otherwise it waits on the writer's commit signal. Tested: with one chunk held at a barrier, two readers claim four chunks, judge the three past it, and stop.
- **In order.** The writer takes only the chunk that starts where the pass stands (`after`).
  - **One batch per call,** in batches of the writer's 256, each written by the same `commit` as the serial pass. That covers the breaker, B1's `put_aside_under_gate` and the stall before `after` moves, then `set_core_rejudge`, which raises B1's gate mark.
  - **So the breaker trips where it did,** over the same 256-id batches. A 2,048-id batch would hold most of a run of damaged rows where the serial pass keeps it as a stall.
  - **One difference:** a serial batch also ends at `BATCH_TIME` (250 ms), so on a slow store its batches can be shorter than 256 and the breaker counts over fewer rows. A pooled batch is always 256, since its rows were judged off the writer.
  - **A chunk judged early waits;** one late holds the pass where it is. A batch whose chunk isn't judged yet writes nothing: the writer waits up to 50 ms (`WAIT`), then does its other work.
  - **A batch that only waited is neither a success nor a failure** (`CoreRejudged::waited`, second fresh review). The writer leaves its failures in a row and their wait as they were, so a store that keeps failing commits still sends the pass one torrent at a time, with the readers stopped, as the serial pass does. Before, the wait after each failure counted as a success and reset the count: the error was logged every 5 s for good. Tested with commits made to fail under the readers.
  - **A lost chunk:** one the writer has waited 30 s for (`LOST`, a reader stuck on one torrent) is judged by the writer itself, and the readers start again from where the pass stands. It counts as a failed chunk. Each restart starts the wait afresh, so a chunk claimed again isn't lost at once. Tested with a reader held at a barrier.
  - **A chunk from before a restart is never committed.** A reader still judging when the pool restarts posts for a round the pool has left, and its result is dropped. Each chunk also carries the pass it was judged for (start, epoch, phase), and the writer refuses one that doesn't match, restarting and judging that batch itself. Either check alone keeps a first-phase chunk, whose second-phase torrents are marked as left, out of the second phase. Tested with a reader held through the end of the first phase; removing the round check fails it, and so does removing both checks.
- **Changed since read.** Before each batch, the writer reads the `reindex_log` entries past what it has looked at for that chunk. A row among them is judged again on the writer, as it reads now, before the batch commits.
  - **The rules:** a correction moves `class_gen`, so the batch is rejected as the serial one is. The pool then starts again from where the pass stands.
  - **Entries gone:** if entries past the chunk's head may be gone (`reindex_pruned_through` above what was read), every row left in the chunk is judged on the writer.
  - **The writes that count:** every write to what a judgment reads is listed, with how it reaches a chunk read before it, and the list is checked against the source (`every_write_a_judgment_reads_reaches_a_chunk_read_before_it`).
    - **Where:** the non-test code of every crate, since `Store::connection()` is public. Test modules are skipped by their span, and test-only files by their parent's declaration.
    - **What:** `UPDATE [OR …]`, `INSERT [OR …] INTO` (an upsert included), `REPLACE INTO` and `DELETE FROM` on `torrents`, `torrent_files`, `swarm_pairs` and `class_corrections`, in any spacing. An update of `torrents` counts unless it sets only columns no judgment reads (`NEVER_READ`, an allowlist), so a new column counts by default.
    - **Logging:** an entry listed as logging must log the torrent after its write, in the same function: a `log_reindex` call, or a log insert run after it (prepared before or not). Whether it's the same transaction is the reviewer's to check; the test can't see transactions.
    - **Failing:** a new write fails the test until it's listed, and a listed write that stops logging fails it too (mutation-checked).
- **The pool keeps the log from being pruned under it** (a refinement found while building it; the runner was told at 2026-12-19Z).
  - **Why:** the live index prunes `reindex_log` on every commit, and the re-judge logs an entry for every row it refiles. A chunk can wait about a second in the window at 50 files, so the "entries gone" fallback would have run for most chunks.
  - **How:** the writer records the oldest head of a chunk not yet committed as a reindex reader, `reindex_reader:core_rejudge` (`READER_KEY`), with `Store::set_setting_i64`. The floor already takes the lowest of every `reindex_reader:*` key, so there's no store change.
  - **Ordering:** a restart writes the record (the log's head) before any reader claims. Heads are recorded under the claim lock, and the record is raised, never lowered, as chunks commit.
  - **Removed:** when the pool stops, when the pass ends, and whenever a batch runs with no pool (a start, a pass going one at a time, readers turned off), so a crash can't hold the floor for good.
- **Falling back** to the serial pass for one batch, with the pool restarted from where the pass stands:
  - a chunk judged by an engine since reloaded, whether the reload came before the writer took it or part way through it (tested with today's core and a reload that changes what's held; each check mutation-checked);
  - a lost chunk;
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
| 100,000 (half with 3,000-character names), first build | 25.2 s | 8.1 s (3 readers) | ×3.1 |
| The same, short read transactions | 32.1 s | 8.6 s | ×3.7 |
| The same, again | 29.3 s | 9.1 s | ×3.2 |

- **Machine:** 4 cores, release build (`pooled_rate`, ignored, run by hand). The machine is shared, so serial runs varied by a quarter.
- **Short transactions cost little:** with groups capped at 128 rows the pooled run took 10.6 s (against 26.8 s serial); at 1,024 rows, where the 25 ms cap decides, about 9 s. Each group commits its read transaction, and fewer of them is cheaper.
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
- **Compression dictionaries:** a reader loads the store's dictionaries when it opens. A torrent written with a dictionary added since won't read there; its chunk fails and the writer judges it, and three such chunks turn the pool off.
- **The record bypasses `reindex_prune::set`'s debug check** (that a reader has a `LogStatus` pin), since the writer writes it with `set_setting_i64`. It's tied to the follow-up below.
- **`Other::of` runs twice** for a torrent the first two phases judge: once to choose its phase (in the read step) and once to judge it. It's cheap except for a torrent with a legacy encoding.
- **The record is removed best-effort.** A failed removal leaves the floor held until the next batch with no pool, or the next start.
- **The floor gauges don't name the pool.** `LogStatus` (`crates/store/src/reindex_prune.rs`) has pins for `live` and `rebuild` only. While the pool holds the floor, the gauges show it held with no holder named. Adding a `core_rejudge` pin, and the gauge for it, is outside this slice's files (runner, 2026-12-19Z). Follow-up: X-pending-parallel, which adds the pool's second reader record and names both holders together.
