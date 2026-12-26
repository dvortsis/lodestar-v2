# X-ci-windows-lib decisions (#1769)

`test (windows-latest, lib)` was the longest test job: 27 to 48 minutes in ten green runs, of which 10 to 17 are the build. Its longest tests now do the same checks in less time (runner, 2026-12-25). The shards stay as they are: two halves of `lib` would each build every library, about 17 more machine minutes a run.

- **The store's snapshot tests set their schema up in one transaction.** They ran the migrations one statement at a time, each its own commit and flushed to disk: 178,565 of the 180,998 flushes of the whole test program. Now they make 25,316. That's also how the store itself migrates; the tests that open a store at an earlier version still go through its own code (`schema_check.rs`, `schema.rs`).
- **`scrub_text_is_linear` is four tests.** The same cases, sizes and 2.5x bound; as one test it ran for minutes on one core after every other test in its program had ended. With every core of a four-core machine busy, 22 runs of them side by side passed.
- **`WEIGHTS` in `test_shards.py` is measured again,** on Windows, from the same ten runs. A name several packages share now counts once, with what they take together. It counted once per package, so a time measured for all of them together would have weighed several times too much. `worker_room` (#1763) and `funnel_crash` (#1755) are newer than the ten runs, so each has what it took in its own pull request's. By the times of those two runs, `tests-a` and `tests-b` take 685 and 593 seconds of tests (#1763's) and 579 and 625 (#1755's), instead of 531 and 748, and 634 and 570.
- **On Windows in #1769's own run:** `lib` 22 minutes (27 to 48 before), `tests-a` 28, `tests-b` 37, `bins` 38. `tests-b` had a slower machine: its build took 23 minutes and `tests-a`'s 17, and the same build has taken both. So `bins` is the longest test job now, as in 6 of the 14 green runs before: 37 to 38 minutes, of which 15 are the test build and 15 the tests.
- **`bins`, a follow-up in X-funnel-crash-reconcile-b (runner):** about 9 of its 15 minutes of tests were eleven tests of `lodestar import`. Their fixture, `magnetico_db`, wrote each of up to 2,400 rows as a commit of its own. It writes them in one transaction now; no check changed.
  - **Here, one test at a time, on disk:** 77 s before and 66 s after, in each of three runs. Flushes: about 81,000 before, about 600 after. Flushes are fast on this machine (Linux); on Windows they were most of the time in the store's tests, so the gain should be larger there. The first run shows it.
  - **The 66 s left are waiting, not work:** four of the eleven hold the database locked and wait for the command to give up (5 to 25 s each). The other seven take 0.1 to 0.2 s.

**For X-win-slow-tests.** In eight Windows runs, these tests of `lib` were reported as running over 60 s:

- **Dealt with here:** the snapshot tests (`snapshots::tests`, `snapshots::follow::tests`) and `scrub_text_is_linear`.
- **Left:** `a_credential_value_hides_in_generated_form_11` (log) and `a_day_at_r17s_rate_never_reaches_the_fallback` (dht), each in five of the eight, `the_scan_judges_as_the_re_judge` (pipeline) in two, and `the_core_holds_the_same_with_corrections` (pipeline) and `every_hold_kind_sweeps_across_the_batch_boundaries_from_either_side` (store) in one.
- **Other fixtures that write over 100 rows one by one:** `the_corrections_report_reads_in_chunks` (api, 520 torrents) and nine tests in `rebuild.rs` (search, 200 to 300 each). They write through the store, whose commits aren't flushed one by one, so they stay. Those that write to a database file of their own already use a transaction.
- **Also there:** the four import tests above that wait for a lock.

Also here, from #1757's review: `E2eShardsTest` holds that `shard` is the matrix's only key, and that a failed part fails its job.
