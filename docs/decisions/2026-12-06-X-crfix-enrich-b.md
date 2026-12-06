# X-crfix-enrich-b decisions (part 2)

PIPE-03 (important, pipeline), from the 2026-11-13 full code review. The runner made these calls by message. Part 1 (`X-crfix-enrich`) fixed SRC-01 and SRC-03.

## A failed store write keeps its batch
- **A batch whose write fails is kept whole and written again** (architecture §19.3, the writer). Before this, a failed `Store::write` dropped the batch and everything drained for it. What a batch holds:
  - its fetched torrents (up to `batch_max`, 256) and cache files;
  - its rediscoveries, scrape updates and events;
  - the funnel cohorts and rollup counters drained for it.

  The batch's keys weren't fetched again that run (their leases stay held, `2026-11-02-R-mem-triage.md`), and the flush's counts never reached the cohort tables.
- **It's kept as judged.** The verdicts, the funnel's transitions folded into the counters, and the class and lists generations stay as they were. Judging again would count the batch's judging stats and gate counts twice. The store's existing guards cover rules that changed while it waited:
  - the class generation marks the batch for enriching again;
  - the lists epoch puts aside what the rules judged;
  - hashes held since are refused in the write's own transaction.

  The write's time is taken again at each try.
- **Tried again on the sweeps' backoff** (`Backoff`, `2026-11-01-X-pipeline-1101.md`): 5 s after the first failure, doubling, at most 5 minutes. The flush tick runs the try once the wait is over. A try that lands resets the backoff.
- **No give-up while running.** A store that never recovers (a full disk) keeps one batch waiting, retried every 5 minutes, until a write lands or the node stops. Ingest and fetching stop meanwhile (next), `/healthz` reports the failing writes after 60 s (`2026-11-30-X-healthz-store-writes.md`), and a stop still ends cleanly (below).
- **The leases are checked again on every try,** in the write's own task, just before the transaction (runner's condition). A result whose lease moved on while its batch waited is never written. That happens when a remote worker's lease expired and the key may have gone to another holder.
  - It's dropped as the fence drops any stale result, and counted as a duplicate (`Excluded::Duplicate`): the key's new holder delivers it.
  - A hold its verdict carried (a drop or a quarantine) goes to the hold retry and is written on its own.
  - The built-in worker's leases never expire, so this only touches remote workers' results.
- **A partial write keeps only what it didn't write.** Promotions commit in their own transactions before the batch's write. When that write fails:
  - the promotions are accounted as stored, as before;
  - the rest is kept with the batch's touches, scrapes, events and counts.

  The next try writes the rest, and a promotion is never counted twice.
- **A cache batch's claims follow its files.** A torrent-cache file's claims go in only once the file is stored, whichever try stores it.

## Back-pressure
- **While a batch waits, the writer reads no new results, cache files, touches or scrapes.** Its other jobs go on: the sweeps, the hold retry, claims from intake, the queue snapshots and the verification cursor.
  - The results channel (64) fills.
  - The fetch stage between the pool and the writer blocks on it.
  - The pool already starts no fetch while a result waits for a channel slot (`crates/sources/src/pool.rs`, the module's notes).
  - Fetches in flight finish into the pool's output, under its byte budget (`max_held_bytes`, 64 MiB).

  So fetching stops within one channel's worth of results, with no new pause and nothing to clash with the crawler's own pause.
- **Rediscoveries meanwhile** are sent by intake with `try_send`: once their channel is full they're dropped and counted (`DROPPED`), as on any full channel. Scrape rounds wait in the health service's channel (16 rounds).
- **What's held in memory:**
  - the one waiting batch: at most 256 results, or 1,024 touches, or one scrape round, with its counts;
  - the channels' contents, as before;
  - the funnel and rollup counts that keep adding up in memory meanwhile. They are keyed by cohort, source and stage, so they stay small.

  No more leases are granted for fetching, because the pool starts nothing.

## What a user sees
- **`pipeline.store_write_failed` on each failed try:** every 5 s at first, then at most every 5 minutes.
- **`/healthz` reports store writes failing** once they have failed for 60 s, as before.
- **New: `pipeline.store_write_recovered`** (info) when a waiting batch lands, with the tries it took and how long it waited (`tries`, `held_secs`).
- No metric changes. `docs/metrics.md` is unchanged.

## The stop
- **A waiting batch gets one last try, whatever its backoff.** The pool has stopped by then.
  - The writer isn't reading results while a batch waits, so the flush tick checks whether the results channel has closed and hands over to the stop.
  - The results the pool handed over meanwhile are then written, one try each.
- **What fails now is lost, as every failed batch was before:**
  - its results are counted as store failures (`Excluded::StoreFailed`, or the cache's errors);
  - its holds go to the hold retry;
  - its leases stay held;
  - the stop names the commit as failed (`stop_save::COMMIT`), so it isn't recorded as clean.

## Tests
Each fails with its part of the change taken out. Failures are real SQLite errors (a temporary trigger that aborts an insert) or, where the writer runs on its own task, a test hook in the write's task (`Writer::fail_writes`, test builds only).
- `crates/pipeline/src/writer.rs`, `tests::retained`:
  - `a_failed_write_is_kept_and_lands_once_with_its_counts`: kept, nothing counted lost, a longer wait after a second failure, then stored with its cohort and rollup counts written once.
  - `a_result_whose_lease_moved_is_not_written_on_retry`: a remote worker's lease expires while the batch waits. The result isn't written and is counted as a duplicate, and a drop it carried goes to the hold retry.
  - `a_waiting_batch_stops_reading_new_results`: the results channel stays full across a retry, and all three results are stored once writes work.
  - `a_stop_while_writes_fail_ends_and_names_the_commit`: the stop ends while a batch waits, and counts it lost.
- `crates/pipeline/src/writer.rs`, `tests::promotion::a_partial_write_keeps_what_it_did_not_write`.
- Four tests that pinned the old loss now pin the new behaviour:
  - `the_writer_commit_counts_each_gate_outcome`;
  - `a_failed_commit_marks_store_writes_failing_until_one_commits`;
  - `a_held_cache_file_removes_a_stored_import_and_errors_are_counted`;
  - `held_over_stored::a_failed_commits_holds_are_written_again`.
- No real-lock test: a lock held past the 5 s busy timeout makes every try wait 5 s, which wouldn't finish well inside 10 s on the Windows runner (runner's condition). The triggers fail inside the same transaction a busy or full store fails.
- The run-loop tests wait for conditions with deadlines of 10 to 30 s. The backoff runs on the wall clock, so the retry they wait for comes after the real 5 s first wait.
