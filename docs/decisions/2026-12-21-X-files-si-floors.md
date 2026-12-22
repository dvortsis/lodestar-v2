# X-files-si-floors decisions (#1628)

#1619 (`2026-12-20-X-cold-search-503.md`) found why the first search after a start at 46.7M torrents answered `503 search_timeout`: `/search?q=` reads `MB` in 1,000s (X-units-typed), so `size:>50MB` is 50,000,000 bytes, which is never one of the torrent index's size-code floors (X-search-files-6). The edge code then sends every file of its bucket to the file index, whose `size` column is read for them. This slice is the fix for the cause that #1619 left to the runner, built to the runner's ruling (its slice b): SI decimal floors in `files::code_floors`, the two bucket fields' generations bumped, and a backfill on every existing index. It affects the file index's join (architecture §8) and the torrent index's size (§3). These are the runner's calls, flagged to the owner under `docs/owner-decisions.md` §2.19 and §2.26. No owner-set number changes.

## The floors
- **`files::code_floors` adds 1, 2, 5, 10, 20, 50, 100, 200 and 500 of every power of 1,000 that fits a `u64`** (`files::SI_MULTIPLES`, 1 B up to 10^19 B), beside X-search-files-6's floors, which all stay. 172 floors become 221, so 344 codes become 442. The powers of 1,000 to the 0th were floors already.
- **So a bound typed in decimal units on that series is whole codes:** `size:>50MB`, `size:>=2KB`, `size:<1GB`, `size:<=500GB` and spans between two of them (`size:20MB..200MB`, `size:1GB..<2GB`), bare or beside an extension. The torrent index's `file_bucket` and `file_ext_bucket` terms answer them, and the file index isn't read at all.
- **Binary bounds are unchanged:** every earlier floor is kept, so `size:>50MiB` and `size:>100MiB` are still whole codes.
- **Off the series, an edge remains, as before:** `size:>700MB` and `size:<1.5GB` still check their edge code in the file index. The ruling named the 1-2-5 series; each further multiple would add terms for every torrent whose files it splits.
- **`size_code`, `code_range` and `code_plan` now take the floor list** (`code_in`, `range_in`, `plan_in`), so tests compare the X-search-files-6 floors (`floors(false)`) with the new ones on the same sizes. The product uses only the new list.

## Population, not schema
- **The codes are what `file_bucket` and `file_ext_bucket` hold, so both move to generation 3** in `population::GENERATIONS`, as X-search-files-6 did with 2. Under SB-6's contract every existing index backfills both from the store: a walk over the torrent ids it held when it noticed, re-indexing each torrent's document in the torrent index. The file index's documents and its own fields are untouched.
  - **No `SCHEMA_VERSION` bump and no store migration.** No field is added; only what two fields hold changes. An index rebuilt for any other reason (a schema or tokenizer bump, a v0.5.1 upgrade) writes the new codes as it goes and walks nothing.
- **Correct throughout the walk:** until both fields are complete in the snapshot a query reads (`SearchIndex::bucket_terms_ready`), every bucket clause and the negated-word path run on the file index whole, so a torrent the walk hasn't reached can't be missed. Same answers before, during and after (tests below).
- **Resumable, bounded and stoppable, by the existing machinery** (`Indexer::backfill`, unchanged here):
  - the walk's cursor commits in the index's payload with the documents, so a restart resumes from the last commit;
  - each catch-up step re-indexes at most its limit, and at least an eighth of it when new torrents and `reindex_log` entries take the rest, so a busy crawl or import slows the walk without starving it;
  - the walk runs only inside the indexer's steps, so stopping the indexer stops it between two steps, with the cursor at its last commit.
- **Only this build's generation of the codes is read** (`SearchIndex::bucket_terms_ready`): the terms answer only where the index records both fields at this build's generation, as well as complete. A code is a floor's index, so the generation-2 terms number sizes differently. An older-schema index serving read-only during a rebuild reports what it recorded, never reconciled, so its generation-2 terms read `Ready` there; without this check a query would read them with the new codes and find the wrong torrents. The file index answers there instead (the self-review's finding).
- **Code changed:** `crates/search/src/files.rs` (the floors and the functions over them), the two entries in `crates/search/src/population.rs`, and the generation check in `crates/search/src/index.rs` `bucket_terms_ready`. Nothing in the backfill itself.

## Measured at 800,000 torrents
- **Method:** the bench's `search-load` corpus (`build --torrents 800000 --file-share 0.18`, #1619's), built once with `main` at ec0c73e0. Its index was measured as built (the X-search-files-6 codes), then an index was built from the same store with this branch. Cold reads as #1619 measured them: a fresh process opens the index, every index file's pages are evicted (`posix_fadvise(DONTNEED)`), and the search's own compile and search are read from `/proc/self/io` (`read_bytes`) and the major-fault count. Two or three runs each, in fresh processes; the table gives the lowest, and runs of the same query differed by at most 2.6 %. Field sizes are Tantivy's space usage of the live segments. This sandbox's disk timings aren't testerbox's, so reads are compared in bytes, not milliseconds.
- **First search, cold (bytes read; the same torrents found on every row):**

  | query | `main` (generation 2 codes) | this branch, walk not started | this branch, complete |
  |---|---:|---:|---:|
  | `file:(ext:flac size:>50MB)` (12,518 torrents) | 30,208,000 | 29,573,120 | 962,560 |
  | `file:(size:>1GB)` (86,133) | 30,158,848 | 24,190,976 | 2,207,744 |
  | `file:(ext:flac size:>50MiB)` (12,479) | 925,696 | not measured | 966,656 |

  The typed decimal bound now costs what the binary one always did. While the walk runs, a typed decimal clause reads the file index whole and costs about what it did on `main`, where it read the edge code's files from the same column. A binary bound such as `size:>50MiB` takes the same whole-file-index path during the walk, so it should cost about what the first two rows do there, not its 0.9 MB (not measured).
- **Index size:** the torrent index's live bytes went from 243,986,418 to 244,266,485, **+280,067 B, 305.0 → 305.3 B a torrent** (+0.35 B). The file index's documents don't hold the codes, so it doesn't change.

  | part | `main` (B) | branch (B) |
  |---|---:|---:|
  | `file_bucket` postings | 905,190 | 1,015,520 |
  | `file_bucket` terms | 4,146 | 4,958 |
  | `file_ext_bucket` postings | 1,453,332 | 1,618,443 |
  | `file_ext_bucket` terms | 14,526 | 18,340 |

  Only the 18 % of torrents with a file list carry these terms, so that's about 1.9 B for each of them. A corpus with more file lists grows by more.
- **The backfill:** the `main`-built index, opened by this branch with its recorded walk set to the first 100,000 ids, re-indexed them at **3,314 torrents a second** (30.2 s), in the test profile (`opt-level = 1`, not release) while other builds shared the machine's 4 cores. The index's folder peaked 31.4 MB above its 357.2 MB (both indexes) while the old documents waited for merges, and was back to 357.2 MB once the writer's merges finished.

## The backfill's cost at 47M, estimated
- **Time:** at the measured rate, 47,000,000 torrents take about 14,200 s, **about 4 h, with the indexer otherwise idle.** Not measured at that size: merges of a 30 GB torrent index cost more per document than those of a 244 MB one, so take 4 h as the low end. While an import or the crawl keeps the indexer busy, the walk gets as little as an eighth of each step, and takes correspondingly longer.
- **Disk:** every torrent document is rewritten, and an old one's bytes stay until a merge drops its segment. The peak above the index's own size is set by the merge policy, at most about one more torrent index. By the runner's entry-2 numbers that's 30,795,892,749 B at 46,756,786 torrents, so **up to about 31 GB in the worst case**; at 800,000 torrents a walk of an eighth of the index peaked at about the rewritten eighth (above). Not measured at 47M.
- **Searches during it:** every `file:(… size:…)` bucket clause, and `file:(ext:… -word)`, runs on the file index whole, as before X-search-files-5, for the whole walk.
  - **Typed decimal bounds** cost about what they cost on `main` today, cold (table above).
  - **Bounds that were already whole codes get slower for the walk:** binary bounds (`size:>50MiB`, `size:>1GiB`), the decimal-looking binary floors (`size:>100MiB`) and `file:(ext:… -word)`. Cold, they read the file index's columns as a typed decimal bound does now, so at 47M a first search of one of them can meet #1619's 503 for the walk's hours, where today it can't. Warm, they're slower too: X-search-files-6 measured `file:(size:>100MB)` (then binary) at 92 ms whole against 21 ms bucketed, cold, at 10M.
  - #1619's warm-up reads the `size` column at each start meanwhile (below). The 503 is fixed for typed bounds only once the walk completes.
- **Index growth at 47M:** by the 800,000 ratio, about 0.35 B a torrent, about 16 MB. The 50M corpus has its own mix of file lists, so it may differ. Against X-index-bytes' 658.6 B a torrent at 46.8M, that's under 0.1 %.

## The walk's window: accepted (runner's ruling, 2026-12-21, under §2.26)
- **The window, plainly:** an index with this build's schema but the old size codes walks once after upgrading, for **about 4 h at 47M** with the indexer otherwise idle, longer while an import or the crawl keeps it busy. Until the walk completes, every `file:(… size:…)` clause runs on the file index. The first one after the page cache is empty can be slow or return `503 search_timeout`. The answers are right throughout, and nothing needs doing.
- **What was turned down:** reading the old terms for the torrents the walk hasn't reached (two plans, split at the walk's cursor), and storing a floor's value rather than its index as the term, so a later floor renumbers nothing (itself one more walk). Either is a larger change than a one-time window before 1.0 is worth.
- **The start's warm-up runs during the walk, unchanged.** `rebuild::spawn_warmer` starts it on every start and asks nothing about the walk, within the same `WARM_AT_MOST` (1 GiB). The walk rewrites only the torrent index's documents, so the file index's `size` column the warm-up read stays the one searches read. `rebuild::tests::a_start_warms_the_size_column_while_the_bucket_walk_is_incomplete` holds the walk incomplete across a start's warm-up and checks that the column was read whole.
  - It runs once a start and is page cache, so the kernel can drop those pages again during the walk's hours. At 47M the cap binds in or just after that column (#1619's estimate).
- **Who meets the window:** only installs already on a build of `main` with the current index schema (nightlies, the test machine).
- **v0.5.1 installs don't.** Their index has schema 5 and this build's has 9, so they rebuild rather than walk.
  - The new index is built from empty by this build, so it is complete at this build's generations from its first commit, with no walk recorded (`index::population_of`, `PopState::fresh`; `population::tests::a_fresh_index_is_complete_at_this_builds_generations`). Only an index with a commit at another generation gets a walk (`PopState::reconcile`).
  - `upgrade_v051_si_floors.rs` shows it in the real binary: from the v0.5.1 fixture the first start swaps to a rebuilt index with both fields complete, and v0.5.1's `v5-t1` index is deleted. The backfill in that test is a separate, second step: it sets the rebuilt index's record back to generation 2, standing for an install on an older build of `main`.
  - Until the swap the old index serves. It has no bucket terms (`SearchIndex::availability` is `Missing`), so the file index answers its size clauses, as in v0.5.1.
- **No release note (runner, 2026-12-22).** The ruling first asked for a line saying that some file-size searches are slower for a few hours after upgrading. The runner withdrew it, because it would be untrue for everyone who reads the release notes: they come from v0.5.1, which never walks.
- **If it shows on testerbox:** 503s during the walk beyond the first cold query bring the first turned-down option back to the runner.

## Tests
- `files::si_floor_tests::typed_decimal_bounds_are_whole_codes`: every typed `KB`/`MB`/`GB`/`TB` bound on the series (`>`, `>=`, `<`, `<=`, two spans), bare and beside extensions, parses to a bucket clause with no file-index edge (`compile::bucket_edges` is `None`); under the old floors `size:>50MB` had the edge #1619 found; `size:>700MB` and `size:<1.5GB` still have theirs.
- `files::si_floor_tests::the_floors_add_the_si_series`: the old floors are all kept, every SI multiple that fits a `u64` is a floor, and nothing else was added.
- `files::si_floor_tests::every_bound_finds_the_same_files_before_and_after` (property, 1,024 cases): for any bound, closed or open either way, the old floors' plan and the new one find exactly the same sizes, both exactly those in range, and the new plan's edges are never wider than the old one's.
- `tests/files_si_floors.rs`:
  - `typed_decimal_bounds_are_whole_codes_and_match_a_scan`: 432 typed bounds through the whole index, on a corpus with files on and one byte either side of every SI floor and code floor, each finding exactly a scan's torrents with no file-index edge in the compiled query. It fails with the old floors (`size:>1KB` checks an edge).
  - `a_generation_2_index_backfills_the_si_codes_resumably`: an on-disk index recording generation 2 backfills both fields; a step re-indexes at most its limit; reopened after one committed step, it resumes from that step's cursor and walks only the rest; once complete, a reopen walks nothing. Typed bounds find a scan's torrents before, mid-walk, after the restart, after the walk and after the reopen.
  - `every_bound_finds_the_same_torrents_through_the_backfill` (property, 48 cases): random sizes and bounds, bare and with an extension, find a scan's torrents on an index built with the new codes, and on a generation-2 index before its walk, partway through it and after it.
- `files::si_floor_tests::a_backfill_rewrites_real_generation_2_codes`: an index written with X-search-files-6's floors (a test-only switch on `code_floors`), so it holds real generation-2 codes. Read with the new codes under this build's generation it gives wrong answers, which is what the walk must fix. Opened by this build, typed bounds find a scan's torrents before the walk, mid-walk and after it, and after it the rewritten terms answer. It fails if the walk advances its cursor without rewriting the documents.
- `rebuild::tests::a_start_warms_the_size_column_while_the_bucket_walk_is_incomplete`: above. It fails if the warm-up waits for the bucket terms.
- `index::population_tests::a_read_only_index_of_other_size_codes_never_reads_their_terms`: a read-only index recording generation 2, complete, reports `Ready` for both fields, yet a query doesn't read its bucket terms.
- `crates/lodestar/tests/upgrade_v051_si_floors.rs` (the real binary, from the v0.5.1 fixture): the first start rebuilds v0.5.1's index with both fields at this build's generation, complete, and eight typed bounds find the fixture's files. With the index's payload set back to generation 2, as an index built before this change records it (its documents already hold the new codes; the test above covers real old ones), the next start completes the walk without a rebuild, the bounds answer the same, and the start after keeps both fields complete.
- The existing tests over every code floor (`tests/files.rs`, `files::bucket_props`) run over the new floors too, unchanged.

## Not done here
- **Bounds off the 1-2-5 series** (`size:>700MB`, `size:>1.5GB`) still check their edge code in the file index, cold or warm.
- **Not measured on testerbox.** The acceptance test is the 50M gate's cold first search once the walk has completed, and the walk's own time and peak disk at that size; the runner queues it when testerbox is free.
