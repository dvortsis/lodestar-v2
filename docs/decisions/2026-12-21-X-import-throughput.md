# X-import-throughput decisions

G-import-50M measured 403.9 stored torrents/s end to end against the 2,000/s line (IMP-4b). Leg A's write took 33,530 s, on about one core. This slice profiles the import's write leg at a scale this sandbox can run and makes the smallest change that keeps the same rows. The 2,000/s line and the memory budget are unchanged (owner numbers).

**Modules this slice treats as the import pipeline:** `crates/store/src/import.rs` and the driver that feeds it, `crates/sources-importers/src/driver.rs` (and its tests).

## Where the time goes
**How it was measured.** This sandbox: 4 vCPU, 15 GiB, a virtio disk, shared with two other build sessions, so their compiles ran alongside (load 2.5 to 4.5 from them). A release build of `lodestar`, `lodestar import start` with the server stopped, sampled every second from `/proc` (CPU, RSS, I/O). The sources are smoke's generator (`docs/operations/imports/pilots/smoke/gen_magnetico.py`, seed 7):
- **C-like:** about 35 files a torrent, like source C (the generator with its file-count draw moved up, outside the repo);
- **A-like:** the generator as it is, about 10.5 files a torrent, overlapping C by half, so half its records merge.

A temporary build (not committed) timed the driver's steps on its own thread: the read, the prepare, the claims read, the judging, the commit.

| Run | Read | Prepare | Judge | Commit | Wall |
|---|---|---|---|---|---|
| C-like, 400,000 new (14,012,999 files) | 11.97 s | 38.36 s | 74.08 s | 23.10 s | 150.3 s |
| A-like on it, 300,000 (150,000 new, 150,000 merged) | 2.18 s | 5.05 s | 12.44 s | 11.31 s | 32.0 s |
| C-like, store cache 4 MiB (`store.mmap_mib = 4`) | 11.33 s | 41.93 s | 85.93 s | 25.08 s | 166.4 s |
| A-like on it | 3.25 s | 7.94 s | 20.17 s | 14.11 s | 47.1 s |
| A-like, cache 8 MiB, the process capped at 160 MiB (cgroup), page cache dropped | 2.94 s | 7.40 s | 18.75 s | 19.29 s | 50.1 s |

The claims read (no always-adult source set) and the rest of the loop took under 0.3 s in every run.

- **Per stored torrent, the write leg is parse and prepare, judging, and the commit.** Prepare is the file tree's encoding and its zstd compression at the store's level. Judging includes enrichment, and it's the largest step with 35-file lists. The commit is SQLite: the hash lookups, the row inserts, the merge's updates, the WAL writes and the checkpoints with their `fsync`. Indexing isn't in the write leg: the server's drain does it after.
- **Why about one core:** the driver ran its steps one after another for each batch of 500. Prepare and judge run on up to four threads, but the read and the commit run on the writer's thread alone, and the other threads wait for them. The commit's share grows as the store's pages stop fitting in memory: 23.10 of 150.3 s (C-like) and 11.31 of 32.0 s (A-like, half merges) with the store in memory; 19.29 of 50.1 s with the A-like leg reading 963 MiB from disk under the cap. At 50M that share is larger still, so the threads sit idle for most of each batch.
- **A merge costs more of the commit than a new row.** A new row appends: the next id, its file list and its membership. A merge touches pages anywhere in the store: the row's `sources` bit, a `reindex_log` entry (X-import-merge-reindex), a membership row keyed by the stored row's id (and the membership job index), and its quality read. Each changed page is a 16 KiB WAL frame. Leg A's 27.8M merges paid that, and the drain re-indexes each merged row.
- **What RSS grows with:** the importer's own RSS didn't grow with the store here. The page cache is capped by `store.mmap_mib` (256 MiB; `docs/decisions/2026-11-15-X-import-rate-1m.md`), and one or two batches are in flight. Peak RSS was 374 MiB for the 400,000 C-like run with the full cache, and 107 to 116 MiB with an 8 MiB cache. testerbox's 7.3 GiB with swap wasn't reproduced at this scale; nothing here points at the import's write as its source. The drain (`crates/search`) and file-backed pages are the candidates, and they're outside this slice.

## Call: read one batch ahead
- **The next batch is read before a batch commits, then prepared and judged on the other threads while that batch commits on the writer's thread** (`driver.rs`, `run` and `stage`). It's one batch ahead (a bounded queue of one), so memory grows by at most one batch: the adapters cap a batch at 500 parents and 8 MiB.
- **The rows are the same.**
  - There's still one writer: batches commit one at a time, in order, each in its own transaction with its cursor (IMP-1, IMP-4).
  - Preparing and judging read nothing from the store. They use the run's preparers, in turn, and its filter. So a batch judged ahead is judged exactly as it would be after the commit.
  - **With an always-adult source set, nothing is read ahead.** Judging then reads the store (`Store::adult_finders`), and a commit can change what it reads (a hold's tombstone deletes paired unverified items). `Store::adult_finders_read` says when; without such a source it reads nothing and answers 0.
- **Crash safety and stopping are unchanged.**
  - A crash anywhere still replays from the committed cursor. A batch read ahead is in memory only; on a stop, a crash, a pause elsewhere or a refused commit it's dropped and read again on resume.
  - The stop flag, the pilot's limit and the free-space check still run before every batch is committed. Nothing is read ahead of a stop, or of the batch that reaches the limit.
  - When the store reports a batch replayed, the batch read ahead is dropped and the run reads again from the store's cursor.
  - The crash points keep their place between commits. `AfterRead` and `MidBatch` fire for a batch read ahead once the batch before it has committed.
- **One order changes: a source that changes while a batch commits is refused one read later.** Each batch is read from the job's unchanged source, with the adapter's checks, as before. But the batch after the one committing was read before the change, so it commits too, and the read after it is refused. Before, the change was refused at the very next read. No batch read after a change is committed. This refines IMP-4's "the adapter checks it again before every batch" (the check still runs before every read), so it's flagged for the runner.
- **Why not more:** a larger write transaction coalesces only the pages two batches share, and the batch bounds are IMP-2's. More preparer threads don't help a writer-bound leg. Prepare's level and the page size are the store format. See "Left for the runner".

## Measured
The same release binary of this branch, with read-ahead switched off and on by a temporary switch (not committed; off runs the same steps one after another, as main does). C-like 250,000 new (8,740,642 files), then A-like 250,000 on it (125,000 new, 125,000 merged; 2,648,428 files). Wall seconds at the sampler's 1 s resolution, two runs each, in alternating order:

| | C-like, off | C-like, on | A-like, off | A-like, on |
|---|---|---|---|---|
| Store in memory | 60.1, 61.1 | 56.1, 56.1 | 27.0, 27.0 | 24.0, 21.0 |
| Cache 8 MiB, capped at 200 MiB, page cache dropped | 62.1, 62.1 | 55.1, 66.1 | 32.0, 31.0 | 23.1, 25.0 |

- **The merge-heavy leg gains most:** 27.0 s to 21.0–24.0 s in memory, and 31.0–32.0 s to 23.1–25.0 s with the store on disk. That's the leg whose commit share is largest, as at 50M.
- **The C-like leg gains less** (60.1–61.1 s to 56.1 s), because judging and preparing its 35-file lists already kept the four cores busy, shared here with the other sessions' builds. The capped run of 66.1 s came during one of their compiles (172.3 s of CPU against 140.4 s for the same work).
- **Peak RSS didn't grow:** 351 to 370 MiB for the C-like leg and 247 to 258 MiB for the A-like one, off and on.
- **What this doesn't show:** the 50M rate. A writer that's bound by its own I/O stays bound by it. This change lets the other cores work while it runs, instead of after it. testerbox's next measured run is the check.

## Left for the runner
Options, each outside this slice or needing a call:
- **Don't prepare a record that will merge.** A merge drops its prepared file tree, and leg A prepared and dropped 27.8M of them. Skipping that needs a store lookup ahead of the commit, and a record whose stored row is deleted in the same batch then needs preparing in the commit. A driver-and-store change with its own parity test, not a quick one.
- **The merge's page writes** (the `sources` bit, `reindex_log`, membership keyed by stored id, quality). Fewer of them means a different membership key or batching the reindex entries: **store-format changes, so a stop for the owner.**
- **The drain's cost per merged row** (X-import-merge-reindex logs every merge) is `crates/search`'s.
- **A bigger page cache for the offline import** past `store.mmap_mib` is a memory-budget call.

## Tests
`lodestar-sources-importers`, `driver::tests`:
- **`reading_ahead_imports_the_same_as_one_batch_at_a_time`:** two legs, the second merging into the first, through drop, quarantine and flag rules with a sealer, a floor hash, a held name over a stored row, candidates and invalid records. Read ahead, one batch at a time, and with an always-adult source set (which reads nothing ahead), the legs leave the same rows, file trees, enrichment, filter hits, tombstones, quarantine, provenance, counters, findings and cursors. It counts the batches read ahead: four with read-ahead, none otherwise. It fails if a batch read ahead is judged as claimed (`|_| true` in place of `|_| false`).
- **`a_source_written_mid_commit_is_refused_at_the_read_after_the_batch_ahead`:** the order above. A source written after the first commit blocks the job with two batches committed when reading ahead, and one when not.
- **Two tests move their source write to before the first commit** (`changes_between_batches_stop_the_run_truthfully`, `a_job_stopped_elsewhere_at_the_end_is_reported_not_running`), so the change still lands before the next read, as each test means. Their assertions are unchanged.
- **Unchanged and passing:** the crash replay at every fault point, pausing and stopping, no room, the claims tests, and one thread against four.
