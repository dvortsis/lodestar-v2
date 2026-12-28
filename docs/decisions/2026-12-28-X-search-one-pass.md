# X-search-one-pass decisions

`/search` took a lease (a sampled count, then an exact one up to 200,000 estimated matches) and then scanned the same matches again for the page. On the 10M rehearsal of 2026-12-28 that put phrase, word + filter, OR'd swarm and the two cold sorts over their §3 limits, though the search itself was within them. Now one pass does both. No index field, schema or format changes.

## One pass
- **A lease says what it's read for first** (`FirstRead`, a parameter of `Lease::new_at`).
  - `Page { offset, limit }`: the page's own scan, which visits every match anyway, also counts them. The lease keeps the best matches it met, and the first page is built from them.
  - `Count`: only the count, by `count.rs`'s rules as before. For callers that read no page, or not right away: `/facets` without a cursor, the hidden count, live-search registration and exports. Their answers and costs don't change.
- **The total of a search with a page is exact, however many match.** Refines §8 "Counts" and `docs/metrics.md`'s `total_approx`: 100,000 is still the promise, and above it a page's own pass now happens to know the number. A count alone still estimates above 200,000. A groups count (GS-3) still does too: `Lease::many` keeps the old rule, so a broad collapsed search doesn't start walking every match a second time.
- **What a lease holds** (refines §16 B5a, "nothing per hit"):
  - until its first page: 201 candidates of 12 bytes for relevance (2.4 KB), or 51 of 24 bytes for a sort and 50 hits (1.2 KB);
  - after any page: nothing. The page takes them. `/search` reads the page before it keeps the lease, so **the leases users hold are as small as before**, and later pages scan the snapshot as they did.
- **Cursors are the same**, with one case tightened. A sorted page's cursor holds the value its last hit was ranked by; before, the value was read again after ranking. The two differ only when a scrape lands in between, or when the per-segment cache is up to a minute old, and then the re-read value could make the next page repeat or skip hits that hadn't moved.

## Phrases
- **A big segment is scanned in pieces** (`lease/scan.rs`) of `sort_piece` documents (524,288), which the search threads share, when the query is one phrase beside cheap clauses (flags, ranges, dates, tags, exclusions: the visibility clauses included). Reading word positions is most of a phrase's cost, and merged segments are uneven.
- **Other queries keep whole segments.** A prefix, fuzzy, file or `/…/` clause would repeat its set-up for each piece. And a union of three or more words adds its scores in an order that depends on where the scan started, so near-equal hits could swap. Every page of a lease uses the same pieces.
- **A phrase looks only inside its piece, and stops with the token** (`seek_guard.rs`, `Within`). Tantivy's phrase reads on until it finds a match, past a piece's end and past a deadline. Each pass that uses it checks the token after its last document, so a walk that ended early is an error, never a short answer.

## Sorts
- **A document no better than the worst one kept is dropped on its value alone** (`sorted.rs`). In a cold sort nearly every match is.

## Recovery
- **A recovery count is exact up to 10,000 matches and estimated above** (`recovery::EXACT_UP_TO`). Supersedes "each count follows `count.rs`'s rules exactly" in `2026-10-31-B-search-recovery.md`; its 20 ms deadline, the shared budget, and "absent, never a guess, when cut short" stand.
- **It counts first and samples only past the limit** (`count::total_up_to`), so few matches cost one walk, not a sample and a count.
- **The estimate is never under what was counted, and uses strata of 2,048 documents at most.** `count.rs`'s 256 strata a segment can be off by one stratum at each edge of a packed range (a recent date): small against 200,000 matches, not against 10,000.
- **"≈" on a recovery count therefore starts lower than on a search's total.** The API text that says "by the same rule as `/search`'s" (`dto/search.rs`) and `docs/metrics.md`'s `total_approx` row aren't this slice's files: a follow-up.

## Tests
- `one_pass_gives_what_counting_then_scanning_gave` (`lease/one_pass_tests.rs`): random torrents, queries (words, phrases, alternatives, exclusions, file clauses, patterns, OR'd swarm, ranges, flags), sorts, deletions, piece sizes, offsets and page sizes, with a commit between two pages. A one-pass lease's pages, scores and cursors equal those of a lease that counts and then scans whole segments, and both equal a walk over the documents by hand. A hidden torrent is never in a gated result or its count.
- Cancellation: partway through the pass, and inside one step of a phrase, for each kind of pass.

## Measured
Release builds of `main` at 96e2547a7 and this branch, alternating in one sitting on one 4-core machine, on the same synthetic 1M corpus (6 segments); 300 queries a class. p95 in ms, the median of 5 runs (3 in the second table), with the runs' range. "Direct" is the search without a lease.

| Class, as `/search` runs it | `main` | This branch | Direct, this branch |
|---|---|---|---|
| phrase | 9.19 (8.78–9.62) | 4.63 (3.84–5.05) | 4.32 |
| word + filter | 5.63 (5.12–6.43) | 3.76 (3.54–4.27) | 4.22 |
| word + OR'd swarm | 7.90 (6.78–8.00) | 4.04 (3.92–4.76) | 3.99 |
| browse (cold) | 15.35 (14.28–16.85) | 7.27 (7.19–8.02) | 7.36 |
| by seeders (cold) | 15.54 (14.71–17.40) | 7.69 (7.39–8.14) | 7.74 |
| by trackers (cold) | 15.07 (14.74–16.33) | 7.72 (7.43–8.85) | 7.72 |

The other classes, in another sitting on a busier machine (`main` 2–3 runs, this branch 2), as `/search` runs them, then collapsed by group, then the recovery pass. p95 in ms, `main` → this branch:

| Class | `/search` | Collapsed | Recovery |
|---|---|---|---|
| 1 common word | 3.39 → 2.36 | 10.90 → 9.71 | 0.36 → 0.21 |
| 1 rare word | 0.97 → 0.79 | 2.14 → 1.94 | 0.26 → 0.14 |
| 2 words | 6.63 → 4.21 | 12.63 → 10.91 | 1.09 → 0.69 |
| 3 words | 6.69 → 4.58 | 11.85 → 11.40 | 1.48 → 0.88 |
| phrase | 14.59 → 6.28 | 25.02 → 16.05 | 0.59 → 0.32 |
| word + filter | 9.81 → 4.91 | 17.09 → 13.29 | 2.36 → 1.00 |
| word + facets | 7.66 → 3.95 | 16.64 → 12.69 | 1.53 → 0.87 |
| word + file clause | 14.63 → 7.02 | 29.34 → 22.05 | 7.03 → 3.89 |
| word + swarm filter | 9.94 → 5.11 | 20.20 → 14.94 | 1.50 → 1.02 |
| word + OR'd swarm | 10.69 → 6.33 | 22.03 → 19.02 | 2.42 → 1.69 |
| word by seeders | 1.94 → 1.67 | 8.35 → 7.95 | 0.26 → 0.26 |
| browse (cached) | 11.66 → 1.59 | – | 1.06 → 1.12 |
| browse by seeders | 12.24 → 0.85 | – | 1.04 → 1.25 |
| `trackers:>=3` browse | 2.67 → 0.81 | – | 1.19 → 1.95 |
| by seeders (cold) | 22.65 → 12.14 | – | 1.18 → 1.46 |
| by trackers (cold) | 22.39 → 13.69 | – | 1.04 → 1.35 |

- **Recovery on a bare browse takes up to 0.8 ms more**: it counts 10,000 matches before it samples. Its limit is 20 ms.
- **The piece split alone isn't proven by this corpus.** With its 6 even segments, a phrase's p95 was 4.84 ms (4.45–5.20) unsplit and 4.42 ms (4.18–6.33) in pieces of 52,429 documents, 5 runs each: within the noise. No segment here reaches the shipped 524,288, so the first table has no split in it. It's kept for 10M, where a phrase has the least room (28.9 ms direct on `main`, limit 30) and segments are several pieces each. The next 10M run shows whether it earns its place.
- **Memory a lease holds** is asserted in `the_candidates_are_small_and_go_with_the_first_page`: at most 2.4 KB before its first page, none after.
- **The search bench's facets rows now include a page's pass that `/facets` doesn't make**: they take their lease with `Lease::new`, which is for a page. They should take it with `FirstRead::Count` (`bench/` is another slice's).
