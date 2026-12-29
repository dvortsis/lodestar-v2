# X-search-plain-scan decisions

Refines `2026-12-29-X-search-headroom.md` (#1865). Its second review found that cutting word searches into pieces gains nothing at 10 million torrents: the gain comes from checking 64 candidates at a time and from the phrase reader. This slice measured the same and takes the cutting of words out. Only the query side changes.

## What changed
- **A search on words scans whole segments again,** with or without a column to check. Gone: the fence that kept a word inside its piece (`Fence`, `seek_guard.rs`, with its hook in `compile.rs`), and the part of `Pieces::of` that was for words.
- **A phrase is still cut,** as before #1865. Whole segments were slower at the top: 18.5 against 17.2 ms p95 direct, 20.2 against 19.0 as `/search`, and 36.7 against 32.7 p99 direct.
- **The rule that a score can't depend on where a piece starts stays, for phrases** (`adds_alike`, `costs_alike`). It looks only at the top level now, since what may stand beside a phrase nests no scored conjunction of three. `a_score_does_not_depend_on_where_a_piece_starts` holds it for phrases.
- **One word alone, with nothing to check,** goes through Tantivy's own loop over its postings, as the search without a lease did before #1865. That loop can't be left early, so once the token stops the rest is passed over (`a_stopped_word_is_no_short_answer`).
- **The list of the best matches turns a weaker score away before anything else** (`Best::offer`).

## Measured
p95 in ms, direct / as `/search`, median of three alternating runs of 300 queries. "Before" is `69618c90d`, the commit before #1865. The clone is made as X-search-headroom's: 10 million documents from hard links, six segments of 1.6 million and two of 200,000. Its library has 1.8 million torrents, not 2, which gives the same two sizes of segment. "Before" ran in an earlier turn on the same clone.

| Class | Before | `main` (#1865) | This branch |
|---|---|---|---|
| 2 words | 11.1 / 11.9 | 11.8 / 12.5 | 11.4 / 12.2 |
| phrase | 25.5 / 24.2 | 17.7 / 18.5 | 16.8 / 18.1 |
| word + filter | 22.6 / 20.4 | 13.7 / 14.1 | 13.5 / 14.4 |
| word + swarm filter | 15.7 / 16.8 | 10.0 / 10.4 | 9.5 / 10.0 |
| word + OR'd swarm | 20.4 / 21.9 | 10.1 / 10.9 | 9.4 / 12.0 |
| word by seeders | 0.9 / 1.0 | 0.9 / 1.0 | 0.9 / 1.0 |

- **OR'd swarm as `/search`** was the one row that looked slower, so it ran five more times a side, on a busier machine: 12.4 on `main`, 12.8 here, with the runs overlapping (11.9 to 13.5, 11.6 to 13.9). Noise.
- **One common word, all three together,** six runs a side and then five on a busier machine:

| Turn | Before | `main` (#1865) | This branch |
|---|---|---|---|
| first | 5.8 / 8.5 | 8.2 / 7.8 | 7.0 / 8.2 |
| second | 6.4 / 8.4 | 8.9 / 8.9 | 7.1 / 7.5 |

- **So one common word without a lease isn't quite level yet:** about 1 ms slower than before #1865, where it was about 2.5. `/search`, which always takes a lease, is level.
- **Stopping,** over 100 queries a class cancelled at four moments: 11.3 ms at most (word + filter; 6.4 on `main`, 7.4 before), and a p95 within 0.4 ms of `main`'s in every class but one. That one is a word with no other clause at all, not even the hidden filter: p95 2.6 ms and 5.0 at most, against 0.3 and 0.4 on `main`, since its loop reads on to the segment's end. In one segment of 10 million it would take about six times as long.

## Results are the same
Against `main`, bit for bit (ids, score bits, totals, cursors, three pages, explain parts, the search without a lease; the count alone for a third of them): 34,317 random queries in two runs of four minutes each, 16,553 of which found something, no difference. 32,714 were on 60,000 torrents, this branch in pieces of 3,000 documents and `main` whole; 1,603 on the 1.8 million, both with the shipped piece size. Both relevance gates pass.
