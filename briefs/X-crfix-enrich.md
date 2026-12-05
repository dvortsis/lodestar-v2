# X-crfix-enrich: PIPE-03, SRC-01 and SRC-03 fixes (important, pipeline and sources)

Runner brief, 2026-12-05. Opus, core work: the ingest pipeline's write path and back-pressure, plugin state on disk, and the enrichment runtimes' rate budget (concurrency). From the 2026-11-13 full code review, re-checked against main on 2026-12-04 (runner records r32). Line numbers below are the review's and have moved. These findings are not held; the text is the review's own.

- **Branch:** `slice/X-crfix-enrich` from current main. **PR title:** `X-crfix-enrich: Code review: PIPE-03, SRC-01 and SRC-03 fixes (important, pipeline and sources)`. If step 0 splits it, the parts are `X-crfix-enrich` (part 1) and `X-crfix-enrich-b` (part 2), and the titles say so.
- **Owns:** `crates/pipeline/src/**`, `crates/sources/src/**`, `crates/sources-plugins/src/**`, `docs/decisions/*-X-crfix-enrich.md`. Anything else (the store crate, `crates/lodestar/src/**` wiring, tests outside these crates, metrics, the logs catalogue) is granted at step 0.
- X-crfix-sources (SRC-04 to SRC-06) follows this slice.
- **Never beside** X-store02-pipe02-fix (shares `crates/pipeline/src/**`; the owner-started reviewer session builds it, and it isn't running now). X-crfix-api-insights (running) chose not to touch `crates/pipeline/src/rollups.rs`; keep out of it too, or ask.
- **Earlier work to read first:** the decisions files for X-sec-cr-sources (r1 to r3) and X-pipe01-fix. They may have closed part of SRC-01 or SRC-03. Say so at step 0 and drop what's closed.
- **Spec:** `docs/architecture.md` (the pipeline, sources and enrichment sections; §18.7 for private sources); `docs/metrics.md`; `runner/standards.md` §5.
- **Communication:** message the runner (`send_message` to `@parent`) for step 0 and `ready <PR> <full sha>`.

## Step 0
Send the runner:
- For each finding, whether it still holds on current main, with file:line.
- **PIPE-03:** the plan for a failed store write: what's retried and how often, what's kept (the batch and its drained counters), the bound on what's held in memory, and how fetching slows while writes fail (back-pressure), with what a user sees (log, metric, status).
- **SRC-01:** how plugins get the store-backed `PluginState`, what it persists across a restart, and how existing in-memory state migrates (or why none needs to).
- **SRC-03:** how a blocked host stops spending the day's count, and what the runtime does instead (wait, skip with a reason).
- The files you expect to change, any owns you need granted, an estimate of changed lines (split if over ~1,500), and the tests (each must fail without its change; fault injection for the store write).
Wait for the runner's go.

## Rules
- No CPU load tests 06:00Z–15:00Z. No fixed sleeps; use a paused tokio clock or condition waits with deadlines of at least 10 s.
- Sources and plugins handle untrusted network input: run /security-review on the diff.
- Check every claim in the PR body and the decisions file against the code and the tests before `ready` (B-7): each test you name exists, runs on CI, and fails without its change.
- Write branch names out in full when pushing (`git push -u origin slice/X-crfix-enrich`).
- Push once per round of fixes. Follow `.claude/skills/steward/SKILL.md`. The runner merges.

## Findings (from the review)

### PIPE-03 A failed store write drops the whole ingest batch with its drained counters, and nothing slows fetching
- Severity: important
- Kind: data-loss
- Confidence: confirmed (behaviour). Keeping the leases is a recorded decision; the rest is not.
- Where: `crates/pipeline/src/writer.rs:726-729` (funnel and rollups drained before the write), `880-897` (batch dropped), `2475-2504` (same after promotions committed)
- What: on a `Store::write` error the batch's fetched torrents (up to `batch_max` 256), rediscoveries, scrape updates, events and the funnel and rollup counters drained for it are discarded. `2026-11-02-R-mem-triage.md` line 87 records that the leases are kept on purpose and calls it "bounded by store failures". But the sweeps got a retry with backoff for the same error class (`2026-11-01-X-pipeline-1101.md`, naming `SQLITE_BUSY` past the busy timeout), and the ingest path has neither. Several other connections write to the same database (`Control`'s events and purge steps, the API, the indexer), each behind a 5 s busy timeout (`crates/store/src/schema.rs:926`).
- Failure scenario:
  - Transient: a purge step or another long write holds the lock past 5 s. One batch of verified metadata is thrown away, its keys are not fetched again this run, and that flush's harvest and loss counts never reach the cohort tables, so the funnel no longer reconciles for those hours.
  - Persistent (disk full): every commit fails; the pool keeps opening up to 400 peer connections and discarding the results, and the lease table grows by up to 256 entries per failed batch until restart.
- Suggested fix: on a write error put the drained cohorts and counters back, retry the batch after a short wait, and pause the pool while writes keep failing.
- Tracked?: partly (lease retention, R-mem-triage). The lost counters and the missing backoff: not found.

### SRC-01 Every plugin gets an in-memory `PluginState`; the store-backed one is never constructed
- Severity: important
- Kind: gap
- Confidence: confirmed (latent)
- Where: `crates/pipeline/src/lib.rs:898-907`; `crates/sources/src/enrich.rs:171-253` (`StoreState`, constructed only in its own test at `:296`); users of `kit.state`: `crates/sources-plugins/src/full_scrape.rs:547-590`, `crates/sources-plugins/src/archive_org.rs:227-229,288,301-307`, `crates/pipeline/src/adult_enrich.rs:580-585,910-960`, `crates/pipeline/src/identify.rs` (same pattern)
- What: `Pipeline::start` builds each plugin's kit with `Arc::new(MemoryState::new())` and `UserLimits::default()`. The V14 `source_state` table and the `StoreState` adapter exist, but nothing outside a unit test ever calls `StoreState::new`. So everything a plugin or enrichment runtime keeps "so a restart doesn't reset it" lives in memory: the full scrape's last attempt per tracker, archive.org's cursor/resume/floor, and the enrichment runtimes' cursor, daily count and hit/miss caches. `docs/decisions/2026-11-05-ENR-1.md:18` states "`StoreState` is the `source_state`-backed `PluginState` the host gives the kit"; the host does not. `UserLimits::default()` also means no user poll or rate setting can reach a limiter.
- Failure scenario: once wired, a restart forgets "scraped at T": the tracker is full-scraped again inside the same day (the three guards in `full_scrape.rs:10-16` all reset together, since the other two are the in-memory limiter). The adult-enrichment day count restarts at 0, so the owner's 5,000 lookups a UTC day (Q15) can be exceeded by restarting, and the 30-day/7-day caches are lost, so every item is asked again. Archive.org restarts a day back.
- Suggested fix: build the kit with `StoreState::new(store, id)` for every plugin in `Pipeline::start`, and add one pipeline-level test that restarts the pipeline and reads a plugin's state back. The existing restart tests (`tests/full_scrape.rs:234`, `tests/archive_org.rs:280`, `pipeline/tests/identify.rs:845`) pass a shared state by hand, so they pass on wiring production does not have.
- Tracked?: `docs/decisions/2026-11-01-SRC-0.md:18` assigns it to "SRC-1, SRC-4 and SRC-5"; none did it. No slice found in `runner/slices.yaml`.

### SRC-03 While a service's host is blocked, the enrichment runtimes pass items over and spend the day's count without sending anything
- Severity: important
- Kind: correctness
- Confidence: confirmed by reading (latent; no test pins it)
- Where: `crates/pipeline/src/adult_enrich.rs:773-812` and `:656-661`; `crates/pipeline/src/identify.rs:735-772` and `:636-640`; the fail-fast it meets: `crates/sources/src/http.rs:833-844` (`acquire` returns `HttpError::Blocked` at once), `crates/sources-plugins/src/stashdb.rs:253-259`, `tpdb.rs:223-229`, `wikidata.rs:246-262`
- What: `one()` takes a lookup from the day's budget (`Budget::take`) and then calls the plugin. When the limiter has the host blocked (a 401 or 403 blocks for `backoff.max`, 6 h; a 429 or 503 with `Retry-After` for up to 24 h), or Wikidata's own `not_before` hold is running (up to an hour after a `maxlag` answer), the plugin returns `Err` immediately. The runtime treats any `Err` as `Step::Asked`: the cursor is saved past the item (`background.done`), nothing is cached, and the next item follows after `interval` (1 s or 2 s). No code checks the host's state before taking the budget (`HostState` appears in neither run loop; `identify::timed_out` knows the problem and guards only its own charge).
- Failure scenario: StashDB answers one 429 with `Retry-After: 3600`. For the next hour the backfill "asks" an item a second: 3,600 items are passed over until the next round (a round rests a day), and 3,600 of the 5,000 daily lookups are spent on requests that never left. With a wrong API key the whole 5,000 go in 83 minutes, every day. For Wikidata each `maxlag` hold skips one item per 2 s it lasts. In `identify`, a host in ordinary back-off costs one skipped item and one count per 60 s lookup timeout.
- Suggested fix: before `Budget::take`, read `kit.http.limiter().state(host)` for the plugin's endpoints and return `Step::Wait` (item back to the front of the queue) while it is not `Ready`; map a plugin's "held" error to `Step::Wait` as well. Add a test with a 429 + `Retry-After` fixture that asserts the cursor and the count do not move.
- Tracked?: not found.

