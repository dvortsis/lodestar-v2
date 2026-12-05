# X-crfix-search-index: SEARCH-03, SEARCH-04, SEARCH-06, SEARCH-07 and STORE-03 fixes (important, search index)

Runner brief, 2026-12-05. Opus, core work: the search index, the tokenizer, rebuilds and the store's ids.

The findings come from the 2026-11-13 full code review, re-checked against main on 2026-12-04 (runner records r32), and all five are still present. They aren't held, so the text below is the review's own. Line numbers are the review's and have moved.

- **Branch:** `slice/X-crfix-search-index`, from current main.
- **PR title:** `X-crfix-search-index: Code review: SEARCH-03, SEARCH-04, SEARCH-06, SEARCH-07 and STORE-03 fixes (important, search index)`.
- **Owns:**
  - `crates/search/**`;
  - `crates/store/src/schema.rs`, `crates/store/src/sources.rs` and `crates/store/src/lib.rs`;
  - `crates/store/tests/**`;
  - `docs/decisions/*-X-crfix-search-index.md`.

  Anything else needs the runner's grant at step 0, including a metric or event name in `docs/metrics.md`, a banner state in the API or web, and `bench/`.
- **Spec:**
  - `docs/architecture.md` §7 (the store) and §9 (search: the tokenizer, the index, rebuilds and blue/green swap);
  - the search and index decisions under `docs/decisions/`, including X-index-enospc-recover;
  - `docs/metrics.md`;
  - `runner/standards.md`.
- **Communication:** message the runner (`send_message`) for step 0, and send `ready <PR> <full sha>` when it's ready.

## Step 0
Send the runner:

1. **Confirm each finding on main.** Say which still hold as written. SEARCH-06 and STORE-03 were rated "likely", so give the failing test or the trace.
2. **The design for each finding:**
   - **SEARCH-03:** the skip or degrade rule, how a poisoned id is logged and counted once, and how the watermark moves.
   - **SEARCH-04:** NFC before classifying. Bump `TOKENIZER_VERSION`, and say how existing indexes move: the rebuild that the version bump triggers, its cost at 10M, and what users see meanwhile.
   - **SEARCH-06:** read first, or drop and reopen on a step error. Name the fault-injection test.
   - **SEARCH-07:** the free-space check before and during a build, the headroom, the state the banner shows, and the `.building` clean-up.
   - **STORE-03:**
     - the start-up comparison of the store's issued-id high-water mark and `reindex_head()` with the index watermarks;
     - what happens when the index is ahead: raise `id_seq`, delete stale documents, or rebuild;
     - whether ingest durability changes. Weigh `synchronous=FULL` against reserved id blocks, and the cost of each.
3. **The tests:**
   - each must fail without its change;
   - no fixed sleeps: use condition waits with deadlines of at least 10 s, or injected faults;
   - add property cases for the tokenizer (NFD and half-width forms).
4. **The size.** If the whole is over about 3,000 changed lines, propose a split, for example SEARCH-04 and STORE-03 as their own PRs. I'll set up the extra slice ids.

Wait for the runner's go.

## Rules
- **Budgets:** no search-latency or indexing-throughput budget may regress. Name the `bench/` run that shows it, and run it after 15:00Z.
- **No CPU load tests 06:00Z–15:00Z.**
- **Process:** follow `.claude/skills/steward/SKILL.md`, and run the Rust checks in CLAUDE.md before you push. The runner merges.

## Findings (from the review)
#### SEARCH-03 One stored torrent that fails to load stalls indexing, alerts and any rebuild indefinitely
- Severity: important
- Kind: correctness
- Confidence: confirmed
- Where: `crates/search/src/index.rs:1883-1888` (`load`), `:2284-2290` (`catch_up_new`), `crates/search/src/live.rs:220-261` (retry from the committed watermark, no skip), `crates/search/src/rebuild.rs:987-997`; `crates/store/src/lib.rs:1014-1016` (unknown codec, decompress or `filetree::decode` failure is an `Err`)
- What: `load` propagates any store error for one id. The live indexer answers every error by reopening its writer and reading again from the watermark, so a row that fails every time (a corrupt `torrent_files` blob, or a file-tree format a newer build wrote before a downgrade: `CodecError::UnsupportedFormat`) is read again every 30 s for ever. Only an unreadable enrichment record is tolerated (`index.rs:1943`).
- Failure scenario: one bad blob at id N. Every torrent after N is stored but never searchable; `errors` climbs with the same `last_error`; percolation, which follows commits, stops alerting. A rebuild never reaches its snapshot and never swaps.
- Suggested fix: after repeated decode-class failures on the same id, index the torrent without its file tree (or skip it), log and count it once, and let the watermark move.
- Tracked?: not found


#### SEARCH-04 Decomposed (NFD) Japanese and Korean names never match their composed queries
- Severity: important
- Kind: correctness
- Confidence: confirmed
- Where: `crates/search/src/tokenizer.rs:77-88` (`is_cjk` covers U+3040–30FF, which holds the combining voiced marks U+3099/U+309A, and the conjoining jamo U+1100–11FF), `:146-150` (CJK characters skip normalization)
- What: non-CJK text is NFKD-folded with marks removed, but anything `is_cjk` is pushed as is, with no composition first. A name stored decomposed (file names made on macOS commonly are) keeps `カ` + U+3099 instead of `ガ`, and Hangul as jamo instead of syllables. The mark and each jamo count as CJK characters of their own, so the bigrams differ entirely from those of the composed text an input method types. Half-width `ｶﾞ` takes a third path (NFKD) and loses its voiced mark.
- Failure scenario: a torrent named with the NFD form of ガンダム is not found by the query `ガンダム`; an NFD Korean name is not found by its syllables.
- Suggested fix: compose (NFC) before classifying, so both sides produce the same characters; that changes tokens, so bump `TOKENIZER_VERSION`. Add NFD cases to the tokenizer tests and `tests/tokenizer_props.rs`.
- Tracked?: not found


#### SEARCH-06 A rebuild that retries a failed step can drop a torrent from the new index
- Severity: important
- Kind: data-loss
- Confidence: likely (traced by reading; the trigger needs a store read to fail right after another succeeded)
- Where: `crates/search/src/index.rs:2157-2173` (replay: `torrents.reindex_seq = seq` and `delete_term` run before the fallible `torrent_doc(store, …)?`), `crates/search/src/rebuild.rs:966-998` (the `Err` arm keeps the same `Rebuild` and calls `step` again)
- What: the live indexer drops its `Indexer` after any error and reopens from the committed watermarks (`live.rs:220-243`), so half-applied work is discarded. `rebuild_and_swap` does not: on `Err` it pauses and calls `builder.step` again on the same `Indexer`. In the `reindex_log` replay the in-memory `reindex_seq` is advanced and the old document's delete is queued before `torrent_doc` reads the enrichment and source rows. If that read fails (the comment at `rebuild.rs:988` expects "a busy database"), the delete stays queued, the entry counts as applied for the torrent index, and the retry skips it (`seq > torrents.reindex_seq` is false).
- Failure scenario: during a multi-hour rebuild, a replayed entry for torrent T hits a transient store error inside `torrent_doc`. The next commit persists the delete and a `reindex:` watermark past the entry. After the swap T is stored but not searchable until something logs it for reindexing again, or the next rebuild.
- Suggested fix: do every fallible read before `delete_term` and before advancing `reindex_seq`; or on a step error drop and reopen the `Rebuild` from its commit, as the live indexer does. Add a fault-injection test.
- Tracked?: not found


#### SEARCH-07 A rebuild never checks free disk space
- Severity: important
- Kind: gap
- Confidence: confirmed (no free-space call exists in `crates/search`)
- Where: `crates/search/src/rebuild.rs:493-496` (`note_disk` only records a high-water mark), `:966-998` (step errors retried without limit), `:982-985` (a failed commit ends the rebuild as `Failed`, leaving `.building`)
- What: a blue/green rebuild needs roughly the index's size again beside the serving index. Nothing estimates or checks that before starting or while building. When the volume fills, step errors are retried every 30 s for ever, or a commit error marks the rebuild `Failed`; either way the partial `.building` directory stays and keeps the disk full, so the serving index's live commits (and the store, if it shares the volume) fail too.
- Failure scenario: an upgrade bumps `SCHEMA_VERSION` on an Unraid box whose appdata share has less free space than the index size. Mid-rebuild, searching goes stale and the crawler's writes start failing, with only `REBUILD_RETRY` in the log.
- Suggested fix: before building, compare free space with the serving index's size plus headroom; refuse with a clear state for the banner, and delete (or offer to delete) `.building` when a build fails for space.
- Tracked?: not found (`G-rebuild-10M` and `G-v07-scale` measure the high-water mark; nothing guards it)


#### STORE-03 After a power loss the store can fall behind the search index, and nothing detects it: ids are then reused under stale index documents
- Severity: important
- Kind: data-loss
- Confidence: likely (reasoned from SQLite's documented WAL + `synchronous=NORMAL` behaviour and the code; not reproduced)
- Where: `crates/store/src/schema.rs:936-937` (`journal_mode=WAL`, `synchronous=NORMAL`), `crates/store/src/sources.rs:95-99` (`id_seq` is a row in the same file), `crates/store/src/schema.rs:330-335` ("a deleted id is never reused: hot-column slots, index documents and the percolator watermark all key on it"), `crates/search/src/index.rs:2283-2286` (`catch_up_new` reads only `ids_after(watermark)`), `crates/search/src/rebuild.rs:619-650` and `crates/search/src/live.rs:196-240` (open paths: no comparison of the index watermark with the store)
- What: in WAL mode with `synchronous=NORMAL` SQLite does not fsync the WAL at commit, only around checkpoints, so an OS crash or power cut can roll back the most recent committed transactions (consistent, not durable). The Tantivy index commits durably on its own schedule and keeps its watermark in its own commit payload. After such a loss the index watermark W can be above the store's highest id M, and `id_seq.next` and `sqlite_sequence` have rolled back with the store. Nothing at start compares the two. (`lodestar rollback` and the backup instructions move the index aside by hand, `crates/lodestar/src/cli/rollback.rs:350`, `cli/backup.rs:180`; an unclean power-off has no such step.)
- Failure scenario: power cut seconds after a burst of commits that the indexer already committed. On restart new torrents take ids M+1.. again. (a) The indexer never indexes them (ids at or below its watermark): stored but unsearchable until a manual `lodestar reindex`. (b) Search hits for the stale documents resolve by id to the rows of different torrents (name from the index, hash and detail from an unrelated row). (c) Saved-search alerts and hot-column slots keyed by id inherit the mix-up. Silent.
- Suggested fix: at start, before the writer or indexer runs, compare the store's issued-id high-water mark (`id_seq.next - 1`) and `reindex_head()` with the index watermarks. If the index is ahead, raise `id_seq.next` past the index watermark and delete index documents above the store's max id, or discard and rebuild the index. Alternatively make id allocation durable (commit ingest batches with `synchronous=FULL`, or reserve id blocks with a synced write).
- Tracked?: not found (`docs/decisions` has nothing on `synchronous` or power loss for the store; `docs/architecture.md:182` only lists the pragmas).


