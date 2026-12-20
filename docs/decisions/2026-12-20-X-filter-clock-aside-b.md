# X-filter-clock-aside-b decisions (#PR)

Filter rules with relative dates follow the clock: the filter clock tick of X-filter-clock-aside (#1584, `docs/decisions/2026-12-19-X-filter-clock-aside.md`) also puts aside the stored torrents whose discovery time crossed a relative date in a filter query, where that can hold them more (architecture §20.3). The runner approved the design at step 0 (2026-12-20).

## What crosses
- **A relative date** is `discovered:` with an age (`discovered:<7d`, `discovered:>30d`). It's the only part of a filter query that reads the clock: `seen:` never matches in the filter, and `time:` reads the discovery time alone. Packs and the core read no clock.
  - A lower bound (`<7d`, discovered at or after `now − 7d`) is left as a torrent ages.
  - An upper bound (`>30d`, discovered at or before `now − 30d`) is entered.
- **Where it's read** (`lodestar_filter::clock_terms`):
  - entries that hold: your rules that hide or hold back, on and not in shadow mode, and Is adult classification rules;
  - entries that release: a rule's `unless`, query exceptions, *Always allow*, overrides in force (their queries and scopes), and Not adult classification rules.
- **Only a crossing that can hold more is applied:** a holding entry starting to match, or a releasing entry stopping. A `-` reads its term the other way; a term read both ways counts both ways. A crossing that can only release waits for the re-judge of every stored torrent, which judges by today's clock.

## How it's applied
- **The window** is #1584's: after `filter.clock.through`, up to the tick's time. For each age `s` that can hold more, the torrents discovered from the window's start minus `s` to its end minus `s`, both included, so a crossing on either side of a bound is covered.
- **One search per tick:** the ages' bands, joined, are searched in the index as a rule change's matches are (`FiltersApi::aside_for`): the index's matches, and those stored past its watermark, re-indexed or corrected, read from the store. They're put aside in the tick's transaction and wait for today's filter, which judges them with the whole engine, the core included.
- **An override's scope or query is put aside the same way.** Its torrents are withheld until today's filter judges them, so the put-aside holds what the core holds. #1584 gates the core when an override ends, because then the override itself is gone and nothing bounds what it let through; here the crossed torrents are bounded by the band, and a relative scope crosses on almost every tick, so a gate would keep the library hidden.
- **When the search can't vouch for them** (no index and too many stored torrents to read, an index catching up with the store, or more than `MAX_ASIDE` in all), the re-judge of every stored torrent is put due; for a date in an override, the core is gated.
- **The first tick that applies relative dates** puts the re-judge of every stored torrent due once, when a date can hold more, since what crossed before it is unknown, and sets the `settings` row `filter.clock.dates` in the same transaction. Torrents are served meanwhile.
- **Restart and a clock set back** are #1584's: the first tick after a restart covers the whole gap, and a clock set back moves the window back with it.
- **With no date that can hold more,** the tick searches nothing.

## Cost
- **Measured at 1M** (`CLOCK_DATES_N=1000000 cargo test --release -p lodestar-api --test clock_dates -- --ignored --nocapture`, `cost_of_a_ticks_search`): 1M torrents discovered evenly over two years, three ages (7, 30 and 365 days) in one search of a 60 s window, 300 ticks. A 4-core Intel Xeon @ 2.10 GHz, release build, 2026-12-20.

  | Torrents | Tick search p50 (ms) | p99 (ms) | Torrents per band |
  |---|---|---|---|
  | 1M | 2.27 | 4.33 | 2.9 |

- **Projected to 50M** (linear: the discovery time is a column, so the search reads it for every torrent): about 114 ms p50 and 216 ms p99 per tick, about 0.2–0.4 % of one core with one tick a minute. A band holds the torrents discovered in one minute, `s` ago: a few hundred at 50M.

## Tests
- `crates/filter/src/clock_terms.rs`: `each_role_tightens_one_way`, `a_negated_term_counts_the_other_way`, `terms_under_both_polarities_and_repeats`, `other_terms_read_no_clock`.
- `crates/api/src/filters/clock.rs`: `each_entry_counts_its_relative_dates_by_role`, `the_band_covers_the_window_each_age_back`.
- `crates/store/src/rules.rs`: `each_dates_outcome_takes_its_path`, `dates_over_the_cap_fall_back`.
- `crates/api/tests/clock_dates.rs`:
  - `an_older_than_rule_holds_a_torrent_at_the_tick_it_crosses` (the second on either side of the date);
  - `a_newer_than_release_stops_releasing_a_torrent_that_crosses` (an exception, *Always allow* and an `unless`);
  - `a_crossing_that_only_releases_puts_nothing_aside`;
  - `a_negated_date_holds_as_its_torrent_crosses`;
  - `a_restart_applies_the_crossings_meanwhile`;
  - `a_clock_set_back_covers_the_crossings_again`;
  - `the_first_tick_rejudges_once_when_a_date_can_hold_more`;
  - `without_an_index_the_crossed_torrents_are_read_from_the_store`;
  - `cost_of_a_ticks_search` (ignored: the measurement above).
- **Each rule was undone once to show its test fails:**
  - a `-` read without flipping fails `a_negated_date_holds_as_its_torrent_crosses`;
  - counting crossings that only release fails `a_crossing_that_only_releases_puts_nothing_aside`;
  - a band that stops a second short of its date fails `an_older_than_rule_holds_a_torrent_at_the_tick_it_crosses`;
  - a tick that searches no band fails five of the tests above;
  - a first tick that doesn't put the re-judge due fails five of them.
