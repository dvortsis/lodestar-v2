# Runner records r68 decisions

Covers the owner's decision on the memory limit (`docs/owner-decisions.md` §2.146), the second full 10M benchmark, the crawler qualification's second try and the plan that follows from them.

## Owner decision recorded
- **§2.146: the 1 GB memory limit counts only Lodestar's own memory** (2026-12-29T03:54Z).
  - `search-bench` holds the limit to `rss.steady.own-and-shared` (`RSS_HELD`): the process's own memory and shared memory. All of its memory, mapped files included, is still measured and reported. This replaces X-bench-10m-honest's "still held to the highest `VmRSS`".
  - **The runner's reading:** the low-resource mode's 512 MB (plan RQ8, a figure the runner proposed) is counted the same way. It doesn't gate 1.0 (§2.107, item 69).
  - **A worker's 256 MB isn't changed.** Its test still counts all of the worker's memory.
  - The user guide now says why Unraid or Docker can show more (section 6.1).

## The second full 10M benchmark
On `main` at `4d19b0749`, on testerbox, 2026-12-29T01:30Z to 03:50Z. **It failed on three rows.** The first run (r67) was at `b3232931`. In between came X-search-one-pass (#1859), X-regex-verify-speed (#1860), X-suggest-parallel (#1858) and X-bench-10m-honest (#1857). p95 unless it says otherwise; two figures are the search alone, then as `/search` runs it.

| What | First run | This run | Limit now | |
|---|---:|---:|---:|---|
| Phrase | 28.9 / 70.8 ms | 29.1 / 29.2 ms | 30 ms | passes, barely |
| **Word and filter** | 25.7 / 37.7 ms | **32.53 / 31.25 ms** | 30 ms | **missed** |
| **Word and OR'd swarm filter** | 26.5 / 32.0 ms | 29.6 / **32.41 ms** | 30 ms | **missed as `/search`** |
| Word and file clause | 40.9 / 82.1 ms | 40.9 / 43.2 ms | 150 ms | passes |
| Regex | 1,286 ms / not valid | 340 / 353 ms | 500 ms | passes |
| Browse by seeders, cold | 49.7 / 55.9 ms | 48.1 / 47.6 ms | 75 ms | passes, under the 50 wanted |
| Browse by trackers, cold | 49.0 / 55.0 ms | 46.9 / 46.9 ms | 75 ms | passes, under the 50 wanted |
| Recovery after no results, slowest class | 26.3 ms | 24.7 ms | 30 ms | passes |
| Suggestions, slowest class | 31.4 ms | 8.6 ms | 15 ms | passes |
| **Broad file clause, cold** | 145.4 ms | **151.4 ms** | 150 ms | **missed** |
| Broad file clause, warm | 36.2 ms | 56.8 ms | 150 ms | passes |
| Memory, Lodestar's own, highest | 458 MB | 406 MB | 1,000 MB | passes (§2.146) |
| Memory, all of it, highest | 1,647 MB | 1,672 MB | none | reported |
| Torrent index, a torrent | 409 B | 417 B | 560 B | passes |
| Store and torrent index, a torrent | 1,283 B | 1,291 B | 1,536 B | passes |
| File index, a torrent | 757 B | 757 B | 800 B | passes |
| Coordinator ingest, a torrent | 0.51 ms | 0.49 ms | 1 ms | passes |
| A worker's memory | 170 MB | 166 MB | 256 MB | passes |

- **Memory:** this run's own summary still counts it as a miss, because its code held the limit to all of it. The first run's 458 MB is the process's own memory without the shared part, which was 0 in this run.
- **Regex, first run, as `/search`:** its 0.21 ms wasn't a measurement (X-bench-10m-honest).
- **The first run's limits were tighter for four kinds of row** (file clauses, cold sorts, recovery): see the rulings below.
- **In the low-resource profile, word and filter (28.7 / 25.7 ms) and OR'd swarm (29.7 / 29.6 ms) passed.** Broad file clauses aren't offered there. It's the same library and the same index, so these rows sit at the limit and pass or miss from one pass to the next.
- **What follows:** a slice, X-search-headroom, brings the three rows clearly under. It changes the query side only, not the index. Then the search part alone is repeated (`search_only`).
- **The library's digest line is new.** The run found the kept library as committed, then built its indexes again in format `v11-t2` (#1860). The line covers every file of the index, so it changed; the store format, the generator and the seed are the same.

## The crawler qualification, second try (G-cr-qual-3)
- **It ran on testerbox at `6b654bca`,** from 2026-12-28T10:15Z to 2026-12-29T00:47Z, after its dry run was repaired (#1856). 13 full hours are measured:

  | What | Measured | Needed |
  |---|---:|---:|
  | New torrents a minute, mean | 137.9 | 100 |
  | New torrents a minute, worst hour | 130 | 70 |
  | Private memory, hour 1 | 408 MiB | |
  | Private memory, hours 9 to 13 | about 445 MiB | |

- **NO VERDICT: the runner ended it.** Index format v11 (#1860) changed how the crawl path writes to the index, so a pass wouldn't have covered what 1.0 ships. The rates weren't the reason. These hours qualify nothing.
- **G-cr-qual-4 follows on a new entry.** Changes to the query side only, such as X-search-headroom, don't void it.

## Runner calls, open to the owner's veto
- **Limits for rows of the 10M benchmark** (2026-12-28; the reasons are in `2026-12-28-X-bench-10m-honest.md`):
  - file clauses: 150 ms, §3's own figure for a file-level query;
  - swarm sorts that miss the cache: 75 ms, a guard, with 50 wanted;
  - the recovery pass: 30 ms.
  - The owner was told about the 75 ms on 2026-12-28T22:41Z, and hasn't objected or confirmed.
- **Remote workers keep today's switch settings** when CR-COMB turns the crawler's switches on by default (X-worker-switches, #1862). A worker would otherwise inherit eight of them, which would take it to about 290 to 300 MB, by estimate, against its limit of 256.

## Plan changes
- **G-cr-qual** also waits for X-qual-dry-run and X-regex-verify-speed, both merged. X-qual-fail-early was there already.
- **R-v1-cut** also waits for X-search-one-pass, X-suggest-parallel, X-regex-verify-speed, X-bench-10m-honest and X-total-one-rule, all merged.
- **The cut can't come before 2027-01-02.** Seven green nights of the browser tests are counted from 2026-12-27; 2026-12-28 was green too.

## Follow-ups, for later
- Refresh the regex rows of `bench/search/baseline-200k.txt` after 8 green runs on `main`.
- `ci_changes.py` doesn't select the soak tools' tests when only the DHT's slots change.
- `watch.py` stays "unsure" after an exit it couldn't read at one hour mark.
- The index of the live library of 46.8 million torrents may take more than 560 B a torrent. Measure it first; a miss goes to the owner.
- After a crash before the slots gauge is set, a run reads as `other_version`.

## Slices since r67
#1854 (runner records r67), #1856 (X-qual-dry-run), #1857 (X-bench-10m-honest), #1858 (X-suggest-parallel), #1859 (X-search-one-pass), #1860 (X-regex-verify-speed) and #1861 (X-total-one-rule).
