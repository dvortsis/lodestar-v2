# X-regex-verify-speed decisions (schema v11)

At 10M torrents, `main`'s benchmark of 2026-12-28 measured pattern search (`/…/`) at p95 1,286 ms, p99 2,000 ms and p50 43 ms, against §3's 500 ms. At p99 the search hit its 2 s budget (`VERIFY_BUDGET`) and showed only part of its matches. The time goes on reading each candidate's stored name and matching it, on one thread. v10 (X-index-bytes, option c) had made the reading slower: it moved the names from LZ4 to zstd to save bytes, and checked the speed only at 1M.

**The runner's ruling:** the names in LZ4 again, and two verify threads within today's permits. This file supersedes option (c) of `2026-12-21-X-index-bytes.md` and adds to `2026-11-30-X-regex-permit.md`.

## The names are in LZ4 over 16 KiB blocks (`schema::settings`, v11)
Measured on 400,000 generated names (44.9 B on average) in an index of names alone: the bytes a name takes, and the time to read one and match it with `the.{0,20}(19|20)\d\d`, when every name is a candidate, one in 10, one in 100 and one in 1,000. A throw-away probe, one thread, best of 3; ns a candidate:

| How the name is stored | B a torrent | Every name | 1 in 10 | 1 in 100 | 1 in 1,000 |
|---|---:|---:|---:|---:|---:|
| zstd level 3, 16 KiB (v10) | 23.8 | 643 | 1,846 | 12,749 | 32,531 |
| zstd level 3, 64 KiB | 20.1 | 528 | 1,212 | 7,962 | 74,306 |
| **LZ4, 16 KiB (v11, and v9)** | **31.7** | **532** | **715** | **2,697** | **5,736** |
| LZ4, 32 KiB | 29.6 | 519 | 776 | 2,941 | 15,861 |
| LZ4, 64 KiB | 28.4 | 479 | 658 | 2,445 | 21,678 |
| LZ4, 8 KiB | 34.8 | 553 | 748 | 2,625 | 3,224 |
| Not compressed | 56.0 | 516 | 554 | 875 | 1,378 |
| A text column of its own | 38.8 | 1,356 | 1,451 | 1,279 | 1,076 |

- **The third way, zstd for the rest and LZ4 for the name, is the same thing.** The torrent index's docstore holds only the name: v10 stopped storing `id`, which was the only other stored field. Tantivy has one compressor for a docstore, so there's no rest to keep in zstd.
- **A field of its own costs more and is slower where it matters.** Tantivy's other place for a value a document is a text column. It holds each distinct name in a sorted dictionary, so names next to each other in the index are far apart there. It took 15 B a torrent more than zstd and was about twice as slow as LZ4 where many names are candidates.
- **Larger LZ4 blocks save 2 to 3 B, and slow the ordinary pattern.** At 64 KiB, a pattern whose candidates are rare (one name in 1,000) reads each about 3.5 times as slowly, since a whole block is decompressed for it. In `search-bench` at 400,000 torrents that moved the class's median from 1.5 to 2.4 ms. The budget has room for the 3 B.
- **What zstd costs is per block:** about 32 µs against 6 µs, so it hurts most where each block holds a few candidates. Its level doesn't matter to reading.

## What it costs (`size-report --torrents 50000`, seed 1)
| Corpus | Torrent index, v10 | v11 | Its docstore, v10 | v11 | Line |
|---|---:|---:|---:|---:|---:|
| Default (the CI gate's run) | 473.3 B | 481.0 B | 23.9 B | 31.7 B | 560 B |
| Open vocabulary, real-shaped file lists | 496.8 B | 505.5 B | 22.3 B | 30.9 B | 560 B |

- **At 10M:** v10 measured 409.3 B a torrent on 2026-12-28. v11 adds the docstore's 7.8 B: about 417 B. The file index doesn't change.
- **Real names:** the repository's only real ones are the 102 of `bench/relevance/real`, 43.5 B each uncompressed with their overhead. They take 25.7 B each in LZ4 and 19.6 B in zstd, so 6.1 B more. That's one part-filled block, so it's an indication, not a rate.
- **Open: the real library of 46.8M torrents.** Its index measured 638.0 B a torrent on v9 (`docs/operations/imports/pilots/50m/RESULTS.md`), and v10 hasn't been measured there. Its names are likely longer than the generated ones, so v11 may cost more than 8 B over v10 there. If it's over 560 B, it goes to the owner, as runner records r65 say for v10; 64 KiB blocks would then take 3 B back.

## Two threads (`regex_verify.rs`, `regex_permit.rs`)
- **What's shared out:** the segments a clause has left to verify, in pieces of 32,768 documents (`PIECE_DOCS`), which the threads take in order. One long segment is shared as well as many short ones, and a thread waits at most one piece for the other at the end.
- **When:** the caller's thread starts alone. After 256 candidates (`HELP_AFTER`), with pieces left, it asks for a second thread. A selective pattern never starts one.
- **The permits still bound every thread that works on patterns.** The second thread takes a permit of its own, and only one that's free with nobody waiting (`Permits::spare`). Once another verify waits (`Permits::wanted`), it gives the permit back at its next look at the clock (every 64 candidates) and ends; the first thread does the rest, what was left of that piece included. So on a 4-core machine (2 permits) two pattern searches at once run on one thread each, as before. With one permit (2 or 3 cores), nothing changes.
- **A newcomer may now wait for 64 candidates** where it used to find a permit free: well under a millisecond, or a few with a very slow pattern. In a burst, one more verify can count as a waiter for that long, so the cap (4 waiters a permit) can be met one search earlier.
- **Never more than two threads for a search,** also on machines with 4 permits (the ruling).
- **The caller's own permit** goes back between two segments only when another verify waits, which then goes first (`Permits::take_turns`). Before, it went back after each one, and a search half done could be refused a new one because the waiters were full. It now keeps its permit then.
- **The 2 s budget and cancelling are unchanged.** Both threads look at the same deadline and token every 64 candidates. One small gain: a stop that lands after a segment's last candidate no longer marks the search as cut short. A stopped clause keeps what was verified, says so, and the page reads "Stopped after 2 s" as before. What it holds then is no longer always a run of the first documents: the threads are in two pieces when they stop.
- **Matches and order are the same.** Each thread collects ascending ids, and the two sets are merged in the smaller of the two forms, as before. Scores never depended on how a clause was verified (X-regex-tie-order).
- **Memory:** the second thread has its own lazy DFA (at most 2 MiB each way, as every verify has) and four 16 KiB blocks, while it runs.
- **Not a thread of the index's search pool:** it's the search's own, named `regex-verify`. If the system refuses a thread, the search goes on with one.
- **Each candidate is read into its own fields** instead of a `TantivyDocument`, which copied every name twice more.

## The upgrade
- **v11 is a new `v11-t2` folder,** built in the background while the old index serves, then swapped in, by the existing handling.
- **A v0.6.1 user goes from v9 straight to v11:** one rebuild for 1.0, as with v10. Nobody was shipped v10; a test server that has it rebuilds once more.
- **From v10 nothing is missing meanwhile:** the fields are the same, so the old index serves every search, and new torrents still arrive in it. An index keeps the docstore settings it was created with, so v10 grows in zstd until the swap.
- **Disk room:** a build asks for the serving index's size and a quarter more, plus 1 GiB (`space::needed`). v11 is under 1% larger than v10 (both indexes together) and smaller than v9.
- **Going back:** unchanged. An older version doesn't open a newer index folder; the rollback moves the index aside and the older version builds its own from the database.

## Tests
- `regex_verify::tests::two_threads_verify_what_one_does`: a property test over random names, segments, deletions, scopes and patterns, with and without the prefilter. Two threads, one thread and matching every name directly find the same, and so does `widen`. The caller's thread waits until the second has taken a piece, so both do work.
- `a_cancel_in_the_middle_stops_both_threads`: once both are verifying, a cancel ends each within 64 candidates; the clause is partial and both permits go back.
- `a_waiting_verify_gets_the_second_threads_permit`: a verify that waits gets the permit within 64 candidates, while the first still runs, which then finishes whole. The property test does the same in half its cases.
- `without_a_permit_to_spare_a_verify_is_one_thread`, `a_panic_on_one_thread_ends_the_others_share` and `a_cancel_after_the_last_candidate_leaves_the_clause_whole`.
- `regex_permit::tests::a_spare_permit_is_never_one_a_waiter_wants` and `a_verify_takes_turns_and_is_never_refused_by_a_full_queue`.
- `tests/rebuild.rs::a_v10_index_serves_while_v11_is_built_with_its_names_in_lz4` and `a_v9_index_serves_its_full_keys_while_v11_is_built`: `/…/` finds the same torrents in the same order before and after the swap, v11's docstore is LZ4, and the next start rebuilds nothing.

## Measured (`search-bench`, 300 queries a class, seed 1)
On a shared 4-core machine (2 permits), the two builds in turn under one lock, over the same generated store.

**The `regex` class at 1M torrents,** 4 runs of each (median, and the range):

| | p50 | p95 | p99 | max |
|---|---:|---:|---:|---:|
| `main` (v10, one thread) | 8.7 ms (8.6–9.4) | 219 ms (207–238) | 355 ms (304–366) | 439 ms (401–517) |
| v11, two threads | 3.2 ms (2.6–3.3) | 37.8 ms (34–39) | 91 ms (85–105) | 152 ms (131–157) |

**What each part gives, at 400,000 torrents** (one run each, p50 and p95): `main` 4.1 and 84.7 ms; two threads on zstd 3.4 and 37.8; LZ4 on one thread 1.5 and 24.9; both 1.5 and 15.4; both with 64 KiB blocks on one thread 2.4 and 22.5. So LZ4 gives more than the second thread.

**At 10M, projected, not measured:** `main` went from 219 ms here to 1,286 ms on the 10M machine. The same ratio puts v11 at about 220 ms, and ten times the 1M figure at about 380 ms: under 500 either way. A few of the widest patterns may still take one to two seconds. The next 10M run on testerbox measures it.

**Every class at 1M,** p95 in ms, median and range of 4 runs of each build (a later set of runs than the table above):

| Class | `main` | v11 |
|---|---:|---:|
| 1 common word | 2.38 (1.49–6.52) | 2.16 (1.68–3.85) |
| 1 rare word | 1.25 (0.85–3.04) | 1.18 (1.01–1.65) |
| 2 words | 3.43 (3.32–5.05) | 3.53 (3.45–4.40) |
| 3 words | 3.87 (3.70–3.97) | 3.83 (3.82–4.08) |
| phrase | 4.00 (3.91–4.29) | 3.94 (3.75–4.43) |
| word + filter | 3.55 (3.39–3.89) | 3.45 (3.32–3.91) |
| word + facets | 2.67 (2.65–3.11) | 2.92 (2.88–2.99) |
| word + file clause | 4.81 (4.62–5.00) | 5.27 (5.02–5.61) |
| browse (cached) | 0.46 (0.46–0.60) | 0.52 (0.45–0.66) |
| browse (cold) | 7.25 (7.17–7.58) | 7.69 (7.65–8.03) |
| word + swarm filter | 3.71 (3.08–4.04) | 3.71 (3.18–4.01) |
| word by seeders | 1.11 (1.08–1.15) | 1.25 (1.11–1.41) |
| trackers:>=3 browse | 0.45 (0.41–0.56) | 0.49 (0.46–0.63) |
| browse by seeders | 0.47 (0.45–0.67) | 0.59 (0.46–0.61) |
| by seeders (cold) | 7.86 (7.51–8.03) | 8.25 (7.84–8.43) |
| by trackers (cold) | 7.62 (7.56–9.06) | 7.80 (7.74–8.53) |
| word + OR'd swarm | 3.96 (3.75–4.72) | 3.91 (3.68–4.48) |
| regex | 188.57 (172.04–223.73) | 31.26 (29.29–31.69) |

- **Two classes read slower here, with ranges that don't overlap:** `word + file clause` (4.81 → 5.27 ms) and `browse (cold)` (7.25 → 7.69 ms, not gated). Neither runs code this slice changes, and neither reads the stored names. But each build read an index of its own, built separately.
- **So both builds then ran those two classes on the same index files,** 10 pairs, on `main`'s index and on v11's in turn. The gap shrank and didn't vanish: file clause p95 6.07 → 6.31 ms and p50 3.29 → 3.40; cold browse p95 8.68 → 8.78 and p50 4.82 → 4.93. v11 was the slower one in 6 to 9 of the 10 pairs, depending on the figure. That's 1 to 4%, against runs of one build that differ by 30%. `main` ran first in every pair, so the order may explain it. A cost of a few percent can't be ruled out. Both stay far inside their budgets.
- **The other classes' ranges overlap** in both of `search-bench`'s tables. Mean hits are the same in every class.

**The `/search` table's `regex` row doesn't compare the two builds.** `search-bench`'s lease table uses one cancel token for the whole run, so all its 300 patterns share one 2 s budget; once that's spent, the rest stop at once and count as 0.1 ms. The faster build gets further before that, so its row reads slower (26 ms p95 against 8 to 11). X-bench-10m-honest gives each search a token of its own.
