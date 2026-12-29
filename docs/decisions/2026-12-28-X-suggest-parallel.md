# X-suggest-parallel decisions

**Typing suggestions do less work, and share it out over half the search threads.** The 10M rehearsal on `main` of 2026-12-28 had `/suggest` over §3's 15 ms p95 for a title prefix (29 ms), a smart chip (15.1 ms) and "did you mean" (21 ms, 31 ms in a query of 32 words). What is offered, in which order and with which counts is unchanged, with one exception named below.

## What changed (`crates/search/src/suggest/`)
- **One list of small jobs.** A suggestion's counts and dictionary walks are jobs of one query or word in one segment. Threads of the search pool take them in turn, so several titles, values or misspelt words are worked on together and a slow segment of one doesn't hold up the next. Before, each title waited for the one before it, and a dictionary walk went through the segments one by one.
- **At most half the search threads, one at least.** Before, each count in turn went to the whole pool. A suggestion runs at every keystroke, so the other half is left to the searches beside it. A test holds that a search finishes while a suggestion fills its half.
- **"Did you mean" looks one edit away first,** and two only when that settles nothing. A term one edit away always came before every term two away, so the answer is the same. Edits there are letters, while a walk of the dictionary counts bytes, so the first walk takes a letter of two bytes as one edit. Without that, `azerbaycan`, typed for `azərbaycan`, could be corrected to a rarer `azerbaycana`. At 1M torrents one edit took 12 to 15 times fewer steps through the dictionaries than two did. A word that isn't rare is no longer walked for at all. A step of the walk keeps its state in a few machine words instead of a list it allocates.
- **A chip's or value's count stays exact.** It's now the term's own document count, which a segment without deletes knows, less the few of them the base query leaves out. A segment with deletes still reads the term's documents. Counting a sample was the other option: it would have put "≈" on chips for no more speed.
- **Ranking a prefix's titles** keeps the best few as it reads instead of sorting up to 4,096 of them.

## The exception
The walk of one segment's dictionary stops at its first 4,096 terms near the word, as before. In a segment with more than that within two edits, the old walk could stop before it reached a term one edit away. The new one finds that term, because its first walk looks only one edit away. So such a word can now get another correction than before, by the same ranking over terms the old walk missed.

## Not changed
The request's slot, budget and cancel token; the base query, which every count and existence check still runs, so nothing held, hidden or Adult is offered where it wasn't; and the title set, its build and its swap.

## Measured
p95 in ms at 1M torrents (the synthetic dataset, 5 segments, no deletes, 4 search threads), 300 queries a class (156 for swapped letters), under the base query `/search` runs, `main` and this change in turn: the median of three runs each, with the lowest and highest.

| What's typed | `main` | Now |
|---|---|---|
| Title prefix | 9.87 (9.57 to 11.07) | 1.45 (1.41 to 1.65) |
| Smart chip | 4.38 (4.26 to 4.95) | 2.61 (2.61 to 2.73) |
| Did you mean | 7.67 (7.67 to 7.74) | 0.43 (0.42 to 0.43) |
| Did you mean, 32 words | 12.77 (12.43 to 12.90) | 0.93 (0.78 to 1.14) |
| Two letters swapped (two edits) | 7.46 (7.41 to 7.64) | 3.74 (3.72 to 4.20) |

- **The suggestions were the same** on `main` and with this change: every item, count, mark and range of the 2,256 queries, each under two base queries, on that dataset and on a copy with one torrent in nine deleted.
- **Searches beside typing are no slower.** The p95 of a search with one suggestion every 50 ms beside it was 3.57 ms (3.46 to 3.86), against 3.77 ms (3.50 to 4.09) on `main`; with two, 3.63 ms (3.47 to 3.95) against 3.94 ms (3.76 to 4.47). Medians of five runs.
- **Taking a two-byte letter as one edit costs nothing that shows.** It came after the table. With 400,000 torrents whose words are a quarter Cyrillic, Greek or with `ə`, a letter changed took 0.40 ms p95 (0.39 to 0.42) against 0.39 ms (0.37 to 0.43) by bytes, and two letters swapped 1.05 ms (1.04 to 1.12) against 1.07 ms (1.02 to 1.19). Medians of seven runs in turn.
- **10M isn't measured yet.** The benchmark machine's next run shows it.
- **Where deletes are common** the gain on chips and values is small, because their terms are read as before, on half the threads.
