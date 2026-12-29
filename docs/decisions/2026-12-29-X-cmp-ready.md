# X-cmp-ready decisions

A dry run of the comparison's sheet (`docs/operations/v1-testerbox/bitmagnet.md`) with stand-ins found faults that would have cost testerbox up to a day. The runner ordered the fixes (2026-12-29).

## The bench loop
- **The comparison and the candidate's 24-hour run pause the loop themselves.** Both sheets counted on a pause that was there already, but the qualification run's `back.sh` takes it away at its end. A benchmark could then start beside a measurement, or end it hours later with `fail others_run`.
- **They take away only a pause they made.** A file in the working folder (`loop-paused`) remembers it. Without the loop's folder nothing is made.
- **A runner that waits without a job is stopped,** by the rule in `docs/operations/bench-runner.md` ("Pausing"). One with a job is never stopped: the pause then ends without `on hold`, and no step starts after it.
- **The comparison pauses before it looks at what runs,** and builds its image only afterwards.
- **On the candidate's days the pause is set by hand before the first test.** Otherwise the benchmark that the release line's push queues would start between the first test and the second, once the first takes its own pause away.
- **The qualification run's own sheet is unchanged:** a run on it is under way.

## PostgreSQL's autovacuum
- **It's off for the comparison's PostgreSQL, for the whole of it.** Its automatic runs move the cluster's transaction snapshot, and Lodestar's importer refuses a source whose snapshot moves (`source_not_quiescent`). Turning it off for the import only would need another restart and gain nothing.
- **It doesn't slow bitmagnet down.** Tried with PostgreSQL 16 on two copies of the same made-up data, 300,000 torrents, with the script's own steps (`VACUUM (FULL)`, then `VACUUM (ANALYZE)`), one with autovacuum and one without:
  - with it, the snapshot moved within 30 s of the start, although no automatic run touched the three tables. Without it, the snapshot stayed the same for the 5 minutes it was watched;
  - in both, every page of the three tables was marked as visible to all, their row estimates and the number of column statistics were the same, and stayed so;
  - four queries used the same plans and took about the same time, with no heap fetches in the index-only scan.
- **Why it holds for the turns too:** bitmagnet runs with its web server alone and only answers searches, so nothing is left for autovacuum to do on its tables. PostgreSQL still starts one by itself against transaction-ID wraparound, whatever the setting.

## Times
- **One time limit, 24 h, set again before each part.** The compaction's 14 h stood on an estimate, and step 5 can take about 15 h if every limit in it is used up. The limit only matters when something hangs, so more of it costs nothing.

## Memory
- **Which figure gates isn't decided here.** The sheet's rule is the peak PSS. `docs/owner-decisions.md` §2.146 counts only Lodestar's own memory for its 1 GB limit, and the owner is asked which of the two the comparison goes by.
- **Both figures are now told for both systems,** in each turn's line, in the comparison's last lines and in `compare.json`. `MEMORY_GATE` in `cmp.py` says which one gates. It stays `pss` until the owner answers, and the sheet needs no change after that.
