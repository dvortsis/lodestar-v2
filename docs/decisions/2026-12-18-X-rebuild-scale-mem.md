# X-rebuild-scale-mem decisions

Part A of X-rebuild-scale (runner brief `briefs/X-rebuild-scale.md`): where the search rebuild's anonymous memory goes, why G-rebuild-10M r4 peaked at 2,938 MB anon at 10M, and what that projects for 50M. This part adds measurement tools only. No product code changes (runner, 2026-12-18Z). Part B (`slice/X-rebuild-scale-cpu`) caps the rebuild's threads.

## Tools
- **`bench/examples/mem-rebuild.rs`** runs `Serving::open_or_rebuild` on a copy of a data folder with the server's search settings (`search.heap_mib` 256) and prints one CSV row a second. Options:
  - `REPLAY=N` logs `reindex_log` entries during the build, N a second, as enrichment does.
  - `SEARCH=N` runs N threads of G-rebuild-10M's query mix (`smoke.py` `queries`) on whichever index serves.
  - `STOP_AT=N` stops after N torrents.
  - The `dhat-heap` feature runs it under dhat.
- **`bench/examples/mem-merge-all.rs`** merges a built index's segments in one merge with one thread and reports the anonymous memory the merge adds.
- **Measure with the release allocator.** Use the bench's `mimalloc-override` feature or a musl build, never a plain glibc build:
  - **Release Linux builds:** static musl with mimalloc's `override` (X-mimalloc-override), so SQLite allocates from mimalloc too.
  - **A glibc dev build:** SQLite allocates from glibc's malloc, which spreads across up to 8 × cores per-thread arenas. At 1M those arenas held 168 MB and kept growing. With `MALLOC_ARENA_MAX=1` the peak fell from 333 to 191 MB at 700k torrents.
  - **Which earlier numbers it affects:** step 0's first figures, a 521 MB server peak and 582 MB in the harness, are this artifact. G-rebuild-10M's numbers came from the Docker (musl) image and are unaffected.
  - **Hardening:** none. Nothing we ship links glibc's allocator for SQLite.

## Builds compared
- **main:** `origin/main` at 6f66c2ae plus this branch's harness.
- **r4:** be13fe8fe07011b83aac3f8214bd95c331de2861, the commit G-rebuild-10M r4 ran. It predates X-delete-weight-lite (#1540).
- **How both were built:** `--features mimalloc-override`, release, on a 4-core, 16 GB container.

## Fixtures
- **Sparse:** 1,000,000 torrents with 82 % having no file list. This is the step-0 fixture.
- **Files:** 1,000,000 torrents, every one with a file list: 10,508,521 file documents, a median of about 8 files.
- **How both were made:** `gen_magnetico.py`, then a v0.5.1 Bitmagnet import and drain to store v5, then main's migration.

## Results
**Anonymous peak during the 1M rebuild (MB) and seconds to the swap, files fixture.** Replay is 5,000 entries/s; search is 4 threads.

| Build | None | Replay | Search | Both |
|---|---|---|---|---|
| main | 318 (177 s) | 290 (373 s) | 483 (228 s) | 416 (490 s) |
| r4 | 343 (219 s) | 426 (426 s) | 430 (361 s) | 399 (548 s) |

- **Per-torrent growth at 1M is small.** For main with no load, the peaks by quarter of the build are 216, 277, 245 and 303 MB. On the sparse fixture with replay they are 158, 168, 210, 207 and 216 MB (by 250k up to 1M, 13 B per torrent over the last half).
- **Search load adds 100–170 MB,** mostly mimalloc pages kept per search thread. That doesn't grow with the corpus.
- **r4's delete target adds about 130 MB under replay** (426 vs 290). #1540 removed it.
- **The live Rust heap is small.** Under dhat on the sparse fixture with replay, the heap ran 40–68 MB to 300k, a sawtooth at the 50,000-doc commits.

**One merge's added anonymous memory, files fixture's built index (`mem-merge-all`, one thread):**

| Index | Docs merged | Segments | Added | Seconds |
|---|---|---|---|---|
| torrents | 600,000 | 5 | 37 MB | 10.7 |
| torrents | 1,000,000 | 6 | 49 MB | 18.2 |
| files | 10,508,521 | 6 | 227 MB | 13.4 |

- **A merge holds memory in proportion to its input.** That is about 50 B per torrent doc (slightly less as merges grow) and about 22 B per file doc.
- **The production policy caps a merge's input.** It merges no segment past `POLICY_MAX_DOCS` (10M documents) on either index. So one merge holds at most about 0.5 GB on the torrents index and about 0.22 GB on the files index.
- **Merges are the part that grows between 1M and 10M.** At 1M every merge is small. Each build writer runs tantivy's default 4 merge threads, so up to 4 large merges at once per writer, plus the live writer's.

## Reconciling r4 at 10M
- **r4's peak:** 2,938 MB anon during the build.
- **Base:** about 0.3 GB, the 1M peak with no load. That is the writers' arenas, readers and the follow.
- **Search:** about 0.17 GB.
- **r4's delete target:** at least 0.13 GB.
- **Merges:** the remaining about 2.3 GB.
- **Why merges are the plausible cause.** Several concurrent multi-million-document merges fit that remainder. The worst case is 4 × 0.5 GB on torrents plus 4 × 0.22 GB on files, about 2.9 GB.
- **This is inferred, not measured at 10M.** The 50M rebuild on testerbox tests it with per-phase peaks:
  - **If merges are the cause:** the build phase's anon peak tracks merges of segments with millions of documents, and it falls back between them. After Part B it stays under about 1.5 GB.
  - **Base and search load:** about 0.5 GB together, flat across phases.
  - **If anon instead grows steadily with torrents built,** at about 300 B per torrent, then something other than merges grows, and this attribution is wrong.

## 50M projection (anon, during the rebuild)
**Merges cap per merge, not per corpus, so the total stops growing once merges reach `POLICY_MAX_DOCS`.**

| Component | Today | After Part B |
|---|---|---|
| Base (arenas, readers, follow) | 0.3 GB | 0.3 GB |
| Search load (4 threads) | 0.17 GB | 0.17 GB |
| Deletes (main, #1540) | small | small |
| Build merges | ≤ 4 × 0.5 + 4 × 0.22 ≈ 2.9 GB | ≤ 0.5 + 0.22 = 0.72 GB |
| Live writer's merges | small segments | small segments |
| **Total** | **about 3.5 GB** | **about 1.2–1.5 GB** |

- **Today it fits the 4 GB target without margin.** After Part B, one merge thread per build writer (runner, 2026-12-18Z), it fits with margin.
- **Method.** Each component is measured at 1M. Merges are scaled linearly to the 10M input cap, which is conservative because merge memory grew sublinearly from 600k to 1M. Concurrency is from the writers' merge-thread counts.
- **Not measured above 1M here.** A 2M Bitmagnet fixture imported about 4× slower than 1M and was dropped. The runner chose r4's 10M as the second point.

## Calls for the runner (§2.19 flag)
- **Part A makes no product change.** The release build is already on mimalloc for SQLite. The glibc artifact affects measurement only.
- **Memory sheets use the release allocator.** A memory sheet run from source uses `--features mimalloc-override` or a musl build.
