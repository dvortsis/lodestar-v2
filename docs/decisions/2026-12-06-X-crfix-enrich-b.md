# X-crfix-enrich-b decisions (#1340)

PIPE-03 (important, pipeline), from the 2026-11-13 full code review. The runner made these calls by message. Part 1 (`X-crfix-enrich`) fixed SRC-01 and SRC-03.

## A failed store write keeps its batch
- **A batch whose write fails is kept whole and written again** (architecture §19.3, the writer). Before this, a failed `Store::write` dropped the batch and everything drained for it. What a batch holds:
  - its fetched torrents (up to `batch_max`, 256) and cache files;
  - its rediscoveries, scrape updates and events;
  - the funnel cohorts and rollup counters drained for it.

  The batch's keys weren't fetched again that run (their leases stay held, `2026-11-02-R-mem-triage.md`), and the flush's counts never reached the cohort tables.
- **It's kept as judged.** The verdicts, the funnel's transitions folded into the counters, and the class and lists generations stay as they were, so nothing is counted twice. The write's time is taken again at each try. Changes while it waits are handled like this:
  - **A filter rule** (a drop, a quarantine, a hide): a try under a newer filter judges the batch again first (`judge_again`). Each result keeps the stricter of its verdict and what the rules say now. A rule added while it waited applies; one removed never loosens what was judged (fail closed). It judges only the rules: SP-3's rate and SP-4's signatures were counted when the batch was judged, and aren't counted again. Without this, a drop or quarantine added while the batch waited would never reach it: retroactive re-evaluation (§20.3) re-applies only `flag`, `demote` and `hide`.
  - **The class rules:** the class generation marks the batch for enriching again.
  - **The lists:** the lists epoch puts aside what the rules judged.
  - **A hash held since** is refused in the write's own transaction.
- **Tried again on the sweeps' backoff** (`Backoff`, `2026-11-01-X-pipeline-1101.md`): 5 s after the first failure, doubling, but **at most 60 s** (`INGEST_RETRY_MAX`, not the sweeps' 5 minutes). The flush tick runs the try once the wait is over. A try that lands resets the backoff.
  - Why 60 s: `/healthz` reports failing writes only while the latest failure is under 2 minutes old (`WriteFailures::RECENT`). The flush's commit used to fail every 5 s on a full disk; while a batch waits that commit doesn't run, so the batch's own tries must come often enough. A compile-time check keeps the cap under `RECENT`.
- **Only errors a later try can get past are retried** (`transient`): the lock held past the busy timeout (`SQLITE_BUSY`, `SQLITE_LOCKED`), a full disk (`SQLITE_FULL`) and an I/O error (`SQLITE_IOERR`).
  - Any other error would fail the same way on every try: a value the store refuses (`Error::Invalid`), a row it can't read (`is_row_fault`: `Corrupt`, `Codec`, `FileListRefused`), a constraint (`SQLITE_CONSTRAINT`), a read-only file (`SQLITE_READONLY`). The batch is lost at once, as before PIPE-03: counted as a store failure, its holds written on their own, its leases left held. Ingest goes on with the next batch.
  - So one batch that always fails the same way can't stop ingest until a restart (the runner's review).
  - The same holds for what's left after a partial write, and for a retry that meets such an error.
- **No give-up while running, for those errors.** A store that never recovers (a full disk) keeps one batch waiting, retried every minute, until a write lands or the node stops. Ingest and fetching stop meanwhile (next), `/healthz` keeps reporting the failing writes once they've lasted 60 s (`2026-11-30-X-healthz-store-writes.md`), and a stop still ends cleanly (below).
- **When another writer keeps the lock** (runner's condition 4). The pipeline's writer shares the database with the other writers: `Control`'s purge steps, the API, the importers, the plugins' state (#1338).
  - They hold the lock for one transaction at a time. A source purge takes at most 4,096 rows a step (`unverified::MAX_PURGE_STEP`), a worker purge 1,024 (`workers::MAX_WORKER_PURGE_STEP`), and the unverified age-out 4,096; each step is its own transaction.
  - A waiting batch is tried at most every 65 s (the 60 s cap plus the 5 s flush tick), and each try waits up to the 5 s busy timeout for the lock.
  - SQLite's busy handler gives no fairness guarantee: a writer that keeps taking the lock back could win every time. Then each try fails as `SQLITE_BUSY` and is retried, with no give-up; `/healthz` reports it after 60 s. The bound is on each try, not on how many tries it takes.
- **The leases are checked again on every try,** in the write's own task, just before the transaction (runner's condition). A result whose lease moved on while its batch waited is never written. That happens when a remote worker's lease expired and the key may have gone to another holder.
  - It's dropped as the fence drops any stale result, and counted as a duplicate (`Excluded::Duplicate`): the key's new holder delivers it.
  - A hold its verdict carried (a drop or a quarantine) goes to the hold retry and is written on its own.
  - The built-in worker's leases never expire, so this only touches remote workers' results.
  - The batch's own holds are worked out after this check, from what's left.
- **A partial write keeps only what it didn't write.** Promotions commit in their own transactions before the batch's write. When that write fails:
  - the promotions are accounted as stored, as before;
  - the rest is kept with the batch's touches, scrapes, events and counts.

  The next try writes the rest, and a promotion is never counted twice.
- **A cache batch's claims follow its files.** A torrent-cache file's claims go in only once the file is stored, whichever try stores it.
- **A cache file's private mark is read again on every try** (§18.7). A private source may store the file's key while the batch waits; the try that stores the file then keeps it private, and its claims go in as private. Before PIPE-03 judging and writing came back to back, so the mark read at judging held at the write.

## Back-pressure
- **While a batch waits, the writer reads no new results, cache files, touches or scrapes.** Its other jobs go on: the sweeps, the hold retry, claims from intake, the queue snapshots and the verification cursor.
  - The results channel (64) fills.
  - The fetch stage between the pool and the writer blocks on it.
  - The pool already starts no fetch while a result waits for a channel slot (`crates/sources/src/pool.rs`, the module's notes).
  - Fetches in flight finish into the pool's output, under its byte budget (`max_held_bytes`, 64 MiB).

  So fetching stops within one channel's worth of results, with no new pause and nothing to clash with the crawler's own pause.
- **Rediscoveries meanwhile** are sent by intake with `try_send`: once their channel is full they're dropped and counted (`DROPPED`), as on any full channel. Scrape rounds wait in the health service's channel (16 rounds).
- **Uploads and the watch folder wait too.** They reach the writer through the torrent-cache channel (16 files). Once it's full, `local_torrent`'s judge waits on it, so a new upload (`Uploads::submit`, the upload page's request) and the watch folder wait until the write lands or the stop begins. A deadline on `submit` would need a new answer for the API's upload handler, outside this slice; the runner can queue it.
- **What's held in memory:**
  - the one waiting batch: at most 256 results, or 1,024 touches, or one scrape round, with its counts;
  - the channels' contents, as before;
  - the funnel and rollup counts that keep adding up in memory meanwhile. They are keyed by cohort, source and stage, so they stay small.
- **Intake goes on.** It still leases newly found keys and hands them to the pool, which queues them. That stays bounded by the pool's queue and the channels, and the queue is saved at the stop, as before. Only fetching stops.
- **One batch at most waits.** A second failure while one waits can't happen (nothing else commits ingest meanwhile). If it ever did, that batch would be lost as before rather than replace the waiting one.

## What a user sees
- **`pipeline.store_write_failed` on each failed try:** every 5 s at first, then once a minute.
- **`/healthz` reports store writes failing** once they have failed for 60 s, as before, and keeps reporting it while the batch waits.
- **An upload, or a file in the watch folder, waits** while the batch does: the upload page's request doesn't answer until the store recovers.
- **When the store recovers,** the failures stop, `/healthz` clears, and the waiting batch's torrents appear.
- No new log event and no metric change. `docs/metrics.md` and the log catalogue are unchanged.

## The stop
- **The pipeline tells the writer first** (`Pipeline::stop` sets the writer's stop before anything else). That matters because producers block on full channels while a batch waits: the fetch stage on the results channel, the health scheduler on the scrape channel, a remote worker's feed. The stop waits for them, so without the signal it could never end on a full disk.
- **On the signal, a waiting batch gets one last try, whatever its backoff.** Then the writer reads every channel again, so the blocked producers finish.
- **From then on a write that fails is lost at once, as every failed batch was before PIPE-03:**
  - its results are counted as store failures (`Excluded::StoreFailed`, or the cache's errors);
  - its holds go to the hold retry, which the stop tries once more;
  - its leases stay held;
  - the stop names the commit as failed (`stop_save::COMMIT`), so it isn't recorded as clean.

## Tests
Each fails with its part of the change taken out. Failures are real SQLite errors: a full disk (a database capped just above its size, and a temporary trigger that writes a large blob; `SQLITE_FULL`), or a constraint (a trigger that aborts an insert). Where the writer runs on its own task, a test hook in the write's task returns `SQLITE_BUSY` (`Writer::fail_writes`, test builds only).
- `crates/pipeline/src/writer.rs`, `tests::retained`:
  - `a_failed_write_is_kept_and_lands_once_with_its_counts`: kept, nothing counted lost, a longer wait after a second failure, then stored with its cohort and rollup counts written once.
  - `a_result_whose_lease_moved_is_not_written_on_retry`: a remote worker's lease expires while the batch waits. The result isn't written and is counted as a duplicate, and a drop it carried goes to the hold retry.
  - `a_kept_cache_file_keeps_its_claims`: a cache file kept for a retry has its claims stored once, with the file.
  - `a_kept_cache_file_never_makes_a_private_key_public`: a private source reports the key while the batch waits; the stored torrent and the cache's claims are private.
  - `a_waiting_batch_keeps_healthz_reporting`: ten failed tries, each within 60 s of the last, and `/healthz` still reports the failure.
  - `a_rule_added_while_a_batch_waits_applies_to_it`: a drop rule added meanwhile holds the batch's torrent on the next try.
  - `a_waiting_batch_stops_reading_new_results`: the results channel stays full across a retry, and all three results are stored once writes work.
  - `a_stop_while_writes_fail_ends_and_keeps_the_holds`: a store that never recovers, with producers blocked on the full results and scrape channels. The stop's signal lets them finish and the stop ends; the batches are counted lost, the commit is named, and a drop's hold is written.
  - `only_errors_a_later_try_can_get_past_are_retried`: busy, locked, full and I/O errors are retried; constraint, read-only, corrupt, mismatch, `Invalid`, `Corrupt` and `FileListRefused` aren't.
  - `a_batch_that_would_only_fail_again_is_lost_at_once`: a constraint error loses the batch at once, its hold goes to the hold retry, and the next batch is written.
- `crates/pipeline/src/writer.rs`, `tests::promotion::a_partial_write_keeps_what_it_did_not_write`.
- Four tests that pin a lost batch are unchanged from before PIPE-03. Their errors (a read-only connection, a constraint) would only repeat, so the batch is still lost at once:
  - `the_writer_commit_counts_each_gate_outcome`;
  - `a_failed_commit_marks_store_writes_failing_until_one_commits`;
  - `a_held_cache_file_removes_a_stored_import_and_errors_are_counted`;
  - `held_over_stored::a_failed_commits_holds_are_written_again`.
- No real-lock test: a lock held past the 5 s busy timeout makes every try wait 5 s, which wouldn't finish well inside 10 s on the Windows runner (runner's condition). The full-disk faults fail inside the same transaction a busy store fails, and the run-loop tests' hook returns `SQLITE_BUSY` itself.
- The run-loop tests wait for conditions with deadlines of 10 to 30 s. The backoff runs on the wall clock, so the retry they wait for comes after the real 5 s first wait.
