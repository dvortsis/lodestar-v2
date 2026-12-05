# X-flake-spool-replay decisions (#1306)

- **`a_replay_twice_counts_once` sends its second replay only once the first copy's lease has ended.**
  - **What happened:** the writer commits a batch to the store, then ends each result's lease (`end_lease`). The test sent the second copy as soon as the row was stored and the intake had read one record.
  - **Why it failed:** a copy landing between those two steps still found the lease held. The intake committed it again: `committed == 2`, `stale == 0`. This was seen on #1305's `tests-b` job.
  - **The fix:** the test now waits for the lease to end before the second replay. That is the case it names, an `Accepted` lost with the session, replayed after the first commit has finished.
  - **Scope:** test-only; production behaviour is unchanged.
- **Known gap, recorded by the runner as a follow-up candidate:** a real replay that lands inside the store→`end_lease` window is still counted as committed twice at intake. The writer then drops that copy as a duplicate, or finds its lease already ended; only the intake counter is off.
