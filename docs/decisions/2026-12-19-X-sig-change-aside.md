# X-sig-change-aside decisions

A change that adds payload signatures to the content filter (a report, or a confirmation of a hold) takes effect on stored torrents at the change (§20.3), as a change to your rules and a pack switched on do. Calls were made by message with the runner, and are flagged to the owner under §2.19.

Owns:
- `Store::cs_sigs_for`, `SigAside`, `Store::pin_aside`, `Store::unpin_aside`, `Store::clear_aside_pins` and the signature paths (`Store::report_cs_hashes_aside`, `Store::confirm_cs_aside`, `Store::add_cs_sig`) in `crates/store/src/filter.rs`;
- `put_aside_within` in `crates/store/src/rules.rs`;
- the `aside` holder in `LogStatus` (`crates/store/src/reindex_prune.rs`);
- by the runner's grants:
  - the report and confirmation handlers, `FiltersApi::sig_aside` and the rules search's log check in `crates/api/src/filters.rs`, and `crates/api/tests/sig_change_aside.rs`;
  - `SearchIndex::resyncing` in `crates/search/src/index.rs`;
  - the `aside` value of `reindex_log_pin{by}` in `crates/lodestar/src/metrics.rs` and its row in `docs/metrics.md` (a contract doc);
  - the start's clear of left-over records in `crates/lodestar/src/services.rs`;
- their tests, and this file.

## What's put aside
- **A change that adds payload signatures puts the stored torrents with them aside, in its own transaction** (`flags::LIST_PENDING`): nothing serves them from that moment, and the writer's judgment of what waits holds them or serves them with the marks today's filter gives.
- **Which torrents:**
  - those the search index finds under each signature the change adds (`sig:`);
  - every torrent whose re-index is logged after the one the index had applied, read in the change's transaction, since its index entry may not match the row as stored;
  - and every torrent stored after the id the index had read, put aside in the change's transaction without being read. That id is the lower of the torrent and file indexes' watermarks, as for a change to your rules.
- **Matches are found by the indexed signature; others are judged by the core re-judge,** which the change puts due from the start.
- **The search runs before the store lock** (`FiltersApi::sig_aside`): the signatures the change would add are read first (`Store::cs_sigs_for`), then searched for. In the transaction, the store checks that every signature it adds was searched for.

## The log the change reads
- **The `reindex_log` the transaction reads is held until it commits.** Before it reads its index, the change records, in one statement, the highest entry the prune may have taken so far, under a key of its own (`reindex_reader:aside:<n>`, `Store::pin_aside`). The prune's floor is the lowest `reindex_reader:*` record, so every entry the index applies after that stays.
- **The record goes with the change:** its transaction deletes it; a change that doesn't reach the store lets it go on its way out, a panic included (a guard dropped after the store lock); and the start clears any left once it holds its address, before the API serves (`Store::clear_aside_pins`), so a second copy that can't bind never touches the running one's.
- **A log gone past what the search read sets the core gate:** when an entry after it may be gone, a torrent changed since the search can't be found. Without the record (one that couldn't be written), this is what holds.
- **The holder shows:** `reindex_log_pin{by="aside"}`, the lowest such record (`docs/metrics.md`).

## When the core gate is set
- **The core gate is set** (`gate_core`, X-pack-switch-prompt-b) when a change adds a signature and:
  - there's no search index, or a read failed;
  - the index's documents don't all carry their signature yet (a backfill of the field under way after an upgrade, or an older index serving during a rebuild);
  - the index is catching up with the store (`SearchIndex::resyncing`: a walk in the torrent or the file index that reads every stored torrent again), read before and after the search's refresh;
  - the `reindex_log` past the entry the search read may be gone;
  - it would put aside more than `MAX_ASIDE` (100,000) torrents: more than that many matches, or an index more than that many torrents or re-indexes behind the store (a first build, or a rebuild);
  - or it adds a signature the search didn't look for (one that became a stored torrent's between the search and the change).
- **So it's set only above 100,000 matches, with no index or a read that fails, while the index is filling its signatures, catching up with the store or that far behind, when the log the search read is gone, or for a signature the search didn't look for.** The gate's cost is X-pack-switch-prompt-b's: nothing past what the re-judge has judged is served until its second phase reaches it.
- **A signature added by itself (`Store::add_cs_sig`) sets the gate,** since no search goes with it. Nothing outside tests adds one that way.
- **A change that adds no new signature changes nothing here.**

## A change to your rules
- **It leaves its torrents to the core re-judge when the index is catching up with the store** (read before and after its refresh), **or when the log its search read may be gone:** the search reads the `reindex_log` past its index before the store lock, and checks once the read is done that the prune took nothing past it (`Store::reindex_pruned_through`). Either way it's a read that can't run, as when its query can't.

## Torrents judged by an engine from before the change
- A torrent the writer judged with the engine as it was before the change, and stores after it, is put aside at its write: the change moves the core epoch in its own transaction, and the write checks it (`WriteBatch::core_epoch`). The change then reloads the engine, so later writes are judged with the new signatures.

## Tests
- `crates/store/tests/sig_change_aside.rs`:
  - `a_signature_change_puts_its_matches_aside`: the matches given and every torrent stored after the search, and nothing else; no gate.
  - `a_confirmation_puts_its_signatures_matches_aside`.
  - `a_signature_the_search_did_not_cover_gates_the_core`.
  - `no_search_or_more_than_the_bound_gates_the_core`: no search, more than `MAX_ASIDE`, and a signature added by itself.
  - `a_held_signature_changes_nothing`.
  - `a_row_changed_since_the_search_is_put_aside_too`: a re-index logged after the search.
  - `an_entry_pruned_before_the_change_gates_the_core`.
  - `the_aside_pin_holds_the_log_against_the_prune`: the prune keeps the entries past the record, and the change's transaction deletes it.
  - `each_change_holds_the_log_with_its_own_record`: one change's record never lets another's go, and the start clears what's left.
  - `a_write_judged_before_the_change_is_put_aside`: a write judged by the engine from before the change.
- `crates/store/src/reindex_prune.rs` (`the_status_names_what_holds_the_floor`): the record holds the floor and shows as the `aside` holder.
- `crates/api/tests/sig_change_aside.rs`, through `FiltersApi::apply` and the writer's judgment of what waits (`core_rejudge::judge_pending`):
  - `a_signature_change_puts_its_matches_aside`: the match isn't served from the change and is held once judged; another torrent stays served.
  - `rows_past_the_index_are_put_aside_too`: one stored after the index read is put aside, and served again once judged if it isn't a match.
  - `a_torrent_waiting_to_be_indexed_again_is_put_aside_too`.
  - `a_confirmation_puts_its_signatures_matches_aside`.
  - `with_no_index_a_signature_change_gates_the_core`.
  - `an_index_filling_its_signatures_gates_the_core`.
  - `an_index_catching_up_with_the_store_gates_the_core` (the torrent and the file index), and `a_rule_change_reads_no_index_catching_up_with_the_store`.
  - `a_rule_change_whose_log_is_pruned_before_its_read_leaves_its_torrents_to_the_re_judge`.
  - `the_change_lets_the_log_go`.
- `crates/api/src/filters.rs`:
  - `the_log_a_signature_change_reads_is_kept_until_it_commits`: the log pruned as far as every index has applied it while the change waits for the store lock; the change puts its matches aside with no gate.
  - `a_change_that_never_reaches_the_store_lets_the_log_go`.
  - `a_rule_change_whose_log_is_pruned_after_its_read_puts_its_torrents_aside`: with no gate.
- `crates/lodestar/src/metrics.rs`: the `aside` holder's series.
- `crates/pipeline/src/core_rejudge/tests/stored.rs` (`a_change_to_the_core_judges_a_judged_store_again`): a signature added by itself gates, and the pass serves the torrents it keeps.
- Each rule above was checked by undoing it: a named test fails without it. Three reads have no test of their own:
  - the lower of the two watermarks (both indexes commit together in a test store; it is the read a change to your rules makes);
  - the second check that the index is catching up, after the refresh (a walk can't start between the two reads in a test);
  - the start's clear in `services.rs` (`Store::clear_aside_pins` itself is tested).
