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
- **A. One pass over a lease joins each segment once** (`files::IdsQuery`).
  - The query holds the per-segment document sets (`filter::SegmentSets`), shared by every weight a pass builds: the count's several, a page's.
  - The sets depend only on a segment's documents and their ids, which never change for a segment id, so a set is right for any searcher that has the segment, before or after deletes.
  - **They're held for one pass only.** A compiled query lists its file clauses' sets (`files::Joins`), and a lease drops them at the end of each pass (`Compiled::pass`): after taking its count, and after each page, exact count, estimate, collapse pass, facet pass and explain.
    - A lease lives up to an hour, and leases are many, so a lease mustn't keep a bitset over every segment per file clause that no budget counts (self-review finding).
    - The next pass finds the sets in B when it kept them, or joins again.
- **B. Joins are kept across searches** (`files::DocSetCache`, `files/docs.rs`). The key is:
  - the id set's parts, by allocation. These are the file-set cache's per-file-segment sets, shared by searches of one clause on one file-index snapshot. The entry holds them, so an allocation can't be reused while the key lives. Equal parts are the same ids, so a hit is never stale.
  - the torrent segment's id.
- **Not the segment's deletes.** This refines the step-0 ruling, which named the delete opstamp; the runner accepted it after the self-review.
  - Both join paths mark deleted documents too (their callers skip them), so a segment's set is the same before and after a delete.
  - Keyed by deletes, every commit that deletes from a segment (the live indexer's updates, every few seconds under ingest) would miss.
  - The property test asserts hits across deletes and checks the documents against a scan after them.
- **The key changes whenever a clause's ids can** (the runner's condition):
  - The parts come from the file-set cache, keyed by the clause, the file-index segment and that segment's deleted count (`files::torrent_ids`).
  - So a file-index reload that adds a segment (new files), deletes from one (a torrent removed or updated), or merges some gives new parts for the changed segments. New allocations make a new key, and the old entry ages out.
  - A torrent-index reload doesn't change what a kept segment holds: its documents and their ids are fixed. New segments are new keys.
- **A torrent deleted and re-added into a new segment is counted once.** The old segment's kept set still marks its old, deleted document, which a search skips. The property test re-adds the deleted torrents in a new segment between rounds and checks a count and a collected set against the live documents (the runner's condition).
- **Only sets other searches can find are kept:** sets whose every part is also held elsewhere (the file-set cache, or an entry here). A set built for one search alone, for example a part too large for the file-set cache, would take budget for an entry no later search could find.
- **An entry keeps at most 64 segments** (`MAX_SEGS`). Past that, a new segment's documents replace the entry's others, so the segments merges retire don't stay charged while the clause stays in use.
- **B's budget:**
  - 8 MB of its own (`DOC_CACHE_BYTES`), apart from the file-set cache's.
  - A segment's documents are charged as kept: a sorted list (4 bytes a document) when that's smaller than a bitset over the segment (an eighth of a byte a document), else the bitset. The held parts and a fixed overhead per entry and per segment are charged too.
  - Least recently used out first; an entry larger than the whole budget isn't kept.
  - Emptied by `SearchIndex::clear_cache`. `with_doc_cache_budget(0)` keeps nothing, for benchmarks.
  - The same 8 MB in low-resource mode: this build has no low-resource switch for the search caches yet (`bench/README.md`, "`--low-resource`"), and the file-set cache's 8 MB doesn't change with it either.
- **D. A sparse segment looks its ids up** (`docs::sparse_docs`):
  - Only the ids inside the segment's `id` column range (its least and greatest) are looked up, in the indexed `id` field's postings. That's taken when those ids × `SPARSE_RATIO` (16) are fewer than the segment's documents.
  - The ids in range are gathered part by part (`IdPart::in_range`), and gathering stops once there are too many, so a broad set declines cheaply.
  - A segment whose `id` field isn't indexed keeps the scan.
  - Both paths mark the same documents, deleted ones included, as the scan always did; the scorer's caller skips those.
- **Why 16** (runner: from measurements):
  - On one segment of 1.25M torrents the scan took 5.6 ms (about 4.5 ns a document). The lookup took 1.7 ms for R3b's ~12.5k-id clause, about 140 ns an id, which puts break-even near 30 documents an id.
  - Ratios of 4, 8, 16, 32 and 64 gave the same results on R3b's mix within noise: its sets are about 100 documents an id on the large segments. The sweep's own figures, for `file:(ext:flac size:>50MB) <common>` at 4 clients with the cache off, were a p95 of 95.5–101.9 ms, against 187.1 ms without the lookup. It was a separate set of 30 s runs, earlier in the day than the table below, so its figures aren't the table's.
  - 16 leaves a margin under the break-even for colder term dictionaries.

## Before and after
search-load on the synthetic 10M corpus, 4 cores (`taskset -c 0-3`), warm: a warm-up pass over every query, then 60 s per phase. "Before" is `main` at `d9d2a470`, built and run with the same harness, alternating with "after" in one hour, on the final head (with the self-review's fixes). p95 in ms, 1 client / 4 clients.

| Class | Before | After, R3b's mix | After, cache off | Before, first seen | After, first seen |
|---|---|---|---|---|---|
| keyword | 3.5 / 13.3 | 3.4 / 8.6 | 3.5 / 9.1 | 3.8 / 13.3 | 3.5 / 9.4 |
| file clause | 92.2 / **190.2** | 26.4 / 55.5 | 32.0 / 78.1 | 110.3 / **293.7** | 45.3 / **171.1** |
| `file:(ext:flac size:>50MB) <common>` | 92.9 / 200.8 | 27.3 / 59.4 | 33.0 / 82.8 | 111.5 / 311.9 | 46.2 / 184.9 |
| `file:(<mid>)` | 0.7 / 50.8 | 0.7 / 11.1 | 0.7 / 15.6 | 2.8 / 78.3 | 2.6 / 51.1 |
| common | 7.1 / 10.9 | 3.8 / 9.5 | 5.1 / 9.9 | 7.5 / 13.7 | 5.5 / 11.0 |
| field | 2.9 / 8.4 | 2.7 / 8.5 | 2.8 / 8.6 | 3.0 / 9.6 | 2.8 / 8.9 |
| rare | 1.2 / 26.8 | 1.0 / 6.2 | 1.1 / 7.5 | 1.2 / 23.4 | 1.1 / 7.6 |
| Throughput, q/s | 80.6 / 149.6 | 238.1 / 430.1 | 187.6 / 330.0 | 65.9 / 102.1 | 138.4 / 171.8 |

- **"Cache off"** keeps no join across searches (B off). The file-set cache, the file index's per-clause torrent ids (pre-existing), stays on. This is the figure for a clause other searches haven't joined yet.
- **"First seen"** empties every in-process cache before each search: the result cache, the file-set cache and B. Every search then also runs its clauses on the file index.
- **1 client, every class (the brief's 5 % rule):**
  - No class is slower than before in the table above.
  - Earlier in the day, paired runs (`main` and the branch alternately, three each at 40 s, before the last two refinements below) gave the same answer. Median p95 in ms, before → after: keyword 4.4 → 3.9, file 102.9 → 28.0, common 9.3 → 4.9, field 4.2 → 3.6, rare 1.6 → 1.2.
- **Run-to-run spread is wide on this machine.** The same `main` gave 133.9 / 300.5 ms for the file clause at step 0, and 102.1 / 202.8 ms in another hour. Compare within a table, not across days.

## search-bench at 1M (the CI gate's tables)
- **Every gated row passes:** `search-bench --torrents 1000000 --gate` on the final head, on a corpus it built, exited 0.
- **Broad file clauses at 1M, the final head against `main`:** three runs each, alternating, on that corpus (`--only "broad file"`). p95:

  | Row | Before | After |
  |---|---|---|
  | cold | 19.0–19.5 ms | 19.3–19.6 ms |
  | warm | 4.6–4.7 ms | 4.0–4.2 ms |
  | cold with 4 at once (not gated) | 32.7–34.3 ms | 38.1–39.3 ms |

- **A known cost: "cold with 4 at once" is about 5 ms (15 %) slower.**
  - That row empties every cache before each query, from four threads at once, for broad clauses (up to 612k torrents at 1M).
  - Such a clause's parts are too large for B to keep, so a lease's page joins again after its count instead of reusing the count's sets (A's sets go with each pass). Before, each weight joined anyway.
  - The row isn't gated, and the cold and warm rows of the same clauses are level or better. It wasn't traced further.
- **Two refinements came from the first 1M comparison:**
  - The lookup gathers each part's ids in the segment's range and gives up as soon as there are too many, counting a bitset part's ids before taking any. Before this, a broad clause (612k ids for `file:(ext:mkv)`) was sorted whole for a lookup that then declined, which made "cold" 26 ms.
  - The cache frees what it clears or evicts after letting its lock go.

## Not changed
- **Results, counts and order:** the same sets, found fewer times and by a second path. A property test compares the lookup, the scan, and the cached and uncached joins over random sets, segments and deletes (`files/docs/tests.rs`). The file-clause golden and property tests are unchanged.
- **The search's parallelism:** `SEARCH_THREADS` and the API's `SEARCH_SLOTS` are unchanged. Fair scheduling between queries (option C) goes to a later slice, only if testerbox's re-measure still shows contention (runner).

## For the re-measure
- **On testerbox, after merge:** the R3b driver's warm phases (runner). R3b's mix repeats `file:(ext:flac size:>50MB)` in half its file queries, so its warm figures include B's cross-search hits; the cache-off column above is the figure without them.
- **First seen is still over 150 ms at 4 clients here** (171.1 ms, from 293.7). What's left is the file-index pass for a clause the file-set cache doesn't hold, which this slice didn't change. If testerbox shows it matters, it's the next file-clause slice.
