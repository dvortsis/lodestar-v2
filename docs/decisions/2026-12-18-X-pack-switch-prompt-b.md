# X-pack-switch-prompt-b decisions

Part two of X-pack-switch-prompt: a change that makes the core hold more takes effect on stored torrents at the change (§20.3). Calls were made by message with the runner and are flagged to the owner under §2.19.

Owns: `Store::serves` and the core gate's state in `crates/store/src/lib.rs` and `crates/store/src/filter.rs`; the override list's removal and Undo's override comparison in `crates/store/src/rules.rs`; the core gate in `saved::SHOWN` (`crates/store/src/saved.rs`, which collections read too) and in the live indexer's read (`crates/search/src/index.rs`); putting aside what wouldn't read in a batch the breaker stops (`crates/pipeline/src/core_rejudge.rs`); the gate on a rollback (`crates/store/src/snapshots.rs`); the bound on search's results and counts (`Node::IdAtMost` in `crates/search/src/query.rs`, `compile.rs` and the filter's matchers; `Visibility::id_at_most` and `search::core_gate` in `crates/api/src/search.rs`, with the cursor's fingerprint (`search::cursor_fingerprint`, which facets read too), called by search, facets, Torznab, export, suggestions (`crates/api/src/suggest.rs`) and a live query's first count (`crates/api/src/search_live.rs`)); the `filter_core_gate` insights exception (`crates/api/src/insights.rs`, `crates/api/src/dto/insights.rs`, and the generated `web/src/lib/api/openapi.json` and `schema.d.ts`); their tests; and this file.

## The core gate
- **A change that makes the core hold more sets the core gate** (`CORE_GATE_KEY`), in its own transaction, with the core re-judge of every stored torrent put due:
  - a core rule switched on (`Store::set_core_switch`, which Undo uses too);
  - an override list entry taken out (`Store::remove_override`);
  - a rule set, as Undo writes it, that doesn't keep each override list entry as it is: its id, kind, value, strength, scope, expiry and shadow period (`Store::replace_rule_set_aside`);
  - a rollback whose copy takes core switches, override list entries or payload signatures that differ from its own, or a live store's under the gate, or whose copy was taken with a core re-judge under way (`snapshots::purge_for_restore`).
- **While the gate is set, the store serves the torrents up to `CORE_GATE_AFTER_KEY`:**
  - The change that sets the gate sets it to 0.
  - In its first phase, the re-judge judges only the torrents it judges first, so it stays at 0.
  - In a second phase from the first stored torrent, the re-judge judges every torrent in id order and raises it as it goes: the library returns in id order. A torrent stored meanwhile is served once the re-judge reaches it.
  - Another filter change meanwhile starts the re-judge again and keeps it: what's served stays served.
  - With the gate set and no re-judge under way for this build's core, one starts from the first stored torrent.
- **The gate lifts once the second phase has gone over every stored torrent** (`Store::set_core_rejudge`, `Store::finish_core_rejudge_from`):
  - When the breaker stopped no batch, the re-judge finishes and lifts it.
  - Otherwise it lifts when the re-judge turns to the ranges the breaker stopped. In a batch the breaker stops, what wouldn't read is put aside to be judged at once (`Store::put_aside_under_gate`), so the gate never serves it unjudged. When putting it aside fails, nothing is put aside, the batch is tried again from the same place, and the gate stays set; the failures in a row are counted (`CORE_GATE_FAILED_KEY`), and the re-judge's failure is logged (`pipeline.core_rejudge_failed`).
- **One SQL condition holds the gate** (`CORE_GATE_SQL`, for a row of `torrents` aliased `t`): the gate unset, or the row's id at most `CORE_GATE_AFTER_KEY`.
  - `Store::serves` evaluates it, so every path that serves a stored torrent through `Store::torrent` follows it: search, a torrent's own page, an alert's feed, Torznab and export.
  - `saved::SHOWN` includes it: the alerts badge and lists, and collections' lists and counts.
  - An alert is recorded on a torrent stored while the gate is set; the badge and the alert's list show it once the gate serves the torrent, with no in-app notification for it.
- **Search's results and counts follow the gate** (`search::core_gate`): every path that searches the index for results or counts (search and its hidden count, facets, Torznab, export, suggestions, a live query's first count, and Discover through search) reads where the gate stands once per request and adds `Node::IdAtMost`, a range on the index's `id` field, to the clauses it ANDs onto the query. Hits, totals and facet counts then count only what's served, and the query's cache keys differ with the bound.
  - Only the server builds `Node::IdAtMost`: it renders as text the parser refuses, it neither serializes nor deserializes, and a filter rule's matcher reads it as matching nothing.
  - With the gate unset, a search's query, view and fingerprint carry no bound.
  - A cursor's fingerprint carries no bound (`search::cursor_fingerprint`): a cursor stays good as the bound moves, and each page's torrents are served through `Store::serves`. The result cache keys on the bounded query.
  - Suggestions' words, field values and titles follow it: every title is checked against the bounded query as it's offered, so the title set is built whole and offers every title once the gate lifts.
  - A live query's registration keeps its query unbounded: it counts what arrives from then on, and its first count is bounded.
  - Compare reads its candidates through `discover::shown` and serves each through `Store::serves`.
- **The live indexer indexes whatever the gate says** (`Store::torrent_indexable`): search serves each hit through `Store::serves`, so a torrent the gate holds back is found once the re-judge has judged it, with no re-index.
- **Insights shows where the re-judge stands while the gate is set** (`filter_core_gate`, a warning with `core_gate`: its phase, the id the store serves up to, and the highest stored id; `since` is when the gate was set; once putting aside what wouldn't read has failed three times in a row, `stalled_since` and `failed_attempts`). Its rendering in the web UI is X-core-gate-progress-ui.
- **The window lasts as long as the re-judge.** Re-judging 1,000,000 stored single-file torrents took 31.8 s on one thread, in a release build: about 26 minutes at 50,000,000, and longer with torrents of many files. Reading every stored torrent and its file list took 6.4 s, about 5 minutes at 50,000,000; the first phase reads each one.

## Tests
- `crates/api/tests/core_gate_serve.rs`:
  - `a_core_rule_switched_on_serves_what_the_re_judge_has_judged`: search, detail, feed, Torznab and export serve none at the change and in the re-judge's first phase, the first torrent in its second phase, and both once it finishes;
  - `an_override_entry_taken_out_serves_what_the_re_judge_has_judged`.
  - the first also re-indexes both torrents while the gate is set, and search finds both once the re-judge finishes.
  - both also check, at each step, the search's total, its type facet's counts and Torznab's total, the same query each time;
  - `suggestions_leave_out_what_the_core_gate_holds_back`: a word, a tag value and a title of a torrent the gate holds back, the title from a set built while it was served, and the title offered again once the gate lifts;
  - `a_cursor_outlasts_the_core_gate_moving`: a cursor from one bound answers under another, with nothing past it.
- `crates/api/src/search.rs`: `no_core_gate_leaves_a_search_as_it_is`; `the_core_gate_bound_is_never_parsed_or_saved` (as a search, as a filter rule, and through serde).
- `crates/store/src/saved.rs` (`an_alert_the_core_gate_holds_back_is_shown_once_judged`): the badge count and the alert list.
- `crates/store/src/collections.rs` (`a_collection_leaves_out_what_the_core_gate_holds_back`): the list and the count.
- `crates/api/tests/insights.rs` (`the_core_gate_is_an_exception_until_the_re_judge_finishes`).
- `crates/pipeline/tests/core_gate.rs` (`the_re_judge_serves_in_id_order_and_lifts_the_gate`): the re-judge itself, batch by batch: nothing served in its first phase, in id order in its second, a batch the breaker stops put aside, and the gate lifted when only the breaker's ranges are left.
- `crates/store/src/rules.rs` (`the_core_gate_follows_the_second_phase`): another change keeps what's served, the breaker's phase lifts the gate, and a gate with no re-judge under way starts one from the first stored torrent.
- `crates/store/src/snapshots.rs` (`a_rollback_taking_another_core_is_gated`): a switch, a signature, the live store's gate and a copy taken with a re-judge under way.
- `crates/store/src/rules.rs` (`failing_to_put_aside_under_the_gate_is_counted`): an injected write error.
- `crates/store/src/rules.rs` (`the_core_gate_sql_reads_the_gate_keys`): the SQL condition reads the gate's own settings keys.
- `crates/store/src/rules.rs` (`changes_that_make_the_core_hold_more_set_the_core_gate`): a core rule switched on, a rule set without an entry, an entry that expires sooner and an entry taken out set the gate; switching a rule off, adding an entry and a set that keeps every entry leave it unset; the re-judge finishing clears it.
- `crates/api/tests/golden.rs` finishes the re-judge Undo puts due, then runs its classification cases.
- Each change was checked by undoing it: a named test fails without it.
