# X-ci-windows-lib decisions (PR pending)

`test (windows-latest, lib)` was the longest test job: 27 to 48 minutes in ten green runs, of which 10 to 17 are the build. Its longest tests now do the same checks in less time (runner, 2026-12-25). The shards stay as they are: two halves of `lib` would each build every library, about 17 more machine minutes a run.

- **The store's snapshot tests set their schema up in one transaction.** They ran the migrations one statement at a time, each its own commit and flushed to disk: 178,565 of the 180,998 flushes of the whole test program. Now they make 25,316. That's also how the store itself migrates; the tests that open a store at an earlier version still go through its own code (`schema_check.rs`, `schema.rs`).
- **`scrub_text_is_linear` is four tests.** The same cases, sizes and 2.5x bound; as one test it ran for minutes on one core after every other test in its program had ended. With every core of a four-core machine busy, 22 runs of them side by side passed.
- **`WEIGHTS` in `test_shards.py` is measured again,** on Windows, from the same ten runs. A name several packages share now counts once, with what they take together. It counted once per package, so a time measured for all of them together would have weighed several times too much. `worker_room` (#1763) and `funnel_crash` (#1755) are newer than the ten runs, so each has what it took in its own pull request's. By the times of those two runs, `tests-a` and `tests-b` take 685 and 593 seconds of tests (#1763's) and 579 and 625 (#1755's), instead of 531 and 748, and 634 and 570.
- **Expected:** `lib` at about 32 minutes in a usual run and 35 in a slow one, and the longest job at 33 to 34 (runner: good enough). No Windows machine was at hand; the pull request has the first run's times.

**For X-win-slow-tests.** In eight Windows runs, these tests of `lib` were reported as running over 60 s:

- **Dealt with here:** the snapshot tests (`snapshots::tests`, `snapshots::follow::tests`) and `scrub_text_is_linear`.
- **Left:** `a_credential_value_hides_in_generated_form_11` (log) and `a_day_at_r17s_rate_never_reaches_the_fallback` (dht), each in five of the eight, `the_scan_judges_as_the_re_judge` (pipeline) in two, and `the_core_holds_the_same_with_corrections` (pipeline) and `every_hold_kind_sweeps_across_the_batch_boundaries_from_either_side` (store) in one.

Also here, from #1757's review: `E2eShardsTest` holds that `shard` is the matrix's only key, and that a failed part fails its job.
