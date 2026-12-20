# X-filter-clock-aside-b decisions (#1595)

Filter rules with relative dates follow the clock: the filter clock tick of X-filter-clock-aside (#1584, `docs/decisions/2026-12-19-X-filter-clock-aside.md`) also puts aside the stored torrents whose discovery time crossed a relative date in a filter query, where that can hold them more (architecture §20.3). The runner approved the design at step 0 (2026-12-20).

## What crosses
- **A relative date** is `discovered:` with an age (`discovered:<7d`, `discovered:>30d`). It's the only part of a filter query that reads the clock: `seen:` never matches in the filter, and `time:` reads the discovery time alone. Pack rules and the core read no clock of their own; a pack rule's override can, through its `unless`.
  - A lower bound (`<7d`, discovered at or after `now − 7d`) is left as a torrent ages.
  - An upper bound (`>30d`, discovered at or before `now − 30d`) is entered.
- **Where it's read** (`lodestar_filter::clock_terms`):
  - entries that hold: your rules that hide or hold back, on and not in shadow mode, and Is adult classification rules;
  - entries that release: a rule's `unless`, a pack rule's override `unless`, query exceptions, *Always allow*, overrides in force (their queries and scopes), and Not adult classification rules;
  - a Neutralize entry counts both ways: taking a word away can make a rule that excludes the word hold more.
- **Only a crossing that can hold more is applied:** a holding entry starting to match, or a releasing entry stopping. A `-` reads its term the other way; a term read both ways counts both ways. A crossing that can only release waits for the re-judge of every stored torrent, which judges by today's clock.

## How it's applied
- **The window** runs after the `settings` row `filter.clock.dates.through`, kept apart from #1584's `filter.clock.through`, up to the tick's time. For each age `s` that can hold more, the torrents discovered from the window's start minus `s` to its end minus `s`, both included, so a crossing on either side of a bound is covered.
- **One search per tick:** the ages' bands, joined: the index's matches, and those stored past its watermark, read from the store. A correction or a re-index doesn't change a discovery time, so neither is read again. They're put aside in the tick's transaction, the window's time moves on, and they wait for today's filter, which judges them with the whole engine, the core included.
- **An override's scope or query is put aside the same way.** Its torrents are withheld until today's filter judges them, so the put-aside holds what the core holds. #1584 gates the core when an override ends, because then the override itself is gone and nothing bounds what it let through; here the crossed torrents are bounded by the band, and a relative scope crosses on almost every tick, so a gate would keep the library hidden.
- **More than `MAX_ASIDE` crossed:** a re-judge of every stored torrent starts afresh (with the core gated, for a date in an override), and the window's time moves on. A pass that starts at a time judges each torrent by a clock past it, so it covers every crossing before it; and a band this large is rare, so it doesn't start again each minute.
- **No search can be made** (no index, an index catching up with the store, a read that failed): the window's time stays, so the next tick covers the same window. Meanwhile a re-judge of every stored torrent runs: one starts when none is under way (with the core gated, for a date in an override), and one under way is never started again. The core gate, and the re-judge's progress and stalls, show in Insights' core-gate exception (#1588).
- **An override with a relative age, and no search index,** keeps the core gated for long stretches: each pass gates it, since without an index nothing bounds which torrents crossed, and a crossing left unjudged would show a torrent the filter holds.
- **The first tick that applies relative dates** puts the re-judge of every stored torrent due once, when a date can hold more, since what crossed before it is unknown, and sets the `settings` row `filter.clock.dates` in the same transaction. Torrents are served meanwhile.
- **Restart and a clock set back** are #1584's: the first tick after a restart covers the whole gap, and a clock set back moves the window back with it.

## Cost
- **Measured at 1M** (`CLOCK_DATES_N=1000000 cargo test --release -p lodestar-api --test clock_dates -- --ignored --nocapture`, `cost_of_a_ticks_search`): 1M torrents discovered evenly over two years, hide rules on three ages (7, 30 and 365 days), 300 ticks a minute apart. The search alone, and the whole tick: the rule set read, the search, and the write that puts the crossed torrents aside. A 4-core Intel Xeon @ 2.10 GHz, release build, 2026-12-20.

  | Torrents | Search p50 / p99 (ms) | Whole tick p50 / p99 (ms) | Torrents per band |
  |---|---|---|---|
  | 1M | 2.21 / 4.05 | 3.00 / 5.53 | 2.9 |

- **Projected to 50M:** the search grows with the library (the discovery time is a column, read for every torrent); the rest of the tick doesn't. About 111 ms p50 and 203 ms p99 per tick, about 0.2–0.35 % of one core with one tick a minute. A band holds the torrents discovered in one minute, `s` ago: a few hundred at 50M.
- **With no date that can hold more,** the tick reads the rule set and searches nothing.

## Tests
- `crates/filter/src/clock_terms.rs`: `each_role_tightens_one_way`, `a_negated_term_counts_the_other_way`, `terms_under_both_polarities_and_repeats`, `other_terms_read_no_clock`.
- `crates/api/src/filters/clock.rs`: `each_entry_counts_its_relative_dates_by_role` (a pack rule's override `unless`, and a Neutralize scope both ways, among them), `the_band_covers_the_window_each_age_back`.
- `crates/store/src/rules.rs`: `each_dates_outcome_takes_its_path`, `dates_over_the_cap_fall_back`.
- `crates/api/tests/clock_dates.rs`:
  - `an_older_than_rule_holds_a_torrent_at_the_tick_it_crosses` (the second on either side of the date);
  - `a_newer_than_release_stops_releasing_a_torrent_that_crosses` (an exception, *Always allow* and an `unless`);
  - `a_crossing_that_only_releases_puts_nothing_aside`;
  - `a_negated_date_holds_as_its_torrent_crosses`;
  - `a_restart_applies_the_crossings_meanwhile`;
  - `a_clock_set_back_covers_the_crossings_again`;
  - `the_first_tick_rejudges_once_when_a_date_can_hold_more`;
  - `without_an_index_a_rejudge_runs_and_is_never_restarted`;
  - `an_override_date_without_an_index_gates_once_with_the_rejudge`;
  - `classification_rules_put_aside_a_torrent_that_crosses`;
  - `cost_of_a_ticks_search` (ignored: the measurement above).
- **Each rule was undone once to show its test fails:**
  - a `-` read without flipping fails `a_negated_date_holds_as_its_torrent_crosses`;
  - counting crossings that only release fails `a_crossing_that_only_releases_puts_nothing_aside`;
  - a band that stops a second short of its date fails `an_older_than_rule_holds_a_torrent_at_the_tick_it_crosses`;
  - a tick that searches no band fails five of the tests above;
  - a first tick that doesn't put the re-judge due fails five of them;
  - a tick that can't search starting a re-judge when one runs fails both no-index tests;
  - a tick that can't search moving the window's time fails `without_an_index_a_rejudge_runs_and_is_never_restarted`;
  - a Neutralize entry counted one way, or a pack rule's override `unless` left out, fails `each_entry_counts_its_relative_dates_by_role`.
