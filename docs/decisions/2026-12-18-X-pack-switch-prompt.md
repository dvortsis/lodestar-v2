# X-pack-switch-prompt decisions

Part one of X-pack-switch-prompt: changes to your rules, exceptions, *Always allow* entries and Undo take effect on stored torrents at the change (§20.3). Calls were made by message with the runner and are flagged to the owner under §2.19.

Owns: `crates/store/src/rules.rs`, the filter-change handlers in `crates/api/src/filters.rs`, their tests, and this file.

## What a change puts aside
- **A change works out what it acts on, searches for it, then takes the store lock and works it out again** (`FiltersApi::aside_plan`).
  - When the two agree, the search stands. When they differ, the change searches once more; when they differ again, it puts aside only the hashes the change names.
- **The search covers the index and the torrents stored after its watermark** (`FiltersApi::aside_for`).
  - The index is searched for each query the change acts on, up to the lower of the index's two watermarks.
  - Under a brief lock, the highest torrent id is read, then the ids stored after the watermark up to it.
  - Each of those is read from the store and matched with the change's queries, as the filter's user rules match (`FiltersApi::pre_scan`): its name, files, facts, info hashes and the hashes paired with them, classified with no correction. Each other reading of its name and files (a legacy encoding) is matched too.
  - Reads run in chunks of up to 256 torrents and 16 MiB of path bytes, each under its own brief lock. Matching runs outside the lock.
  - A torrent that won't read, has no file list, or is too large to judge is put aside.
  - `unless` is not applied in this search, so it finds every torrent the rule acts on and some it spares.
  - `MAX_ASIDE` bounds what one change puts aside, across all its queries. A change with more puts nothing aside and is judged by the re-judge of every stored torrent.
  - Reading 100,000 stored torrents this way took 3.3 s (about 33 µs each), in a release build, with single-file torrents: `pre_scan_cost` in `crates/api/tests/rule_aside.rs`, run with `cargo test --release -p lodestar-api --test rule_aside -- --ignored --nocapture`.
- **In the change's transaction, the store puts aside what the search found and every torrent stored after the highest id read.**
- **Removing an exception to one of your rules that hides or holds back, while it's on and not in shadow mode, puts aside what the exception covered:**
  - by torrent: those stored under its hashes, and under a hash paired with one of them;
  - by query: what its query matches, found as above;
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
  - `the_pre_scan_matches_by_hash_and_puts_aside_what_wont_read`;
  - `a_change_past_the_bound_puts_nothing_aside`;
  - `removing_an_exception_puts_aside_what_it_exempted`: by torrent and by query;
  - `removing_an_exception_follows_its_rule_and_kind`;
  - `removing_an_allow_entry_puts_aside_what_it_matches`;
  - `undo_puts_aside_what_it_brings_back`: a rule it brings back, and an exception it drops;
  - `undo_puts_aside_for_dropped_entries_and_changed_rules`;
  - `pre_scan_cost` (ignored): the measurement above.
- `crates/api/src/filters.rs` (`a_change_in_between_is_worked_out_again_under_the_lock`): a rule switched on between the search and the lock is acted on.
- `crates/store/src/rules.rs` (`other_filter_changes_put_their_torrents_aside`): each store change puts aside what it names, in its own transaction, and a failed put-aside keeps neither change.
- Each change was checked by undoing it: a named test fails without it. The API's `MAX_ASIDE` check is an early exit; the store applies the same bound in the transaction.
