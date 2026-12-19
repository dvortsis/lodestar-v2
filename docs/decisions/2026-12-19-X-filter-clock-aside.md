# X-filter-clock-aside decisions (#PR)

Filter changes that come with time take the paths a change in Settings takes (architecture §20.3, §20.5). The runner approved the design at step 0 (2026-12-19).

## The changes and their paths
- **An override reaching its end gates the core,** as taking the override out in Settings does (`Store::remove_override`). The re-judge of every stored torrent then judges each torrent with the whole filter: the re-judge holds again what the core, a pack or one of your rules holds.
- **One of your rules leaving shadow mode puts aside what its query matches,** as adding the rule does (#1555's rule plan): the index is searched for it before the store lock, and its torrents wait for today's filter. A search the index can't vouch for, or more than `MAX_ASIDE` torrents, leaves them to the re-judge of every stored torrent, as for a rule added in Settings.
  - A rule changed or taken out between the tick's read and its write is left to that change, which applied it.

## The tick
- **Where:** a task in the server (`crates/lodestar/src/filter_clock.rs`) calls `FiltersApi::clock_tick`, which has the index the rule plan searches.
- **When:** once at start, as soon as the index isn't catching up with the store, then every 60 s.
- **What it costs:**
  - with nothing due: two `EXISTS` reads of `override_list` and `filter_rules`, and no write;
  - with something due: one index search per rule leaving shadow mode, and one store transaction.
- **Restart:** the `settings` row `filter.clock.through` records the time applied up to. Each tick applies the window after it up to the tick's time, both ends as the engine compares them, and moves the row in the same transaction. A restart's first tick applies what fell due while the server was down, each change once. The row never moves back.
- **First tick (no row yet):** the window starts at the beginning, so every override end and every shadow end already due is applied once. One gate covers every override that has ended.
- **A failed tick** logs `filters.clock_failed`, and the next tick applies the same window.
- **On disk:** one `settings` row, no schema change.

## Tests
- `crates/api/tests/clock_aside.rs`:
  - `an_override_reaching_its_end_gates_the_core_and_its_rule_holds_once_judged`;
  - `a_tick_with_nothing_due_changes_nothing`;
  - `an_override_end_is_applied_once`;
  - `a_rule_leaving_shadow_mode_puts_its_matches_aside`;
  - `a_restart_applies_what_fell_due_meanwhile`;
  - `a_first_tick_applies_every_change_already_due`;
  - `removing_an_override_holds_what_a_rule_holds` and `removing_an_override_holds_what_a_pack_holds`.
- `crates/store/src/rules.rs`: `the_clock_window_runs_from_the_recorded_time`, `a_rule_changed_since_it_was_read_is_left_to_its_change`.
- **Each rule was undone once to show its test fails:**
  - a tick that doesn't gate fails the override-end and first-tick tests;
  - a tick that puts nothing aside fails the shadow-end and restart tests;
  - a window that ignores the recorded time fails `an_override_end_is_applied_once`;
  - a first window that starts at the tick's time fails `a_first_tick_applies_every_change_already_due`;
  - taking an override out without the gate fails both removal tests.
