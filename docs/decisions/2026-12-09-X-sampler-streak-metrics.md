# X-sampler-streak-metrics decisions

From `docs/decisions/2026-11-23-runner-records-r14.md` (the L3 lane): the escalation lane's stall left about 85k streak records that no metric showed. This slice makes the BEP 51 sampler's failures, streaks and records visible. Counts only: no new wait, and no change to a rate, cap, bound, eviction or the snapshot.

## What the sampler holds (step 0)
- **Failures** are already exported: `dht_sample_failures_total` counts every failed sample, and `dht_sample_cooling_reason{reason}` splits the cooldowns by cause, `first_failure` included (X-sample-cooling-metric).
- **Records.** `Sampler::known()` is the table's size (`states`, at most 200,000): cooldowns (`cooling()`), samples in flight (`inflight()`) and `State::Struck` streaks (`struck()`), so `known = cooling + struck + inflight`. Only cooling and in flight were exported. Struck records hold a table place up to 6 h after their failure without cooling, so they showed nowhere. They are what the L3 lane's 85k were.
- **Streak transitions** (with `dht.sample_backoff_escalate` on) had no counter at all. A streak starts at a first failure (`fail_as`, a 300 s cooldown) and ends in one of six ways, each at one site in `sampler.rs`: a second failure (`fail_as`), a completion (`complete_as`), its `forget` passing (`prune`, or `reserve` for one an abort brought back late), a full split table spilling it (`make_room`), the restart proof sealing it (`seal_in_flight`), or a restore or over-bound refusal clearing it (`restore`, `reserve`).

## The decision
- **Two gauges and one counter family:**
  - `dht_sample_known` and `dht_sample_struck` are gauges, because they're sizes that rise and fall. They are stored on the maintenance tick beside `dht_sample_cooling`, so the three add up with `dht_sample_inflight` as of each tick.
  - `dht_sample_streak_events_total{event}` is a counter, because each event happens once and only ever adds. The sampler counts on the transition and the tick stores the totals, so a scrape sees them as of the last tick.
- **The label set is fixed by the code, never by network input:** `started`, `escalated`, `answered`, `expired`, `spilled`, `sealed`, `dropped` (`StreakEvent` in `crates/dht/src/node/sampler.rs`, re-exported from `node`). No per-node or per-address label.
- **They balance.** Every streak that starts ends in exactly one of the six or is still held, so `started` equals the endings' sum plus the live streaks (the `first_failure` cooldowns, the struck records, and the samples in flight that carry a streak). With the switch off every event stays 0.
- **`sealed` comes after the last tick,** like `dht_sample_cooling_reason{reason="sealed"}`, so a scrape almost never sees it; it's kept so the balance holds in tests. **`dropped`** covers paths that can't happen in practice (sampling waits for seeding), so none goes unseen if one does.
- **Plumbing outside the slice's owns, granted at step 0 by the builder acting as runner (2026-12-09), exactly these edits:**
  - `crates/dht/src/node/mod.rs`: `pub use sampler::StreakEvent;`, and the fields `sample_known`, `sample_struck` and `sample_streak_events` in `Stats`, `StatsSnapshot` and `snapshot()`;
  - `crates/dht/src/node/actor.rs`: in the maintenance tick, beside the `sample_cooling` and `sample_spill_slots` stores, the stores of `known()`, `struck()` and `streak_events()`. Nothing else in either file;
  - an actor-level test in `crates/dht/tests/`.
- **Tests:**
  - `crates/dht/src/node/sampler/streak_tests.rs` drives each event's transition and checks that only its own count moved, and both property tests (`escalate_tests.rs`, `split_tests.rs`) check the balance and that everything stays 0 with the switch off.
  - `crates/dht/tests/sampler_streaks.rs` runs a real node against a peer that never answers samples, and checks that the first failure counts `started` and shows in `dht_sample_known` (switch on), and that nothing counts with the switch off.
  - `sampler_streaks_render_each_event_and_are_documented` (`crates/lodestar/src/metrics.rs`) checks each value renders under its own name and label, every event is exported at 0, and `docs/metrics.md` has the rows and names every label.

## Left open
- **The soak collector's allowlist** (`docs/soak/tools/linux/collect.py`) isn't changed here, so the next lane won't record the new series until it is. The runner follows up.
