# X-rejudge-parallel: the stored-torrent re-judge reads and judges on parallel readers

Runner brief, 2026-12-18. Opus, core, concurrency-heavy. Slot 4.

## Why
`crates/pipeline/src/core_rejudge.rs` re-judges every stored torrent in batches on the writer (`Writer::rejudge_core`, `BATCH_TIME` 250 ms, the store taken out of the writer for each batch). Measured on main at 1M single-file torrents, one thread: rows + files about 6.5 µs/row, classify + judge about 25 µs/row, so about 26 min at 50M, longer with multi-file torrents. X-pack-switch-prompt-b (slot 3, in progress) puts a strict serving gate on the library while that pass runs after a core switch-on or a CSX-5 removal, so the pass length is how long the library is partly out of service. Make the read + classify + judge part parallel and off the writer; keep every write (holds, totals, pass state) on the writer.

## Shape (propose in step 0; this is the runner's starting point)
- N worker threads, N = min(4, cpus − 1), at least 1, each on its own `Store::open_reader` connection, claiming id chunks in order. They read the row and file list (`FILES_BOUND`), classify, and judge with the engine snapshot the pass started with.
- Results go back to the writer, which commits them in id order per batch, with the same hold, breaker (`BREAKER_ROWS`, `Stall`) and totals rules as today.
- **The pass's progress (`after`) must stay "every id at or below it is judged and committed".** Slot 3's gate serves a row in phase 2 only when `row.id <= after`. Out-of-order completion must never move `after` past an uncommitted chunk.
- A filter change mid-pass restarts or invalidates in-flight results the way the pass does today (an engine version or generation check before commit).
- Yield to search under load the way #1558's rebuild does.
- Snapshot consistency: a row written after a worker read it must still end up judged on its current content (today a write re-enters through ingest; say how that holds with readers).
- Measure at 1M with 1, 2 and 4 threads (single-file and 50-file torrents) and report the 50M projection.

## Slice
- **Branch:** `slice/X-rejudge-parallel`. **PR title:** `X-rejudge-parallel: <title>`.
- **Owns:** `crates/pipeline/src/core_rejudge.rs` and `core_rejudge/tests/**`, `Writer::rejudge_core` in `crates/pipeline/src/writer.rs`, a decisions file. **Not** `crates/store/src/filter.rs` or `Store::serves` (slot 3 owns them for B1); if you need a store change, ask first. If the user-rule re-judge ("the re-judge of every stored torrent" after a rule change) shares this walker, say so in step 0 and the runner decides whether it's in scope.
- **Step 0:** the plan, how `after` stays sound, the snapshot argument, the 1M measurements, owns, size. No code before the ruling.
- **Tests:** results identical to the single-threaded pass (holds, totals, stalls) on a mixed store; `after` never passes an uncommitted id (a test hook that delays one chunk); a mid-pass filter change; a reader that fails; no fixed sleeps.
- **Bar:** `runner/standards.md`. fmt, clippy `-D warnings`, tests for every crate touched; a fresh self-review.
- **Process:** `.claude/skills/steward/SKILL.md`. `ready-local` before the first push, then `ready <PR> <full sha>`. The runner merges.
