# X-import-verify-refetch decisions

Imported torrents whose metadata isn't verified now get their verified info dicts, at a bounded rate. #1559 (IMP-01) let a verified dict upgrade a complete-but-unverified import, but nothing asked for one. The crawler skips hashes it already stores, and the torrent cache only looked up partial file lists. So a 10M–50M import stayed unverified unless someone uploaded each `.torrent` by hand. The runner's step-0 rulings are A–F below; all are performance calls the runner makes under `docs/owner-decisions.md` §2.26, with no owner question.

## What's wanted (`crates/store/src/wanted.rs`)
- **A predicate, not a set.**
  - A row is wanted when a verified dict would upgrade it, and its key may be looked up in public.
  - It must have a partial file list (`FILES_PARTIAL`, imported or a crawler backfill row), or be an import (`IMPORTED`) whose quality isn't verified by IMP-1's read rule (unknown, unverified or conflicting).
  - It must have no `flags::PRIVACY` bit, no private unverified item under either swarm hash, and no tombstone or quarantine row under either.
  - These are `partial_hashes`' exclusions, so §18.7 holds as before. Both forms of the gate, the walk's SQL and the point check, are tested for each exclusion under either of a hybrid's hashes (`every_privacy_and_hold_exclusion_holds_for_both_reads`), since `partial_hashes`' own tests no longer cover a live path. The feeder's floor and held-set check before leasing is tested end to end (`a_key_on_the_floor_is_never_queued`).
  - A verified upgrade takes a row out by itself, and nothing is held in memory. At 50M rows that's no wanted set, filter or index.
- **A private source that reports an already-stored hash** puts its claim on the torrent (`torrent_claims`), not in an unverified item, so it doesn't keep the row out. That's the same rule as `partial_hashes` and the cache's check today, kept here; a change would be its own slice.
- **The walk** (`Store::wanted_between`) reads ids in windows of 1,000, wanted or not, so a mostly verified store costs no more per read than a mostly wanted one.
- **The walk's place is three keys in `settings`** (ruling A: new keys, not a format change): `verify_feed.cursor`, `verify_feed.pass_started` and `verify_feed.rest_until`. A restart carries on where it was. The place is saved below the walk's keys still in flight: a restart drops them from the saved queue (`saved_refetch`), so it reads them again, not a pass later. A sighted key can be anywhere in the table, so it never moves the saved place back.

## The have-filters don't change (ruling B)
- **Wanted rows stay "stored"** in the coordinator's have-filter and the workers' filter. Their sizes, false-positive contract and rebuilds are untouched. A Bloom filter can't remove a key, so a wanted filter would need rebuilds, and about 60 MB more at 50M keys.
- **Two ways in instead:**
  - **The walk** over every wanted row, so a dead swarm still gets one try a pass.
  - **The crawler's sightings.** A sighting of a stored hash already reaches the writer as a touch, and `Written.touched` returns each row's id. The writer offers each id to the feeder with a `try_send` that never waits; with the queue full (100,000) the id is dropped and counted as `reason="queue_full"`. The feeder takes only as many sightings a tick as it has room to queue, so the rest wait in the queue rather than being dropped uncounted. The feeder checks the id on its own connection and takes sighted rows first, since their swarms are evidently alive. A sighted row isn't queued again within a day.
- **Why the check isn't in the writer: measured.** Release build, a 200k-row store where every row is an unverified legacy import (the worst case), batches of 2,000 touches, alternating sides, three runs each:
  - checking every touch inside `Store::write`: 2.4 µs a touch without, 15.1 µs with (+520%), after rewriting the check as point reads. The first version, with correlated subqueries, was +1,660%.
  - budgeted to the feeder's free room: +8–12% even at one check a batch. The cost was fixed per batch: +8.5% at a budget of 1, +10% at 4, +12% at 16, +25% at 64.
  - **Not the statement cache:** raising rusqlite's from 16 to 32 or 128 changed nothing.
  - **What helped:** the bulk-import page cache brought it to +0.5–2.5%. So it was cold pages: the check reads tables the touch path never touches (`import_quality`, `unverified_items`, `tombstones`, `quarantine`) inside the writer's transaction.
  - Over the runner's ~5% bar either way, so the check runs on the feeder's connection. The writer's added cost is one non-blocking send per touched id. The measuring example isn't kept (runner).
- **In-memory stores** (tests only) can't be reopened, so they run no feeder. The two refetch tests in `crates/pipeline/tests/pipeline.rs` (`partial_imports_are_refetched`, `refetches_stay_out_of_the_funnel`) moved to file-backed stores for that reason (runner).
- **A feeder whose connection fails to open** leaves imports as they are until the next start. It isn't logged: a new log event needs a catalogue entry, and the writer's own connection opened a moment before.

## Local only (ruling C)
- **A remote worker's record can't upgrade a complete import (WK-9),** so a wanted key is fetched by the built-in worker only.
- **The rule needs no new field:** `Lease::local_only()` reads the lease's own `strategy` and `cohort`: strategy 200 (`LOCAL_ONLY_STRATEGY` = the pipeline's `strategy::REFETCH` = the pool's `WANTED`) in the refetch cohort (`LOCAL_ONLY_COHORT` = `REFETCH_COHORT` = the pool's `WANTED_COHORT`, `i64::MAX / 3600`, an hour no discovery has). Tests pin them together. Nothing about leases is stored.
- **Three rules in `crates/cluster/src/leases.rs`:**
  - a remote claim on such a waiting key gets `Claimed::Held`, as a key held here does, so workers see nothing new;
  - `regrant_pending_except` never picks a remote target for it;
  - a remote worker's claim never carries the local-only strategy onto a lease: it's leased as strategy 0, so a remote lease is never local-only.
  - Each has a test that fails with its check undone.
- **Today a wanted key's `LOCAL` lease is never parked:** local leases don't expire, reconcile skips them, and the two local requeues only take keys that were already waiting or handed back.
  - If one ever were parked while the cluster serves, it would wait for the built-in worker's next take of parked keys, or for the next pass. That's bounded and harmless.
- **The cluster-worker test in the brief became "a wanted key is never leased to a remote worker"** (runner).

## Rate (the runner's ruling, §2.26)
- **The pool (`crates/sources/src/pool.rs`):**
  - **One lookup per key:** a wanted key is lost after one lookup, so a dead swarm frees its slot after `lookup_wait` (30 s).
  - **A floor:** an eighth of `max_lookups`, at least one slot (32 of 256 at the default intensity), even while the crawl is saturated.
  - **A ceiling:** a quarter of `max_lookups`, borrowed only while no crawl key waits. A crawl key takes a free slot first; no lookup is ever taken back, since each lasts at most `lookup_wait`. There's no setting.
  - **Its own queue:** wanted keys wait apart from the crawl's backlog and never take coordinated-admission permits; their share is bounded here instead.
  - **The floor comes first in every dispatch round,** ahead of coordinated admission's grants, which would otherwise give every free slot to the crawl's waiters (`the_wanted_floor_holds_under_coordinated_admission`).
  - **Below 8 lookup slots** the floor of one is more than an eighth; at one slot, wanted keys take it whenever one waits. That's the runner's "a low preset still makes progress"; production uses 256.
  - **Two layers keep the crawl first:**
    - the backlog drain serves the crawl's backlog before borrowing;
    - the borrow check sees crawl keys waiting in the backlog, its T1 or admission's queues.
    - The test `a_crawl_key_takes_a_free_slot_ahead_of_a_wanted_key_at_its_floor` fails only with both undone.
- **A wanted key is strategy 200 in the refetch cohort, nothing less.**
  - **Why the cohort too:** a plugin's strategy codes are its own, and a plugin may emit 200 from a real discovery hour. CI caught this: `a_saved_refetch_is_queued_afresh_from_the_store` restores a feed's strategy-200 key. Keyed on the strategy alone, that crawl key took the wanted keys' one lookup and was lost. The refetch cohort is an hour no discovery has, so only the feeder's keys are in it. A plugin's 200 is a crawl key in the pool and an ordinary lease (`a_plugins_own_strategy_200_is_a_crawl_key`, `a_remote_claim_never_makes_a_local_only_lease`).
  - The one other submitter of the refetch strategy on main was the start-time `partial_hashes(50_000)` top-up, which the feeder replaces: partial imports are in the predicate.
  - A queue saved before this change drops its refetch keys at the next start (`saved_refetch`), as before.
  - Re-verification uses its own fetcher, and cache interest only moves a queued key forward.
- **The feeder keeps at most twice the ceiling in flight** (128 at the default), so the pool never holds a backlog the store could keep.
- **Numbers per pass** (32–64 slots, 15–30 s each; live swarms faster):
  - about 1–4 keys a second, 92k–368k a day;
  - **10M rows:** roughly 1–4 months a pass;
  - **50M rows:** roughly 5–18 months.
  - Live swarms get there much sooner through sightings.
- **After a pass, the walk rests 30 days before starting over,** so failed rows get another try. Rows stored after a pass ended are still read as they come: the rest only holds back reading the earlier rows again.
- **Queued like the start-time refetch was:**
  - a `LOCAL` lease restored with the refetch cohort, only if the key is free (`restore_if_free`: not leased, waiting or just committed);
  - so outside the crawl's funnel and gate, as B-refetch-funnel requires.
  - A held or floor-listed key is never queued.

## Remote partial upgrades (brief item 3, ruling D)
- **Found:**
  - A remote worker's partial upgrade wrote quality `verified` and left the row `REMOTE_UNVERIFIED`. Re-verification samples one result in 200 (`ONE_IN`), plus hybrids found by their other hash, and nothing revisits a row. So about 99.5% of these stayed `REMOTE_UNVERIFIED`.
  - Since #1559 a local dict couldn't fix them either: the gate read quality `verified` and skipped the row.
- **Fixed in `upgrade_unverified`:**
  1. A dict verified here also upgrades an `IMPORTED` row with `REMOTE_UNVERIFIED`. A remote worker's record never does.
  2. Only `REMOTE_UNVERIFIED` is dropped. Every other `PRIVACY` bit (`PRIVATE`, `PRIVATE_SOURCE`) and the sticky-private restriction stay. A public find's `make_public` before the upgrade still lifts `PRIVATE_SOURCE`, as it always has.
  3. The row takes the new verdict's marks only, as #1559's path does.
  4. **New (accepted by the runner, following WK-12):** the row's `torrent_worker` entry is deleted. Its info-derived columns are this node's now, so purging that worker no longer deletes a row this node verified.
  - Tests: `crates/store/tests/remote_import_upgrade.rs`, and `a_local_fetch_verifies_a_remote_import_at_its_next_index_write` for `verified:yes` only after the upgrade.
- **Not done:** putting these rows in the wanted set would send their keys to public lookups, loosening a §18.7 / WK-9 privacy gate. The runner records that as a separate question.

## Torrent cache
- `Gate::check`'s `Withheld::Complete` and `interest` now pass a row that wants metadata: a partial file list, or an import whose quality isn't verified.
- Cache lookups follow search hits and detail views, so their rate is the user's.
- The privacy, hold and hidden checks come first, unchanged.

## Metrics (ruling E)
- New series: `verify_feed_queued_total{via=sighting|sweep}`, `verify_feed_upgraded_total`, `verify_feed_lost_total{reason=no_metadata|queue_full}`, `verify_feed_in_flight`, `verify_feed_cursor`, `verify_feed_max_id`, `fetch_wanted_lookups` and `fetch_wanted_lost_total`.
- An upgrade counts only when the row reads verified once its lease ends. A row deleted, held or made private meanwhile counts as neither upgraded nor lost. `verify_feed_max_id` keeps its last value on a tick that didn't walk. They're in `docs/metrics.md`, "Verify feeder".
- Borrowed slots aren't counted apart, so there's no `borrowed` value.
- Import `status` shows no unverified count. Keeping one exact would be a stored counter, a format change; computing one is a 50M-row scan. The walk's progress stands in for it (runner).
