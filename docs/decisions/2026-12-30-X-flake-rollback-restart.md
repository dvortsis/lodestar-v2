# X-flake-rollback-restart decisions (#1873)

Two tests, one kind of fault: something an earlier start left running in the background acted after the test took it for gone. Only test code changes.

## The rollback told twice

- **What failed:** `a_rollback_nobody_answers_is_told_after_a_restart_too` (`crates/lodestar/src/update/windows/check.rs`), once, in the nightly run on `main` of 2026-12-30. The failure was told twice, not once.
- **Cause: the test's old run lived on.** A run that asks for a rollback looks every 2 seconds for the helper's answer (`await_answer`), in a task that keeps the notifier alive. The test's `restart` dropped its own handle and opened a new notifier, so the old one's task went on beside the new one's. Both share the test's clock. When the test moves it past the 30 minutes, any look by either tells that nobody answered. The old task's first look runs on another thread. On a busy machine that thread can start so late that it reads the clock after the test has moved it, and then both tell before the test's assertion.
- **Fix, in the tests:** `restart` first takes back what the old notifier handed over. Its task then ends at its next look and tells nothing, as when the process is gone. The tests that reopen a notifier without `restart` have handed nothing over.
- **Shown:** with a pause of two looks before the assertion, the old task tells at a later look instead of its first. The test then fails every time on `main`, with the nightly's message, and passes with the fix. The fix covers the first look too: `restart` waits for one under way, and one that starts later finds nothing to wait for. The pause isn't in the repository.
- **The product is right:** a restart ends the process and the task with it, and within one process the request is taken under a lock, so only one look tells it. One rare case is left as it is: if the request's file can't be removed, a later restart tells the same failure again.

## The clean stop's log that wasn't empty

- **What failed:** `a_clean_stop_empties_the_wal_with_another_connection_open` (`crates/lodestar/src/services.rs`), once, on Windows, in this slice's own pull request. The write-ahead log had 32 bytes, its header alone, instead of none.
- **Cause: the start's sweep of the pair records.** On a new store it's due at the first start (`check_pairs` in `crates/pipeline/src/lib.rs`). It runs in the background and writes two marks, and a stop doesn't wait for it. The test stops right after the start, so on a slow machine a mark can come after the stop's last checkpoint. SQLite writes the log's header first and syncs it before the data, which is when the test looked.
- **Fix, in the test:** it does that sweep itself before the start, so the start's isn't due.
- **Shown:** with the sweep held back by 500 ms and a pause before the test looks at the log, the test fails every time on `main` (32,848 bytes) and passes with the fix. Neither delay is in the repository.
- **The product stays as it is.** `2026-12-24-X-stop-checkpoint.md` already accepts a write after the last checkpoint. The stop's own writes, its event included, are in the main file by then, unless that checkpoint was busy, which is logged. What can follow is this sweep's marks and, when it's due and finds any, the unused pair records it drops; the next open reads them from the log. Waiting for the sweep would make a stop longer on a large library.
- **For later, from the review:** a sweep that's in its last transaction doesn't ask whether Lodestar is stopping. If that takes longer than 5 seconds on a very large library, the stop event can't be written, and the next start repairs. Nothing is lost.
