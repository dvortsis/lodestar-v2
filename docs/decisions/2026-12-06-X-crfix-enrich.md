# X-crfix-enrich decisions (part 1)

SRC-01 and SRC-03 (important, sources), from the 2026-11-13 full code review. The runner made these calls by message. Part 2 (`X-crfix-enrich-b`) fixes PIPE-03.

## SRC-01: plugin state lives in the store
- **Every plugin's state is kept in the store's `source_state` table** (architecture §18.1). The pipeline gives each plugin a `StoreState` for its source id. Before this, every plugin got state in memory, so whatever it kept "so a restart doesn't reset it" was lost at each restart:
  - the full scrape's last attempt per tracker;
  - archive.org's cursor, resume point and floor;
  - AniDB's dump time and Steam's warning and sightings;
  - the enrichment runtimes' cursor, the day's count and their hit and miss caches.

  This is what `2026-11-05-ENR-1.md` already said the host does.
- **A purge leaves no state** (§18.1). A plugin's state write can come after its source's purge began: aborting the plugin doesn't cancel a write already queued on the blocking pool.
  - From the moment a purge begins until the source is enabled again, a state write writes nothing. The check runs in the write's own transaction.
  - The purge's end (`finish_source_purge`) also deletes whatever state is left, in its own transaction.
- **AniDB after a restart.** Its last dump time is now kept, but its titles index is still in memory only. So after a restart AniDB has no titles until a day after its last dump, which is as often as AniDB allows the dump to be fetched.
  - Meanwhile it holds the dump's host (`anidb.net`) in its client's limiter until the next fetch is allowed. The identification runtime keeps AniDB's items waiting for that (SRC-03) instead of passing each one over.
  - What a user sees: AniDB identifies nothing for up to a day after a restart, and then catches up.
- **One connection for every plugin's state.** It opens beside the writer's when the pipeline starts.
  - Each state call is one small transaction (one row) under the same busy timeout as the writer's (5 s). A plugin's write takes the lock for milliseconds, far inside the writer's wait, so plugin state can't fail or starve the pipeline's writes.
  - The other way round can happen: a write that holds the lock past 5 s (a long purge step, say) fails the state calls waiting behind it. Every plugin's calls share the one connection, so they all wait behind that one. Callers fail closed: the day's count reads as spent, a cursor or cache entry isn't saved and is tried again, and a plugin's own count (AniDB) refuses the request.
  - Each call runs off the async threads.
  - A store in memory (tests only) can't be opened twice, so its plugins keep their state in memory as before.
  - If the connection can't be opened, the pipeline doesn't start, as for any store error at start.
- **No migration.** Before this change every start began with empty state, and the first start with the store does too. From then on, state is kept.
- **The same limits apply:** 1,024 keys a plugin, and the value cap, as before.
- **How often plugins write.**

  | Plugin | When it writes | How often |
  |---|---|---|
  | Adult enrichment, identification | each lookup: the day's count, the cache bucket, the cursor | paced by the runtime's interval (1 s by default for adult enrichment, with the host limiter's rate under it; the plugin's own, at least 100 ms, for identification), and capped by the day's count (5,000 and 100,000 a day) |
  | Adult enrichment, identification | an item passed over without a lookup (cached, ineligible) | the cursor at most every 30 s, and at the end of a page |
  | Full scrape | each tracker's scrape | at most the tracker's daily full scrapes |
  | archive.org | per page and per run | its poll interval |
  | AniDB | each record request: its day's count, by compare-and-set; each dump fetch | at most 100 records a day; the dump on its interval |
  | Steam | per list fetch | its poll interval |

  - **New: the cursor is no longer written for every item passed over** (`CURSOR_EVERY`, 30 s). A run of cached or ineligible items wrote a row each, unpaced. After a restart the runtime now goes back at most 30 s of such items, and passes over them again without a lookup.
  - Runner's condition: plugin state writes must not starve the pipeline's writes.
- **Tested with a plugin writing its state as fast as it can.** The writer still stores every discovery meanwhile, no write fails on either side, and every state write lands in the store (`the_writer_commits_while_plugins_write_state`).
- **Follow-up: `UserLimits`.** The pipeline still builds every plugin's limits from `UserLimits::default()`, so no user setting for poll interval, host rate or back-off reaches a limiter. No such setting exists yet to carry. No slice in `runner/slices.yaml` covers it: the runner records one. That slice adds the per-source settings and wires them in at the same place (`Pipeline::start_with`).

## SRC-03: a held host spends nothing
- **The runtimes check the plugin's hosts before they take a lookup from the day's count** (adult enrichment ENR-1, identification ENR-10). After the gate and before the count, each reads the client's limiter for the hosts in the plugin's manifest. After the gate, so an item opened while a plugin-wide condition fails (Show adult content off, the kill switch, the source off or unconsented) is still dropped, never kept for the hold and sent later (`2026-11-05-ENR-1c.md`).
  - A host that is blocked or backing off makes the item wait. The causes: a 401 or 403; a 429 or 503 with `Retry-After`; a plugin's own hold (below); failures.
  - Nothing is sent and nothing is counted. The cursor doesn't move and nothing is cached.
  - A background item goes back to the front of the queue. An opened item is kept first in line, as for a spent count.
  - The runtime then rests until the hold ends. In identification the rest never goes past the next retention sweep, which runs every 10 minutes whether or not anything may be looked up (`2026-11-16-ENR-terms.md`). So a source that keeps answering `Retry-After` can't hold claims past their limit.
  - Before this, each item was "asked": the plugin failed at once with nothing sent, the item was passed over, and the lookup was counted.
- **A lookup that fails having sent nothing gives its count back.** "Sent" means the gate let a request through to the egress (`presend`'s outcome).
  - The count goes back by compare-and-set on the stored count: that UTC day's only, never below 0. A count that can't be read or written stays as it is (fail closed).
  - If its host is held by then (the lookup met a block in its client, or the plugin held itself), the item waits as above.
  - Otherwise it is passed over, paced as a lookup. An error a plugin meets before sending is the item's own and would repeat, so it can't hold up the queue. The pacing keeps a plugin that fails at once from racing through a whole round. This refines step 0's "Skipped": the item is passed over and paced, not skipped unpaced. It is flagged to the runner.
  - A lookup the pre-send gate refused before anything went gives its count back too.
  - An identification lookup that times out with nothing sent gives its count back. It is still passed over, so a plugin that hangs on one item can't hold up the rest. The back-off the timeout charges to the host holds the next item.
- **A plugin's own hold is recorded in its client's limiter** (`Client::hold`, a block on the host for the same time), so the runtime's check sees it. Nine identifiers keep such a hold, for a wait the limiter can't see in a status:
  - Wikidata, MusicBrainz, AniList, Open Library, PreDB, srrDB and TVDB: an API error on a 200 (Wikidata's `maxlag`, say), for its `Retry-After` or the plugin's default, capped as before;
  - AniDB: an API error (an hour) or a ban (a day), on its HTTP API's host;
  - Discogs: no requests left in the minute (`X-Discogs-Ratelimit-Remaining: 0`), for the minute.

  Each plugin's own `not_before` stays as a second guard. A later hold only ever extends an earlier one. Before this, a plugin's hold made each lookup fail at once with nothing sent, and the runtime passed the item over.
- **A host blocked for a day.** Possible causes are a wrong API key (a 401 blocks for the back-off ceiling, 6 h, and again after each refusal) or a `Retry-After` of up to 24 h.
  - Items wait for the whole of it, and none of the day's count is spent.
  - The runtime checks the host again when each hold ends. A day's 5,000 lookups (Q15) can no longer go in 83 minutes on requests that never left.
  - The runtime's stats count each turn the host made it wait: `held` in both runtimes, and `deferred` too in identification.
  - **What a user sees:** no host wires these runtimes in yet, so no status page shows them today. When a host does, `held` is the counter to show beside the source, with the limiter's host state (`HostState::Blocked { until }`) for when the hold ends.
- **No metric or log change.** `docs/metrics.md` is unchanged.

## Tests
Each fails with its part of the change taken out.
- `crates/store/src/sources.rs`: `a_purge_leaves_no_plugin_state`. A late write and a compare-and-set after the purge began write nothing; state left over is gone after the purge's end; another source's state is untouched.
- `crates/sources-plugins/tests/anidb.rs`: `a_restart_within_the_day_never_fetches_the_dump_again` now also checks that the dump's host is held until the next fetch is allowed.
- `crates/pipeline/src/adult_enrich.rs` and `identify.rs`, unit tests:
  - `the_cursor_is_saved_after_a_lookup_a_page_or_a_while`.
  - `a_count_is_given_back_from_its_own_day_only`: never below 0, and not from another day's count.
- `crates/pipeline/tests/adult_enrich.rs`:
  - `plugin_state_survives_a_restart`: the pipeline restarts and a plugin reads back what it wrote, from the store's `source_state`.
  - `the_writer_commits_while_plugins_write_state` (above).
  - `a_blocked_host_spends_nothing`: a 429 with `Retry-After: 3600`. One request and one lookup are counted; the items after it, and an item opened meanwhile, wait, and the cursor stays before them.
  - `a_lookup_that_sent_nothing_gives_its_count_back`: a plugin's own hold makes the item wait; a failure with the host ready passes it over. Neither is counted.
  - `an_item_opened_while_held_and_switched_off_is_never_sent`.
- `crates/pipeline/tests/identify.rs`:
  - `a_blocked_host_spends_nothing`, with opened items.
  - `a_blocked_host_keeps_the_backfills_place`: a 503 with `Retry-After: 3600`, in the background.
  - `a_lookup_that_sent_nothing_gives_its_count_back`.
  - `an_item_opened_while_held_and_switched_off_is_never_sent`.
  - `the_retention_sweep_runs_while_the_host_is_held`: a 429 with `Retry-After: 3600`, and a claim falling due meanwhile is swept.
- `crates/sources-plugins/tests/wikidata.rs`:
  - `an_api_error_holds_the_host_in_its_limiter`: the host is blocked for the answer's `Retry-After`, and a second plugin on the same client sends nothing; ready again after it.
- The other eight plugins' hold tests now also check the host is blocked in the client's limiter: `an_api_error_holds_for_its_retry_after` (MusicBrainz, AniList, Open Library, PreDB, srrDB, TVDB), `an_api_error_holds_for_an_hour` (AniDB) and `no_requests_remaining_waits_out_the_minute` (Discogs).
- The runtime tests wait for conditions with a 10 s deadline. The Wikidata test and the cursor test run on tokio's paused clock, which the limiter's clock follows.
- Identification's retention sweep interval is a `Config` field now (`sweep_every`), so the test can shorten it. It is clamped to at most the 10 minutes ENR-terms relies on.
