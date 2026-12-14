# X-crfix-sources decisions (part 1)

SRC-04 and SRC-05 (important, sources), from the 2026-11-13 full code review. The runner made these calls by message. Part 2 (`X-crfix-sources-b`) fixes SRC-06 and WEBFEAT-03.

## SRC-04: a restart doesn't poll early
- **Each poll's time is kept in the plugin's own state, by the client** (`Client::with_state`, which `Kit` always sets). This carries out what `2026-11-01-SRC-0.md` asked of feed plugins ("a feed plugin stores its last poll time where a restart-loop would otherwise poll early"). Every plugin that polls through `Client::poll` or `Client::poll_stream` gets it, with no change in the plugin: Nyaa and Sukebei, Academic, Internet Archive, each Prowlarr indexer and its list, each torrent cache and the full scrape.
  - It is saved when the poll gate opens, before anything is sent, so a poll that fails or is cut short still counts. The value is wall-clock unix seconds, because `Instant` can't be persisted.
  - The key is `poll#` and an FNV-1a hash of the unit (`http::poll_key`). No unit's text is kept: an indexer id or a tracker address can be private. Every key fits `MAX_KEY`. Two units that share a hash only pace each other more, never less.
  - The cost is one state write per poll, and polls are at least a minute apart per unit (the policy floors).
- **The first poll of each unit in a run reads what was saved,** and waits out the rest of the poll interval.
  - A saved time ahead of the clock counts as just now: one interval, not until then.
  - A value that can't be read or parsed waits a whole interval (fail closed: the cap can't be shown to hold).
- **Start-up jitter.** When something was saved, that first poll also waits a uniform random time of up to 30 s (`POLL_JITTER`), and never more than half the interval, so plugins restarted together don't all poll in the same second. Later polls have no jitter. Runner's call, flagged to the owner (§2.19).
  - A unit never polled before (nothing saved: a new source, or a first start) polls at once, with no jitter. A restart loop always finds a saved time, so the jitter covers it.
- **The Usenet daily cap and hourly gate survive a restart.** Prowlarr keeps each Usenet indexer's hits in the last 24 h (at most 48) and its last fully sent poll under `usenet.<id>`, as unix seconds (about 600 B).
  - The entry is written at each hit and each finished poll, and read once per run before the indexer's first `due` check.
  - Hits a day old are dropped on reading. A time ahead of the clock counts as now.
  - An entry that doesn't parse holds the indexer for an hour (fail closed), and the next save replaces it.
  - A store that can't be read holds it for an hour too, and is read again at the next poll. A hold already running isn't pushed back, so a store that keeps failing still lets the indexer be asked once an hour.
  - An indexer that already holds hits this run keeps them, so a value read again can't count a hit twice.
- **Keys count against the plugin's own cap** (1,024). At most 500 indexers, 500 Usenet entries and the list add up to about 1,002. A save that fails (the cap is full, or the store is busy) leaves the in-memory gate as it was before this change.
- **A failed save isn't logged yet.** The client tells `on_unsaved` once per key, until a save of that key lands again, and counts every failure (`Client::failed_saves`). It's told the state key (`poll#…`, `usenet.<id>`), never a unit's text. Nothing listens in this part. Part 2 shows it in the source's health as `last_failure: state_unsaved` (runner's call: no new log event).
- **A key that goes stale stays.** A unit that's gone (an indexer removed) leaves its `poll#` key, and a Usenet indexer its `usenet.` key, until the source is purged. The plugin cap bounds them.
  - The effect, if a manager's indexers churn past the cap: a new indexer's saves fail, so it loses the restart protection (its in-memory gate still holds).
- **Naming.** Step 0 called the keys `poll.*`. The code names them `poll#<hash>`, so no unit's text is in a key.

## SRC-05: every cache held waits instead of failing
- **When every listed cache is held, the plugin waits.** "Held" means backing off or blocked, on its host or its own unit.
  - Before it takes the next lookup, the plugin checks the caches (`TorrentCache::held_until`). If all are held, it waits until the first is ready, inside the shutdown select, and takes nothing.
  - Queued lookups stay in their lanes, so none fails at once. The unverified feeder sees no room and pages nothing, so its cursor no longer walks the table unasked.
  - A stop during the wait ends the run promptly.
- **One cache held among several is still passed over,** not waited out (`2026-11-05-SRC-13.md`).
- **A lookup that found every cache held** (`Miss::Held`, a defensive case) is kept by the plugin and tried first once a cache is ready. It is never dropped.
- **Interest keys are remembered for 10 minutes** (`SEEN_FOR`), at most 4,096. When the set is full, the expired ones go first, then the oldest.
  - A key still counts as seen when its push succeeds. A pushed lookup is now asked rather than dropped for a hold, unless the send-time check refuses it or the plugin stops.
  - Opening a torrent again after 10 minutes, after a failed ask, say, asks again.
  - During a long hold (up to 6 h), a key still waiting in the lane can be queued again after 10 minutes, and each copy costs a request later. The interest lane (256) bounds the copies.
  - Runner's call, flagged to the owner (§2.19).
- **The status page shows the waits.** The torrent cache's stats gain `held`: the times the plugin waited because every cache was held. `skipped` still counts caches passed over. `dropped` still counts lookups refused by a full lane, which is now the only way a lookup is lost without a cache being asked. A lookup that was asked and failed, or that the send-time check withheld, isn't retried, as before. `/metrics` and `docs/metrics.md` are unchanged.

## Tests
Each fails with its part of the change taken out, except two guards that pin behaviour that already held: `a_client_without_state_neither_saves_nor_jitters` and `an_old_saved_poll_waits_only_the_start_up_jitter` (an upper bound).
- `crates/sources/src/http.rs` (`saved_poll_tests`, paused clock):
  - `a_unit_never_polled_before_polls_at_once`, `a_restart_waits_out_the_saved_poll`, `an_old_saved_poll_waits_only_the_start_up_jitter`, `the_start_up_jitter_spreads_first_polls`;
  - `a_saved_poll_ahead_of_the_clock_waits_one_interval`, `an_unparsable_saved_poll_waits_a_whole_interval`, `an_unreadable_saved_poll_waits_a_whole_interval`;
  - `a_failed_save_is_told_once_per_unit_and_polls_as_before`, `a_client_without_state_neither_saves_nor_jitters`, `a_poll_key_holds_no_unit_text_and_always_fits`.
- `a_restart_does_not_poll_early` in `crates/sources-plugins/tests/` `nyaa.rs`, `academic.rs`, `archive_org.rs` and `prowlarr.rs`. A poll saved a minute before the start delays the plugin's first request by the rest of its interval.
- `crates/sources-plugins/src/prowlarr.rs` (`usenet_saved_tests`): `the_hourly_gate_survives_a_restart`, `the_daily_cap_survives_a_restart`, `old_hits_and_times_ahead_of_the_clock_are_read_safely`, `an_unreadable_entry_waits_an_hour_and_no_longer`, `a_reread_entry_doesnt_count_this_runs_hits_twice`, `a_saved_entry_fits_the_state_limits`.
- `crates/sources-plugins/tests/prowlarr_usenet.rs`: `a_restart_keeps_the_usenet_hour` (both Usenet indexers saved as polled five minutes before the start: two list rounds pass without asking either), `a_usenet_hit_is_saved_for_the_next_start`.
- `crates/sources-plugins/tests/torrent_cache.rs`:
  - `every_cache_held_waits_and_drops_nothing`: one cache answers 502. The two lookups behind it stay queued with nothing sent, and are asked once the back-off ends.
  - `a_lookup_queued_while_every_cache_is_held_is_asked_later`: interest pushed during a 403 block.
  - `stopping_while_every_cache_is_held_ends_the_run`.
- `crates/lodestar/src/torrent_cache.rs` (`seen_tests`): `an_interest_key_is_asked_again_after_seen_expires`, `a_full_set_forgets_the_expired_then_the_oldest`.
