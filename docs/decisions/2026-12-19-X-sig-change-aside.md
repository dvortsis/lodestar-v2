# X-sig-change-aside decisions

A change that adds payload signatures to the content filter (a report, or a confirmation of a hold) takes effect on stored torrents at the change (§20.3), as a change to your rules and a pack switched on do. Calls were made by message with the runner, and are flagged to the owner under §2.19.

Owns:
- `Store::cs_sigs_for`, `SigAside` and the signature paths (`Store::report_cs_hashes_aside`, `Store::confirm_cs_aside`, `Store::add_cs_sig`) in `crates/store/src/filter.rs`;
- `put_aside_within` in `crates/store/src/rules.rs`;
- by the runner's grant: the report and confirmation handlers and `FiltersApi::sig_aside` in `crates/api/src/filters.rs`, and `crates/api/tests/sig_change_aside.rs`;
- their tests, and this file.

## What's put aside
- **A change that adds payload signatures puts the stored torrents with them aside, in its own transaction** (`flags::LIST_PENDING`): nothing serves them from that moment, and the writer's judgment of what waits holds them or serves them with the marks today's filter gives.
- **Which torrents:**
  - those the search index finds under each signature the change adds (`sig:`);
  - every torrent whose re-index is logged after the one the index had applied, read in the change's transaction, since its index entry may not match the row as stored;
  - and every torrent stored after the id the index had read, put aside in the change's transaction without being read. That id is the lower of the torrent and file indexes' watermarks, as for a change to your rules.
- **Matches are found by the indexed signature; others are judged by the core re-judge,** which the change puts due from the start.
- **The search runs before the store lock** (`FiltersApi::sig_aside`): the signatures the change would add are read first (`Store::cs_sigs_for`), then searched for. In the transaction, the store checks that every signature it adds was searched for.

## When the core gate is set
- **The core gate is set** (`gate_core`, X-pack-switch-prompt-b) when a change adds a signature and:
  - there's no search index, or a read failed;
  - the index's documents don't all carry their signature yet (a backfill of the field under way after an upgrade, or an older index serving during a rebuild);
  - it would put aside more than `MAX_ASIDE` (100,000) torrents: more than that many matches, or an index more than that many torrents or re-indexes behind the store (a first build, or a rebuild);
  - or it adds a signature the search didn't look for (one that became a stored torrent's between the search and the change).
- **So it's set only above 100,000 matches, or while the index is missing, filling its signatures or that far behind.** The gate's cost is X-pack-switch-prompt-b's: nothing past what the re-judge has judged is served until its second phase reaches it.
- **A signature added by itself (`Store::add_cs_sig`) sets the gate,** since no search goes with it. Nothing outside tests adds one that way.
- **A change that adds no new signature changes nothing here.**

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
- `crates/api/tests/sig_change_aside.rs`, through `FiltersApi::apply` and the writer's judgment of what waits (`core_rejudge::judge_pending`):
  - `a_signature_change_puts_its_matches_aside`: the match isn't served from the change and is held once judged; another torrent stays served.
  - `rows_past_the_index_are_put_aside_too`: one stored after the index read is put aside, and served again once judged if it isn't a match.
  - `a_torrent_waiting_to_be_indexed_again_is_put_aside_too`.
  - `a_confirmation_puts_its_signatures_matches_aside`.
  - `with_no_index_a_signature_change_gates_the_core`.
  - `an_index_filling_its_signatures_gates_the_core`.
- `crates/pipeline/src/core_rejudge/tests/stored.rs` (`a_change_to_the_core_judges_a_judged_store_again`): a signature added by itself gates, and the pass serves the torrents it keeps.
- Each rule was checked by undoing it: a named test fails without it. The lower of the two watermarks has no test of its own (both indexes commit together in a test store); it is the read a change to your rules makes.
