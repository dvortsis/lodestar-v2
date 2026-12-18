# X-pack-switch-prompt decisions

Part one of X-pack-switch-prompt: changes to your rules, exceptions, *Always allow* entries and Undo take effect on stored torrents at the change (§20.3). Calls were made by message with the runner and are flagged to the owner under §2.19.

Owns: `crates/store/src/rules.rs`, the filter-change handlers in `crates/api/src/filters.rs`, `Engine::user_queries_match`, `Engine::neutralizes` and `Engine::reads_adult` in `crates/filter/src/engine.rs`, their tests, and this file.

## What a change puts aside
- **A change works out what it acts on, searches for it, then takes the store lock and works it out again** (`FiltersApi::aside_plan`).
  - When the two agree, the search stands. When they differ, the change searches once more; when they differ again, it puts aside only the hashes the change names.
- **One change searches at a time** (`PreviewJobs::searching`).
- **A query that won't read:** where it's one of your rules that hides or holds back, which then holds every torrent back, the search finds nothing and the re-judge of every stored torrent judges them. Any other is left out of the search, and the change's other queries are searched for.
- **The search covers the index and the torrents stored after its watermark** (`FiltersApi::aside_for`).
  - The index is searched for each query the change acts on, up to the lower of the index's two watermarks. With no index, every stored torrent is read, within the bound below.
  - The index is searched with each query as the filter reads it (`for_index`):
    - A clause on swarm health (`seeders:`, `leechers:`, `trackers:`, `dht:`) or `seen:` never matches: a rule reads a torrent as never scraped.
    - Where a Neutralize entry is on, what each query excludes is left out: a word the entry takes away counts as absent, so a query that excludes it matches where it's there.
    - Where an Is adult classification rule is on, or a source is always adult, each part of a query that needs an adult torrent (`type:adult`, `adult:`), and each excluded part that reads `type:` or `adult:`, matches everything (`adult_as_any`): the filter reads a torrent's type as adult whatever type it's stored with.
  - Under a brief lock, the highest torrent id is read, then the ids stored after the watermark up to it: enough of them that one more than the bound allows is among them when there are more.
  - At or under the watermark, the torrents whose re-index is pending, and every torrent with a correction of yours, are read too: the index holds the type each was stored with when indexed, and your correction.
  - Each of those is read from the store and matched with the change's queries as the filter judges a stored torrent (`FiltersApi::pre_scan`, `Engine::user_queries_match`): its name, files, facts, info hashes and the hashes paired with them, and each other reading of its name and files (a legacy encoding).
    - It's classified with your Not junk correction, as the re-judge of every stored torrent classifies it.
    - It's read as Adult too where your Is adult correction, an Is adult rule or an always-adult source makes it adult.
    - It's matched in each reading of its text, with the words its Neutralize entries take away and without them.
  - Reads run in chunks of up to 256 torrents and 16 MiB of path bytes, each under its own brief lock. Matching runs outside the lock.
  - A torrent that won't read, has no file list, or is too large to judge is put aside.
  - `unless` is not applied in this search, so it finds every torrent the rule acts on and some it spares.
  - `MAX_ASIDE` bounds what one change puts aside, across all its queries. A change with more puts nothing aside and is judged by the re-judge of every stored torrent.
  - Reading 100,000 stored torrents this way took, in a release build: 3.3 s (about 33 µs each) with single-file torrents, and 13.2 s (about 132 µs each) with torrents of 50 files. `pre_scan_cost` in `crates/api/tests/rule_aside.rs`, run with `cargo test --release -p lodestar-api --test rule_aside -- --ignored --nocapture`.
- **In the change's transaction, the store puts aside what the search found and every torrent stored after the highest id read.**
- **Removing an exception to one of your rules that hides or holds back, while it's on and not in shadow mode, puts aside what the exception covered:**
  - by torrent: those stored under its hashes, and under a hash paired with one of them;
  - by query: what both its query and the rule's match, found as above;
  - by payload signature: what the rule's own query matches, found as above. The store has no lookup by payload signature. The API refuses keyword exceptions; a stored one is handled the same way.
- **Removing an *Always allow* entry puts aside what its query matches,** found as above.
- **Undo puts aside what the rule set it goes back to acts on and the current one doesn't:**
  - each of your rules it brings back, or brings back in another form, that hides or holds back, as for a new rule;
  - each exception to such a rule that it drops, as above;
  - each *Always allow* entry that it drops, as above.
- **Each change and its put-aside are one transaction** (`Store::add_rule_aside`, `Store::update_rule_aside`, `Store::remove_exception_aside`, `Store::remove_allow_aside`, `Store::replace_rule_set_aside`): a failure keeps neither.
- **The re-judge of every stored torrent runs after each change.**

## Tests
- `crates/api/tests/rule_aside.rs`:
  - `a_rule_change_puts_aside_what_it_matches_among_unindexed_torrents`;
  - `with_no_index_every_stored_torrent_is_read`;
  - `a_neutralized_word_counts_as_absent_for_what_a_change_puts_aside`: found by the index and read from the store;
  - `an_is_adult_correction_is_read_for_what_a_change_puts_aside`: for a rule and for removing an *Always allow* entry;
  - `an_always_adult_source_is_read_for_indexed_torrents`;
  - `an_adult_reading_is_read_for_an_excluded_type`;
  - `a_corrected_torrent_is_read_for_what_a_change_puts_aside`: a Not adult correction, under the watermark;
  - `a_pending_reindex_is_read_for_what_a_change_puts_aside`;
  - `swarm_health_reads_as_never_scraped`;
  - `undo_with_a_rule_that_wont_read_searches_for_nothing`;
  - `the_pre_scan_matches_by_hash_and_puts_aside_what_wont_read`;
  - `a_change_past_the_bound_puts_nothing_aside`;
  - `removing_an_exception_puts_aside_what_it_exempted`: by torrent, and by query, where both queries match;
  - `removing_an_exception_follows_its_rule_and_kind`;
  - `removing_an_allow_entry_puts_aside_what_it_matches`;
  - `undo_puts_aside_what_it_brings_back`: a rule it brings back, and an exception it drops;
  - `undo_puts_aside_for_dropped_entries_and_changed_rules`;
  - `pre_scan_cost` (ignored): the measurement above.
- `crates/filter/src/engine.rs` (`user_queries_match_reads_as_the_engine_judges`): an Is adult rule, `also_adult` and a Neutralize entry.
- `crates/api/src/filters.rs` (`a_change_in_between_is_worked_out_again_under_the_lock`): a rule switched on between the search and the lock is acted on.
- `crates/store/src/rules.rs` (`other_filter_changes_put_their_torrents_aside`): each store change puts aside what it names, in its own transaction, and a failed put-aside keeps neither change.
- Each change was checked by undoing it: a named test fails without it. Three have no such test: the count of ids read past the watermark, which needs index hits past it; leaving out a query that won't read and isn't one of your rules, which the API refuses to save; and leaving out what a query excludes inside a file clause. The API's `MAX_ASIDE` check is an early exit; the store applies the same bound in the transaction.
