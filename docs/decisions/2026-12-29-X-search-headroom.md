# X-search-headroom decisions

**Refined the same day** by `2026-12-29-X-search-plain-scan.md`: words are scanned whole again, so what's below about cutting them and the fence no longer holds. The other changes stand.

The second 10M benchmark on `main` (2026-12-29, `4d19b0749`) had word + filter (32.5 ms p95 direct, 31.3 as `/search`), word + OR'd swarm (29.6 and 32.4) and the cold broad file clause (151.4) at or over their limits of 30 and 150 ms, and phrase (29.1 and 29.2) just under. These searches now do less work for each match. Only the query side changes: no index field, schema, tokenizer, merge or ingest code, and no index has to be rebuilt.

## Where the time went
The slow 5% of each class are the searches with the most matches, and one step a match was most of their time.
- **Filters and swarm clauses:** each check read its column through a dynamic call a document, and every swarm check read the document's torrent id again (`264 (leechers:>=10 | seeders:>=1 trackers:>=2)`: three quarters of the time).
- **Phrases:** Tantivy finds where a document's positions start by adding up the frequencies before it in its block, for each word and document (a third of `"1080p web"`).
- **The cold file clause:** one bit written, and one hard-to-predict branch, a file.
- **`file:(ext:mkv,mp4,avi -path:sample)`,** the next slowest cold clause: Tantivy's union of the extensions read the next 4,096 files each time it was asked about one.

## What changed
- **Checks run on 64 candidates at a time** (`filter.rs`, `Checks`): a column is read once for the block, and the torrent ids once however many swarm checks there are. A document is scored before its checks now, since the scorer has to stand on it.
- **Words beside a clause that is checked against a column are scanned in pieces, as a phrase was** (`lease/scan.rs`, `Pieces`). Refines X-search-one-pass's "other queries keep whole segments".
  - **Only where a score can't depend on where a piece starts** (`adds_alike`). `f32` addition rounds by order, and Tantivy adds a conjunction's scores cheapest clause first, by what each costs once they stand on their first shared document. A union costs less once one of its alternatives has run out, so a later piece could add in another order. Two orders are safe: at most two required clauses (`a + b` is `b + a`), or clauses that each cost the same from any start (words, phrases, `hidden:false`). Other queries scan whole segments, as on `main`: three or more required clauses, one of them a union (`web-dl`, a stem, two types or extensions, an OR'd range). The rule reads the compiled query, where stems and joined words show. The first version of this change missed it: near-equal hits could swap.
  - **A phrase follows the rule too.** `main` cut `"a b" type:movie,tv (size:>1GB | seeders:>5)` into pieces in segments over 524,288 torrents, so its own two search paths could differ in a last bit there. Now both give the whole segment's score.
  - **The first word is fenced** (`seek_guard.rs`, `Fence`): it ends at the piece's end. Without that, two common words that don't meet again (`bluray ext:flac,mp3`) had every piece read on to the segment's end, and took three times as long.
  - **Words with no column to check stay whole.** Pieces gained them nothing, and the fence costs a step a document (one common word on the clone below: 4.5 to 8.0 ms p95).
- **A phrase of words of like frequency is walked by posting blocks** (`phrase.rs`, `Walk`): positions are unpacked a block at a time, through Tantivy's public readers. Beside a word over 16 times rarer, Tantivy's scorer stays, since it can skip. It also stays if the positions file can't be opened again.
- **The search without a lease uses the lease's scan** (`SearchIndex::search_page`), so there is one relevance scan.
- **The file scan writes a word of its bitset once for the ids that share it,** and reads posting blocks as they're unpacked. A size range's ids come bucket by bucket and rarely share a word, so they're written one by one, as before.
- **The negated file clause asks each extension about single files** instead of asking their union for its next match.
- **Memory:** no cache is added. A phrase's walk holds a few KB a word while it runs.

## Results are the same
- **Against `main`, bit for bit** (ids, score bits, totals and their "≈", cursors, explain parts, three pages, the count alone, the search without a lease). `main` scanned whole segments and this branch pieces of 1 document up:
  - 84,470 random queries in 8 minutes, 28,491 of which found something: 79,324 on 60,000 torrents in one segment, the rest on 1 million. No difference in totals, order or score bits. One to four words (some of them pairs) or a phrase, beside up to three clauses: joined words, plurals that reach the stem tier, phrases, ranges, two and three OR'd ranges, types, extensions, file clauses and exclusions.
  - 1,977 more with the shipped piece size on both sides, on 1 million torrents in three segments: none.
  - `main`'s search without a lease can leave out a hit tied with its last one. This branch doesn't. None of these queries met it.
- **`a_score_does_not_depend_on_where_a_piece_starts`** scans joined words, stems, OR'd ranges and three and more scored clauses in pieces of 1 document up, on a segment longer than a union reads ahead (4,096 documents). Without the rule above it fails within 20 cases.
- **`one_pass_gives_what_counting_then_scanning_gave`** now also draws words in pieces and joined words, and holds the search without a lease to the same walk by hand.
- **`a_block_passes_as_its_documents_do`** (every kind of check, columns with gaps), **`a_walk_is_tantivys_scorer`** (matches, scores to the bit, bounds, cost), **`a_fenced_conjunction_stays_in_its_range`**. The existing tests of file scans and of the negated clause cover those two.

## Measured
**After the rule on scores,** 1 million torrents, three alternating runs a side, median p95 in ms, direct / as `/search`:

| Class | `main` | This branch |
|---|---|---|
| word + filter | 3.25 / 3.35 | 2.74 / 2.76 |
| phrase | 3.58 / 4.05 | 2.71 / 2.84 |
| word + OR'd swarm | 3.59 / 3.52 | 2.22 / 2.25 |
| word + swarm filter | 3.27 / 3.33 | 2.18 / 2.25 |
| one common word (eight runs) | 1.38 / 1.69 | 1.58 / 1.66 |
| broad file, cold | 18.2 | 10.4 |

- **Segments of 200,000 aren't cut,** so this shows the checks' and the phrase walk's part. A test (`a_phrase_or_words_beside_cheap_clauses_are_scanned_in_pieces`) holds that the benchmark's kinds of search are still cut in larger ones. Three segments instead of six gave the same picture.
- **Slower: one common word without a lease,** by 0.2 ms (about 15%). `main` read it through Tantivy's own loop, which can't be stopped partway, and the one scan both paths now share can. `/search` always takes a lease, and is level. Left as it is.
- **`file:(size:>100MB)`, cold:** 3.6 to 3.8 on `main`, 3.9 to 4.8 here (5.8 to 6.6 before ids were written one by one again). The limit is 150.

**After it, at 10 million,** from this slice's second review, on such a clone as below (p95 in ms, `main` to this branch): word + filter 21.5 to 14.5 direct, word + OR'd swarm 23.3 to 10.0, word + swarm filter 19.0 to 9.6, phrase 24.5 to 16.8, broad file cold 107.3 to 83.8, and one common word direct 5.6 to 8.1, slower.

**Before that rule,** at 10 million:

p95 in ms, direct / as `/search` runs them. "Clone" is an index of 10,000,000 torrents and 290 million files with the 10M run's layout (six segments of 1.6 million and two of 200,000), made of hard links to the segments of a 2-million-torrent synthetic library, so each big one is there six times. On `main` it gives the 10M run's hit counts and 0.6 to 0.83 of its times. The projection scales this branch's time on the clone by `main`'s own ratio, row by row.

| Class (limit 30) | 10M run, `main` | Clone, `main` | Clone, this branch | Projected at 10M |
|---|---|---|---|---|
| phrase | 29.1 / 29.2 | 24.2 / 23.2 | 17.2 / 16.9 | 21 / 21 |
| word + filter | 32.5 / 31.3 | 21.4 / 18.7 | 13.6 / 13.0 | 21 / 22 |
| word + swarm filter | 22.9 / 26.9 | 18.6 / 18.6 | 9.5 / 9.2 | 12 / 13 |
| word + OR'd swarm | 29.6 / 32.4 | 23.3 / 22.7 | 9.5 / 9.8 | 12 / 14 |
| broad file, cold (limit 150) | 151.4 | 103.2 and 109.1 | 80.2 | 114 |

- **One run a side on a quiet 4-core machine** (`main` twice for the file row), 300 queries a class. Not repeated three times: the time was short. p99, direct, `main` to this branch: phrase 57.5 to 30.3, word + filter 39.3 to 24.6, swarm filter 37.4 to 16.8, OR'd swarm 41.2 to 17.3.
- **The classes this doesn't aim at:** two words 11.5 and 11.5 direct, 11.3 and 10.8 as `/search`; one common word 4.5 and 5.9 direct, 6.3 and 5.9 as `/search`.
- **Longest single searches left:** `mkv files:>=10 size:<500MB` at 53 ms (87 on `main`), which finds nothing and so runs again with the stem tier, and `"web 264"` at 38 (60).
- **The next 10M run decides.** Its machine isn't this one, and word + filter differed by 4 to 6 ms there between the normal profile and the low-resource one, which run the same search.
