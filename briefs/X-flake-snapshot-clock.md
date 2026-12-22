# X-flake-snapshot-clock: The pre-release v12 journal repair test passes on every platform, every run

**Model:** Opus (store tests over the on-disk journal; never delegated). **Kind:** core.

## Why
`crates/store/src/snapshots.rs` `snapshots::tests::opening_a_pre_release_v12_store_repairs_its_journal` (around line 5646) failed on Windows CI: on main at 830f91e5 (Merge #1631) and once on #1630. It reads a wall clock in Rust (`SystemTime`, whole seconds) before and after `Store::open`, then asserts that the journal row's time, written by SQLite inside the open, lies in `before..=after`. A likely cause is that the two clocks don't agree at a one-second boundary. SQLite's `unixepoch()` or `strftime('%s')` derives from `julianday('now')` and can round where Rust truncates, and the Windows clock behaves differently. Prove the cause before fixing it.

## Do
1. Find exactly how the journal's time is produced (the trigger and migration SQL, or Rust code), and why it can fall outside `before..=after`.
2. If the product writes a time that can lie a second in the future against the process clock, fix it in the product (for example, write from the same clock source the rest of the store uses), with a decisions file saying why. If only the test's expectation is wrong, fix the test without a sleep and without widening it beyond what the cause justifies: an injected clock, or a `before - 1 ..= after + 1` window with a comment naming the rounding.
3. Check the sibling tests in the same module that use the same `clock()` pattern (for example `a_hybrid_delete_journals_both_hashes_and_a_repeat_moves_the_time`) for the same fault, and fix them the same way.
4. No fixed sleeps (CLAUDE.md). Waits use a condition with a deadline of 10 s or more.

## Owns
`crates/store/src/snapshots.rs` (its tests, plus the product code the fix needs), any store SQL the root cause needs, `docs/decisions/2026-12-22-X-flake-snapshot-clock.md` if the product changes, and this slice's placement entry in `runner/slices.yaml`.

## Done when
- The cause is stated in the PR in one paragraph, with evidence (a reproduction, or the SQL and the arithmetic).
- `cargo test -p lodestar-store snapshots` passes, run 20 times in a loop locally.
- CLAUDE.md's Rust checks pass, and CI is green on all three platforms.
- If product code changed: /security-review on the diff, and an upgrade test if an on-disk value changes.
