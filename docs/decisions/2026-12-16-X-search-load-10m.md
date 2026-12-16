# X-search-load-10m decisions

Search p95 under concurrent load at 10M on 4 cores. G-import-10M's R3b run on testerbox put two rows over their lines, both CPU-bound: keyword p95 at 4 clients (57.7 ms warm, line 30) and the file clause at 4 clients (230.9 ms warm, line 150) (`docs/decisions/2026-12-16-G-import-10M-r3b-results.md`). The runner ruled at step 0 (2026-12-16Z): options A, B and D together, in `crates/search/**` and `bench/**`. No index format, schema or tokenizer change.

## What step 0 found
- **The local stand-in:** `bench/examples/search-load.rs`. It runs the API's router in process with R3b's query mix (`smoke.py`'s `queries`, from a seeded sample of 1M stored names), N concurrent clients, under `taskset -c 0-3`. Its synthetic 10M corpus has 18 % of torrents with a file list and the rest stored as `no_info` imports (no files, `FILES_PARTIAL`), as Bitmagnet's were; it ends in 8 index segments.
- **It reproduced R3b's shape:** the file clause over its line at 4 clients (300.5 ms p95), and every class slower under contention. Its absolute keyword figures are lower than testerbox's.
- **The miss is one shape:** `file:(ext:flac size:>50MB) <common>` (p95 302 ms at 4 clients); `file:(<mid>)` has a p50 of 13 ms.
- **73 % of all process CPU at 4 clients was the id join** (`files::IdsWeight::matches`): reading every torrent document's `id` and testing it against the clause's torrent ids.
  - It was kept per weight. A search's count passes and its page each build a weight, so one search repeated the 10M-document read: 56 % of CPU under the count, 17 % under the page.
  - So this was repeated work, not parallel overhead. Tantivy's one 4-thread pool per index does run a large query's tasks first, but the waste dominated.

## What changed
- **A. One search joins each segment once** (`files::IdsQuery`). The query holds the per-segment document sets (`filter::SegmentSets`), shared by every weight built from it: counts, estimates and pages. The compiled query belongs to one searcher, so its sets match the segments it reads.
- **B. Joins are kept across searches** (`files::DocSetCache`, `files/docs.rs`). The key is:
  - the id set's parts, by allocation. These are the file-set cache's per-file-segment sets, shared by searches of one clause on one file-index snapshot. The entry holds them, so an allocation can't be reused while the key lives. Equal parts are the same ids, so a hit is never stale; a set built afresh only misses.
  - each torrent segment's id, delete opstamp and deleted count.
- **B's budget:**
  - 8 MB of its own (`DOC_CACHE_BYTES`), apart from the file-set cache's.
  - A segment's documents are charged as kept: a sorted list (4 bytes a document) when that's smaller than a bitset over the segment (an eighth of a byte a document), else the bitset. The held parts and a fixed overhead per entry and per segment are charged too.
  - Least recently used out first; an entry larger than the whole budget isn't kept.
  - Emptied by `SearchIndex::clear_cache`. `with_doc_cache_budget(0)` keeps nothing, for benchmarks.
- **D. A sparse segment looks its ids up** (`docs::sparse_docs`):
  - Only the ids inside the segment's `id` column range (its least and greatest) are looked up, in the indexed `id` field's postings. That's taken when those ids × `SPARSE_RATIO` (16) are fewer than the segment's documents.
  - A set of more than 2^20 ids, or a segment whose `id` field isn't indexed, keeps the scan.
  - Both paths mark the same documents, deleted ones included, as the scan always did; the scorer's caller skips those.
- **Why 16** (runner: from measurements):
  - On one segment of 1.25M torrents the scan took 5.6 ms (about 4.5 ns a document). The lookup took 1.7 ms for R3b's ~12.5k-id clause, about 140 ns an id, which puts break-even near 30 documents an id.
  - Ratios of 4, 8, 16, 32 and 64 gave the same results on R3b's mix within noise (file p95 at 4 clients 92–96 ms with the cache off, against 187 ms without the lookup): its sets are about 100 documents an id on the large segments.
  - 16 leaves a margin under the break-even for colder term dictionaries.

## Before and after
search-load on the synthetic 10M corpus, 4 cores (`taskset -c 0-3`), warm: a warm-up pass over every query, then 60 s per phase. "Before" is `main` at `d9d2a470`, built and run with the same harness in the same session. p95 in ms, 1 client / 4 clients.

| Class | Before | After, R3b's mix | After, cache off | Before, first seen | After, first seen |
|---|---|---|---|---|---|
| keyword | 4.3 / 15.6 | 5.0 / 11.8 | 4.9 / 9.9 | 4.1 / 15.7 | 4.6 / 11.4 |
| file clause | 102.1 / **202.8** | 35.0 / 70.3 | 40.3 / 80.3 | 119.2 / **308.9** | 54.0 / **203.0** |
| `file:(ext:flac size:>50MB) <common>` | 104.0 / 211.1 | 38.2 / 75.4 | 42.1 / 85.2 | 120.8 / 332.0 | 56.7 / 218.7 |
| `file:(<mid>)` | 1.0 / 52.7 | 1.1 / 13.6 | 1.0 / 16.1 | 3.3 / 81.5 | 3.6 / 62.5 |
| common | 8.2 / 11.8 | 7.2 / 13.0 | 7.2 / 11.6 | 7.8 / 13.6 | 7.4 / 13.9 |
| field | 4.0 / 8.9 | 4.4 / 11.5 | 4.1 / 9.7 | 3.6 / 10.0 | 4.1 / 10.0 |
| rare | 1.5 / 30.6 | 1.5 / 8.8 | 1.5 / 8.4 | 1.4 / 28.8 | 1.5 / 8.8 |
| Throughput, q/s | 72.7 / 140.6 | 177.7 / 337.6 | 157.0 / 318.3 | 61.2 / 95.9 | 117.3 / 146.6 |

- **"Cache off"** keeps no join across searches (B off). The file-set cache, the file index's per-clause torrent ids (pre-existing), stays on. This is the figure for a clause other searches haven't joined yet.
- **"First seen"** empties every in-process cache before each search: the result cache, the file-set cache and B. Every search then also runs its clauses on the file index.
- **Run-to-run spread is wide on this machine.** The step-0 baseline of the same `main` gave 133.9 / 300.5 ms for the file clause. The table's columns are one session's.
- **1 client, every class (the brief's 5 % rule):** paired runs, `main` and this branch alternately, three of each at 40 s. Median p95 in ms, before → after:
  - keyword 4.4 → 3.9
  - file clause 102.9 → 28.0
  - common 9.3 → 4.9
  - field 4.2 → 3.6
  - rare 1.6 → 1.2
  - `file:(<mid>)` 1.0 → 0.9
  - No class is slower.
- **At 4 clients, field and common are 1–3 ms higher with R3b's mix,** within their lines: the server answers 2.4 times as many queries a second, so more run at once.

## Not changed
- **Results, counts and order:** the same sets, found fewer times and by a second path. A property test compares the lookup, the scan, and the cached and uncached joins over random sets, segments and deletes (`files/docs/tests.rs`). The file-clause golden and property tests are unchanged.
- **The search's parallelism:** `SEARCH_THREADS` and the API's `SEARCH_SLOTS` are unchanged. Fair scheduling between queries (option C) goes to a later slice, only if testerbox's re-measure still shows contention (runner).

## For the re-measure
- **On testerbox, after merge:** the R3b driver's warm phases (runner). R3b's mix repeats `file:(ext:flac size:>50MB)` in half its file queries, so its warm figures include B's cross-search hits; the cache-off column above is the figure without them.
- **First seen is still over 150 ms at 4 clients here** (203.0 ms, from 308.9). What's left is the file-index pass for a clause the file-set cache doesn't hold, which this slice didn't change. If testerbox shows it matters, it's the next file-clause slice.
