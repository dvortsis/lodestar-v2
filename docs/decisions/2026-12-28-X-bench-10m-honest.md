# X-bench-10m-honest decisions

The first full 10M run on `main` (2026-12-28, `2026-12-28-runner-records-r67.md`) failed on search and memory. Some of its figures weren't the server's, some rows were held to a limit that isn't theirs, and repeating the search part took a whole run. The runner gave the rulings below in the slice's brief (2026-12-28Z). Only the bench, its workflow and its pages change: no search code, and no change to what the generator writes.

## What `search-bench` measures
- **Every query has a token and a budget of its own, as every request to the server has.** The "as /search runs them" table shared one token over all its queries. A search's regex budget lives on its token and runs from its first regex, so 2 seconds into the regex class it was spent for good. Every later query stopped at once, and the row passed with a p95 of 0.21 ms. The direct table, which has a token per query, had 1,286 ms. Facets, suggestions, the collapsed rows and the recovery pass get their own tokens too.
- **A query its budget cut short is counted, and its time counts as at least that budget.** So a class can't look fast by giving up, whatever goes wrong with the budgets (the recovery pass is the exception, below). The table prints the count beside PASS or FAIL, the report has it in the row's `note`, and the workflow's summary lists the notes.
  - **It doesn't fail the row by itself.** §3's figure is a p95, and a regex that stops after 2 seconds with part of the answer is what the server does by design (`2026-11-22-RX-1.md`). More than 5% of them puts the p95 at 2 seconds.
  - **In the direct table the time tells:** that path doesn't say that a regex stopped, so a regex query that took 2 seconds or more counts as cut.
- **Each lease is taken as the matching route takes it** (after X-search-one-pass): `/search`, and the search before a recovery pass, for a first page of 50; `/search?collapse=group` for a collapsed page's first chunk; `/facets` only for the count. The facets rows and the facet queries of the memory load had paid for a page that `/facets` never reads.
- **A deep page of a regex that stopped counts as cut,** as its first page does. Such a query's deep page was left out before.
- **It allocates as `serve` does.** mimalloc instead of the system's allocator, with freed memory given back after 100 ms (`2026-12-27-X-serve-memory-return.md`) and no huge pages (`2026-11-04-X-thp-off.md`). mimalloc reads both settings before `main`, so on Linux the bench starts itself again once with them, as `lodestar worker` does. Tests hold the values to `crates/lodestar`'s source.
  - **One difference stays:** the released images are musl builds, where mimalloc also serves SQLite and zstd. The benchmark machine builds with glibc, where those two use glibc's `malloc`, as a glibc `lodestar` does.
  - **Figures from before this change aren't comparable with later ones** for memory, and only roughly for speed.

## Which limit each row is held to
| Row | Was | Now | Whose |
|---|---|---|---|
| Word + file clause, direct and as `/search` | 30 ms | 150 ms; 30 reported as wanted | §3 |
| Broad file clause, warm | 30 ms | 150 ms | §3 |
| By seeders and by trackers, cold, direct and as `/search` | 50 ms | 75 ms; 50 reported as wanted | runner |
| Zero-result recovery | 20 ms | 30 ms | runner |

- **File clauses are §3's "File-level query joined to torrents",** under 150 ms. The 30 ms came from the bench: the word + file clause class has had the keyword figure since M3 (#26), and `2026-10-31-X-search-files-perf.md` and `2026-10-31-X-search-files-2.md` gave it to the warm broad clause. This replaces both for that row. The cold broad clause was at 150 ms already.
- **§3's browse row is "cached per index generation",** and a swarm sort that misses the cache isn't. `2026-10-22-M4.md` had it ungated at first, and gated it at 50 ms when a reviewer asked; it recorded that every swarm sort meets §3 "on the cached path that §3 defines", with the cold ones at 60 ms at 10M. This replaces that gate with a guard against regressions. The cached rows stay at 50 ms.
- **The recovery pass stops at a deadline of 20 ms** (`2026-10-31-B-search-recovery.md`), so once 5% of the passes reach it, their p95 is over 20 whatever the code does. `2026-10-31-X-polish-1031.md` set the gate at the deadline; this replaces it. The deadline itself doesn't change. **The cost of 30 ms:** a pass the deadline cut short takes a little over 20 ms, so the row passes even when every pass is cut. The table and the row's note say how many were (57 of 100 for word + file clause on 2026-12-28), and the summary lists them.
- **The owner set none of the replaced figures.** The owner's table (`docs/owner-decisions.md` §1.6) has the file-level query at 150 ms and filter-only browse at 50 ms, and names architecture §3 for the current figures. The M4 plan the owner approved has as its exit that swarm sorts "meet §3 at 10M … browse < 50 ms". The runner reads that as §3's cached row, as M4's own record does. **Flagged to the owner** (§2.19).
- **Every other limit is as it was.** The table and the JSON say whose each one is (`limit_from`).

## Memory
- **The steady-state rows now say what the figure consists of,** in the sample with the highest `VmRSS` and in the median one: the process's own memory (`RssAnon`), shared memory (`RssShmem`) and mapped files (`RssFile`), and those by file: the store, the torrent index, the file index and the rest. All of one sample, so the parts add up.
- **The 1,000 MB limit is still held to the highest `VmRSS`.** Which figure it's meant for is the owner's decision. It's one constant, `RSS_HELD`, so the answer changes one line.
- **Own and shared memory together** (`RssAnon` + `RssShmem`) has a row of its own, `rss.steady.own-and-shared`: the highest of any reading, reported. If the owner chooses it, the limit moves to that row and `rss.steady.max` stays, reported.

## The workflow
- **A new input, `search_only`,** for a manual run: it builds the tools, checks the kept library's digest, runs `search-bench` as shipped and uploads the report. It doesn't run low-resource mode, which doesn't gate 1.0.
  - **It never builds, indexes, moves or deletes the library.** A library that doesn't match the committed line stops it, and so does one whose index has another format: `search-bench --built-only` refuses where it would otherwise index the library itself.
  - **`runner_guard.py` allows exactly this one more input,** and it must be a boolean like the other. Its other rules are unchanged.
  - Ticking both boxes is refused.
- **An index format change alone keeps the library.** The committed line matches at the start, `size-report` indexes the stored torrents again, and the line then differs, because it covers the index's files. Before, the summary printed the line without saying that it had to be committed, and the next run would have built everything again.
  - **The summary now says "Commit this line" with the line, and why it changed,** or that there's nothing to commit. A run after the commit uses the library as it is (`an_index_format_change_reindexes_once_then_is_reused`).
  - **The old format's index folder is removed first.** It was kept: gigabytes nothing opens, copied with every scratch copy and covered by the line.
  - **The digest step also runs when a later measurement failed,** since a lost line costs a full rebuild.
  - **A title list left by a killed run no longer changes the line.** The suggest table builds one in the index's own folder and removes it at the end. After a kill it stayed, and the library no longer matched. `dataset-digest` now removes it first. It's the one thing the tool changes, and the line of an intact library is the same as before.

- **The summary's first line says whether what gates 1.0 passed, and the job's result follows it.** `size.json`, `search.json` and `ingest.json` gate, and so does the worker's memory, which has no report: the summary reads how its step ended.
  - **Low-resource mode is reported only** (`docs/owner-decisions.md` §2.107, item 69: G-v1-10m carries no low-resource figures for 1.0). Before, a miss there made the job red and hid whether the gated part had passed. A crash there no longer stops the steps after it.
  - **A tool that stopped counts as failed,** with its reason. Its report says `incomplete`, since no row failed, and the summary had shown that above "`incomplete` passes".
  - **Rows without a figure are named under the first line** and don't fail the job, as before.
- **After an index format change, only a run that gets as far as its digest step keeps the library.** One that's stopped earlier costs a full rebuild: the library is unfinished, or its new line is lost. The sheet says so (`docs/operations/v1-testerbox/bench.md`). Resuming it would mean trusting a folder that no committed line covers.

## Measured
On four shared cores, 2026-12-28Z, other builds running beside some of the runs. Not measured at 10M: the next run there is the first.

- **Regex p95 on a library of 400,000 torrents,** five runs of the new bench, median (lowest to highest):

| Table | p50 | p95 |
|---|---:|---:|
| Direct | 3.2 ms (3.1 to 3.6) | 73.8 ms (69.7 to 87.1) |
| As `/search` runs them | 3.6 ms (3.4 to 4.4) | 81.0 ms (70.7 to 120.5) |
| As `/search`, before (four runs) | 0.1 ms (0.1 to 0.2) | 58.3 ms (54.7 to 62.2) |

- **Steady-state memory on the same library:** `VmRSS` at most 438 and 455 MB before (two runs) and 344 to 366 MB after (three runs); own memory at most 183 and 186 MB before, 112 to 126 MB after.
- **CI's command at 200,000 torrents, `--gate` with the baseline:** `main` and this branch both pass, with the same 97 rows. Only the rows of "Which limit each row is held to" have another limit.
- **`dataset-digest`** gives one line for one library before and after this change, and still does after the new bench ran on it.
- **The next runs' sequence, with the workflow's own scripts and release builds, on 40,000 torrents** (2026-12-28Z). The library and its line came from the code before the index format changed (`v10-t2`):
  1. A search-only run stopped with the reason, and the library was as before.
  2. A full run kept the store, indexed it to `v11-t2`, removed the old index and printed a new line to commit.
  3. With that line committed, the next full run reused the library, printed the same line and asked for nothing. A search-only run then measured it and passed.
  4. A reindex killed right after it began: the next full run built the whole library again.
