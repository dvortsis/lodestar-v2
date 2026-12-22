# X-flake-timing-3: Three timing-dependent tests pass on every platform, however slow the machine

**Model:** Opus. **Kind:** core, tests first. **Branch:** `slice/X-flake-timing-3`. One small PR.

Each failed once and passes when run alone:
1. `the_pacer_shares_one_rate_and_never_bursts` (`crates/api/src/jobs.rs`, about line 846): measures wall-clock time. Audit F-108; it was queued as X-flake-pacer-clock.
2. `change_scan::tests::a_scan_goes_on_after_a_stop_and_starts_again_for_a_change_made_while_down` (`crates/pipeline`, `change_scan/tests.rs:1219`): panicked on `store.pack_scan().unwrap().unwrap()` being `None`, on a loaded machine. Likely cause, from reading: the scan can finish within one `turn`.
3. `core_rejudge::tests::parallel::failing_readers_leave_the_pass_to_the_writer` (`crates/pipeline/src/core_rejudge/tests/parallel.rs:277`): "the readers give up", once, on macOS on main at 2f5683a5.

## Do
- **Find each cause before changing anything,** and reproduce it by forcing the order of events (a paused thread, a held lock, an injected clock), not by looping until it fails.
- **Decide for each: a test problem or a product problem.** If the product can really lose work or stall, stop and tell the runner.
- No fixed sleeps, no longer deadline as the only fix, and no weaker assertion. Waits are on a condition, with a deadline of at least 10 s.
- Look for the same pattern in the neighbouring tests of the same three files, and fix it there too.

## Owns
Those three test modules, and the smallest test seam in the same crates if one is needed (say why). `docs/decisions/*-X-flake-timing-3.md`.

## Done when
Each test passes 50 times in a row while other work loads every core, and fails with its fix removed under the forced order. CLAUDE.md's checks pass, and the fresh self-review is done. **Push when the runner says so.**
