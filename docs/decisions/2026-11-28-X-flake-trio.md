# X-flake-trio decisions

Three flaky Rust tests, each fixed once at its root cause (runner brief and step-0 rulings, 2026-11-28). These are test-code changes only. No production behaviour changes, and no owner decision is touched.

- **The restored-cooldown test pins its spill keys.** The "others are free" check in `a_spilled_cooldown_is_restored_and_the_next_run_samples_at_once` (`crates/dht/src/node/proof/tests.rs`) was a false positive of the spill filter, which by design reports false positives but never false negatives.
  - **Cause:** CI's "dht and sources tests without test seams" step builds `lodestar-dht` without `testing`, so `Spill` draws random keys. `addr(3)` shares `addr(1)`'s /24, so it shares its two blocks and its key byte, and `contains` matched it on 12 hashed bits (8 of the IP, 4 of the address). That is a 1-in-4,096 false positive per spilling pass. The test has two spilling passes, so it failed about once in 2,048 runs.
  - **Reproduction:** a key search found 49 colliding pairs in 200,000 (≈1/4,082). With the first one, `[6886, 0x5eed]`, pinned, the test fails every time.
  - **Fix:** the test makes its filter under `[7, 11]`, which places the two addresses apart, through a new `#[cfg(test)] Sampler::with_spill_keys`. That helper was approved by the runner and sits beside `split_with_capacity`. The only filter `addr(3)` is looked up in before the check is the section restored from those keys, so the check is exact. A comment in the test says why the keys are pinned.
- **The scrubber's linearity is checked by a ratio of small sizes, with an early pass.** `scrub_text_is_linear` (`crates/log/src/url.rs`) took the least of five runs at 256 KiB and 4 MiB in a debug build.
  - **Cause:** one 4 MiB run took up to 1.7 s, and the test took 92 s here and over 60 s on Windows. On a loaded runner each long run is likely to meet contention while one short run finds a quiet gap, which inflates the ratio. Ratios here were 15–21× against the 64× bound.
  - **Fix:** a shared `assert_linear` times equal work. It scrubs the small text `times` times in a row against the text `times` × as long once, in interleaved runs, keeping the least time of each.
    - Linear work takes about as long both ways: 0.93–1.37× here, and at most 2.08× at the first passing run under 8 CPU hogs (p99 1.86×), measured at 16 × 16 KiB. The bound is 2.5×.
    - It passes once the ratio is within the bound (after two runs each) and fails after 20 runs, or after 3 runs and 10 s, without getting there.
    - Load mostly delays a linear scrubber. It could pass a quadratic one early only by slowing the short runs more than the long one, and equal spans make that unlikely. It isn't impossible, so the bound sits well under the mutations' ratios.
    - The 10 s only bounds how long a quadratic scrubber takes to fail. No time on its own is ever asserted.
  - **Why equal work:** the first version of the fix compared one 16 KiB run against one 256 KiB run (bound 64×) and failed all 200 runs under load (8 CPU hogs, 8 copies at once): 147–190× with linear code. A sub-millisecond run fits between other processes' turns while a long one shares the CPU, so a timing of unequal spans can't be made robust by taking minimums. Equal work gives equal spans, which load slows much alike.
  - **What each test catches.** Take a quadratic term that costs `q` times the linear work at the small size. The equal-work ratio is then `(1 + times·q)/(1 + q)`, which goes over 2.5× once `q > 1.5/(times − 1.5)`.
    - **New `scrub_text_is_linear`** (64 × 32 KiB against 2 MiB): fails q > 0.024 at 32 KiB.
    - **Old `scrub_text_is_linear`** (256 KiB against 4 MiB, 64× bound): failed q > 0.031 at 32 KiB, so the new test catches at least as much (runner's ruling).
    - **Sibling** (16 × 64 KiB against 1 MiB): fails q > 0.111 at 64 KiB.
  - **How the sizes were settled:**
    - The self-review found that 16 × 16 KiB with a 4× bound passed a sparse quadratic term the old test caught.
    - The runner's review then found that 16 × 32 KiB with a 2.5× bound (q > 0.111) still caught less than the old test. It ruled the fix must catch at least as much, hence 64 × 32 KiB.
  - **Run time:** the three `scrub_text` tests take 37 s here unloaded, against 92 s for the old ones on the same machine.
  - **The sibling test too (runner's ruling):** `scrub_text_on_a_mebibyte_of_stray_separators_is_quick` asserted an absolute "under 1 s for 1 MiB". It now uses the equal-work check, so stray separators at the larger size are still checked for linearity. It is renamed `…_stays_linear`. It no longer catches a slowdown that grows linearly (a uniformly slower scrubber), which the absolute check did; the runner accepted that under the same ruling.
  - **Mutation check:** four quadratic look-arounds were added to `scrub_text` in a scratch copy:
    - **bytes:** a byte count to the end from every `:`;
    - **memrchr:** an `rfind` to the end from every `:`;
    - **sparse:** an `rfind` back to the start from every 16th `:`, the reviewer's case;
    - **sparse-32:** the same from every 32nd `:`, the runner's case.
  - **Mutation results:** both tests failed under all four, against the 2.5× bound. In the order bytes, memrchr, sparse, sparse-32, the main test gave 61.7×, 34.8×, 4.1× and 5.0×; the sibling 16.7×, 13.8×, 4.0× and 2.8×.
- **The core re-judge's store tests run with no batch clock.** `tests/core_rejudge.rs` could only call `rejudge_stored`, whose batches end at the wall-clock `BATCH_TIME` (250 ms).
  - **Cause:** a 32-row batch takes about 20 ms here, but under load any batch could end early. A cut try left `a_range_that_never_reads_doesnt_hold_up_the_next`'s second range uncleared, which is the `expect` at about line 985. A cut setup batch split the stalled ranges differently (`to` 121–124 instead of 128, or 3 ranges instead of 4).
  - **Fix:** a condition wait on the one try wouldn't fix the setup's batches. Under the runner's ruling, the file moves whole into `core_rejudge`'s `#[cfg(test)] mod tests` as `src/core_rejudge/tests/stored.rs`. There, `rejudge_stored` is a local wrapper over `rejudge_with` with the existing `UNREACHED` batch time, so no batch ends on the clock and nothing needs a wait.
  - **Scope:** the runner asked for the other exposed stall tests to move as well. Under load ten of the file's tests failed: all seven stall tests, `a_batch_that_mostly_wont_read_holds_nothing`, `a_store_judged_by_an_older_core_is_judged_again` and `a_restart_resumes_where_the_rejudge_stopped`. Moving the file whole fixes all of them in a rename of about 60 changed lines, well under the 700-line cap. All 24 tests move, with every assertion unchanged, so none is left to queue.
  - **Not covered here:** the real `BATCH_TIME`'s cut stays covered by `the_batch_time_ends_a_batch`. The ignored `rejudge_rate` benchmark now runs its batches to their limit of 256 rather than to 250 ms, and it only prints a rate, with no assertion.
- **Evidence** is in the PR body: the load used, the runs and the failures before and after for each test.
