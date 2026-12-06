# X-crfix-search-index-b decisions

SEARCH-04 and STORE-03 (important, search index and store), from the 2026-11-13 code review: part 2 of the slice the runner split. Part 1 (SEARCH-03, SEARCH-06, SEARCH-07) is `2026-12-05-X-crfix-search-index.md`. Architecture §7 (the store) and §8 (the tokenizer, indexing, blue/green rebuilds) are affected.

## SEARCH-04: names are composed before they're tokenized

- **Compose, then classify.** A name stored decomposed (macOS file names often are) kept kana and their voiced marks (U+3099, U+309A) as separate chars, and Hangul as conjoining jamo. Each of those counted as a CJK char of its own, so the bigrams never matched the composed text an input method types. `tokenizer::normalize` now composes each run of a starter and what attaches to it (a combining mark, a Hangul vowel or final jamo, a half-width voiced mark, or a char that composes with the one before) before it classifies anything.
  - The run is composed with NFC.
  - A run with half-width katakana (U+FF61–FF9F) is composed with NFKC instead, so `ｶﾞ` is `ガ`; before, NFKD gave `カ` and dropped the mark.
  - Every char a run gives keeps the run's byte range, so a highlight covers the whole of each char it shows.
  - Non-CJK text is folded as before (NFKD, marks removed), so composing first changes nothing there.
- **Fast paths:** ASCII text skips the pass, and so does text that passes `is_nfc_quick` and has no half-width kana. That's nearly every name.
- **Queries go through the same function**, so a typed query and an indexed name always agree, whichever form either is in. Saved searches recompile through it.
- **`TOKENIZER_VERSION` goes from 1 to 2** (runner's call under §2.26, to be flagged to the owner).

### How existing indexes move

- **The next start rebuilds the index once, in the background** (§8 blue/green). `v{schema}-t1` is an older version, so the start builds `v{schema}-t2` beside it. Only the tokenizer changed, so the schema is the same and the old index is writable: it serves every search and its live indexer keeps following the store throughout. Settings shows the usual "rebuilding" status with progress. The swap is atomic.
  - Meanwhile, only decomposed names behave differently: the live indexer already composes, so new torrents match, but an old document of a decomposed name matches only after the swap.
- **Cost at 10M:** the 1M run in this session indexed at about 1,900 torrents a second (the rebuild-time line in the PR's benchmarks), so a 10M rebuild takes about 1.5 hours on this container. The §3 reference machine is faster.
- **Disk:** SEARCH-07's start check applies: 1.25 × the serving index plus 1 GiB free. The §3 budgets put the two indexes at about 1.4 KB a torrent (560 B torrent index, 0.8 KB file index in smart mode), about 14 GB at 10M, so about 18 GB free. With less, the rebuild shows `Failed` with the space text, and the old index keeps serving and following.
- **For the release notes:** "After this update Lodestar rebuilds its search index once, in the background. Search keeps working on the current index while it runs (about 1.5 hours for 10 million torrents) and needs free disk space of about 1.25 times the index's size, about 18 GB for 10 million torrents. Names stored in decomposed form, as on macOS, are then found by the Japanese and Korean words you type."

## STORE-03: a store that fell behind its index is repaired at start

- **The fault:** the store runs WAL with `synchronous=NORMAL`, which is consistent but not durable: a power cut or OS crash can roll back its newest commits. The index commits durably on its own schedule, so after such a loss its watermarks can be past what the store has issued. The store would then issue those ids again: never indexed (they're under the watermark), and found under stale documents. A restored backup does the same.
- **Detect:** `Store::issued()` returns three figures: the highest torrent id ever issued (the most of `id_seq`, the `torrents` rowid sequence and the highest id), the highest `reindex_log` seq ever issued (its sequence or its highest row), and the highest stored id. These are compared with the index's watermarks (`SearchIndex::high_water`: the higher of the torrent and file indexes'). The check reads through a reader connection, and opens a writer only to repair.
- **When it runs:** before anything writes to the store.
  - `Services::start` calls `lodestar_search::repair_store_behind_index` right after its first `Store::open`, before `insights::repair_after_unclean_stop` and `filter_load::sync_sources`, whose blocklist deletions log `reindex_log` entries. Run after them, the repair would raise the sequence past those entries, the index would never apply them, and blocklisted torrents would stay searchable.
  - `lodestar import` calls it before it opens the store, because it issues torrent ids and logs entries too (runner, ruling A). Run after a crash and before the server's next start, it would otherwise issue the lost ids again and hide the fault from that start. No other command issues ids or logs entries; `lodestar reindex` goes through `open_or_rebuild`.
  - If a running server holds the index root's lock, the check leaves the index alone and the command goes on: the server's own start checked.
  - `Serving::open_or_rebuild` runs the same check again as a backstop.
  - The pipeline starts after all of these, so no torrent id is issued first.
- **Repair:**
  - the documents of torrents above the store's highest id are deleted from both indexes of each writable index and committed (`Indexer::drop_above`). Those torrents were lost from the store, and the crawl finds them again under new ids;
  - then `Store::raise_issued` raises `id_seq`, the `torrents` sequence and the `reindex_log` sequence past every index's watermarks, in one transaction. It never lowers them.
  - The index goes first: a start that stops in between still finds the index ahead and repairs again.
  - It logs `search.store_behind_index` (warn) with both sides' ids and seqs.
  - Once repaired, nothing differs, so a later start changes and logs nothing.
- **A build in progress is checked too:** a `.building` index is compared and repaired with the serving one, by the same rules. Above the store's highest id, its documents are deleted. After a `reindex_log` rollback it walks too, because it may have replayed a lost entry. A build reads the store as it is when it reaches each torrent, so the rest of it is already current. A read-only older index (a schema bump) is compared but not written: the store is raised past it, and its stale documents go with it at the swap.
- **A `reindex_log` rollback reads every torrent again** (runner, ruling B). When an index's `reindex_log` seq is past the store's, some of its documents may hold changes the store lost: a deletion, an enrichment, a promotion. They're at or below the store's highest id, so the targeted deletes don't reach them. The repair starts a walk over every id up to the index's watermark (`Indexer::resync`).
  - The walk is the per-field population backfill (`population.rs`), recorded under the reserved name `store_resync`, which is never reported as a field: `PopState::fields` skips it, so `unpopulated` (what the API and the UI list) never names it. It reads each torrent through `load`, as indexing does: `Store::torrent` (nothing for a deleted or unserved row, such as one waiting for the filter), the enrichment and adult rules, and SEARCH-03's skip-on-fault. It re-reads each torrent from the store in bounded batches with the live indexer's other work, replaces its document, and drops those whose torrent is gone. Its cursor commits with the documents, so it resumes after a restart, and it's dropped once complete.
  - It also clears documents whose id has no `torrents` row at all, such as a promotion a power loss rolled back (its item is unverified again, at an id below the store's highest): each step deletes the whole id span it covers, then re-adds what the store has (runner's review, I1).
  - **How long:** the walk takes what's left of each indexer step, and at least an eighth of it (`batch` 1,000), and steps run back to back while it's pending. At 10M that's about 1.5 hours when the crawl is quiet, at the rebuild rate, and up to about eight times that while ingest fills every step.
  - Until the walk reaches a document, that document is what the index had: possibly a torrent the store deleted, or an older enrichment. This happens only after a crash or a restored backup that rolled the store back.
  - The runner's ruling named the blue/green rebuild. A rebuild of the same version doesn't exist: the build and serving folders would share a name, the clean-up removes a `.building` of a complete version, and the swap would rename onto an open folder, which Windows refuses. The walk clears the same documents in place, with no second index and no extra disk (runner approved).
  - A rollback of ids alone, with no `reindex_log` gap, needs only the targeted deletes.
- **Durability is unchanged** (runner): no `synchronous` change.
  - `synchronous=FULL` was rejected because it fsyncs every ingest commit, which costs measurable ingest throughput on the HDD and Unraid arrays Lodestar runs on, all to prevent a rare event that detection repairs.
  - Reserved id blocks (a synced write per block of ids) were rejected because they cover torrent ids but not `reindex_log`, add a second, synced write path to the writer, and still need a check at start for a restored backup.
  - Detect-and-repair costs one small query per start.
- **New event:** `search.store_behind_index`, with UI strings (runner's grant): "Search index repaired after a crash" / "Lodestar found its search index ahead of its database (after a crash or a restored backup) and fixed it. Torrents lost from the database will be found again."

## Tests

- `tokenizer.rs` `decomposed_and_half_width_forms_match_the_composed_text`: NFD ガンダム, half-width ｶﾞﾝﾀﾞﾑ, Hangul jamo and a combining accent give the composed form's tokens.
- `tokenizer.rs` `offsets_of_a_decomposed_name_cover_its_source_bytes`: each token of an NFD name spans the bytes of the chars it shows.
- `tests/tokenizer_props.rs`: an NFD name gives the terms of its NFC form (kana, Hangul, accented Latin), and half-width kana gives the terms of the full-width text.
- `tests/index.rs` `a_decomposed_name_is_found_by_its_composed_query`: NFD and half-width names are found by the composed query, and a decomposed query finds a decomposed name.
- `tests/store_behind.rs` `a_store_that_fell_behind_its_index_is_repaired_at_start` (its own binary, because it counts a process-wide log event): lost torrents, log entries and sequences. The early repair raises both sequences and deletes the stale documents. A deletion logged after it (a blocklist's) is applied, a new torrent is followed, and a second start changes and logs nothing.
- `tests/rebuild.rs` `a_rolled_back_reindex_log_has_every_torrent_read_again`: a restored backup takes the store back past three changes the index applied: a deletion, a torrent that became served, and a rename. After the walk, the deleted torrent is found again, the unserved one isn't, and the renamed one has its old name.
- `index.rs` `the_walk_clears_documents_with_no_stored_row`: a torrent row gone with no log entry loses its documents in both indexes once the walk finishes, and its neighbours keep theirs. It fails without the span delete.
- `index.rs` `a_resync_walk_resumes_after_a_restart_and_is_never_a_field`: a restart partway through resumes from the committed cursor, the walk is dropped once complete, and `unpopulated` never lists it.
- `tests/rebuild.rs` `a_store_behind_a_build_in_progress_is_repaired_before_it_resumes`: the same against a `.building` index; the swapped-in index has no stale documents.
- `crates/store/tests/store.rs` `issued_ids_are_raised_and_never_lowered`.
- Each fails without its change: the tokenizer tests with the composing pass skipped, the repair tests without the raise, without the delete, without the walk or without checking `.building`.
