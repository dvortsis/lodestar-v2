# X-flake-adult-visibility (runner brief, 2026-11-28; for a Duet-owned slot)

- **Slice:** X-flake-adult-visibility. Opus, core (search, concurrency).
- **Branch:** `slice/X-flake-adult-visibility` from current `main`.
- **PR title (exact):** `X-flake-adult-visibility: The hidden-count tests don't depend on the 20 ms budget under load`
- **Drive the PR with** `.claude/skills/steward/SKILL.md`.
- **Ready signal:** a PR comment whose first line is `ready <full sha>` (runner-state `DUET-SLOTS.md`). Only the runner merges.

## The flake
`crates/api/tests/adult_visibility.rs`, `the_hidden_count_never_counts_adult_while_it_is_hidden`, failed once under CI load. It passed 5 of 5 on re-run. CLAUDE.md: a flake gets fixed once, at the root.

## The runner's reading (confirm it before you build)
- `POST /search/hidden` runs `count_hidden` with `HIDDEN_COUNT_BUDGET`, which is `RECOVERY_BUDGET`: 20 ms of wall clock (`crates/api/src/search.rs`, `crates/search/src/recovery.rs`).
- Past the budget the route answers `hidden_total: null` by design.
- On a loaded runner, one of the test's ~8 counts can pass 20 ms. Then an `assert_eq!(.., 1)` or `.., 2` sees `null`.
- Two sibling tests in the same file use the route too: `hidden_adult_alone_takes_the_free_skip_while_adult_is_hidden` and `the_hidden_count_is_zero_at_once_with_nothing_hidden`. They can fail the same way.

## The fix the runner expects
1. **Make the budget a setting on the route's state,** for example an `ApiState` field or builder with `HIDDEN_COUNT_BUDGET` as its default. The tests' fixture then sets a generous budget, at least 10 s (CLAUDE.md's deadline floor).
   - Production behaviour doesn't change: the default stays 20 ms.
   - `#[cfg(test)]` doesn't reach integration tests, so use a public builder, documented as a budget knob, not a test hook.
2. **Keep every assertion as it is.** Never loosen one to accept `null`, and never skip a test.
3. **The past-the-budget behaviour stays tested.** The unit test `the_hidden_count_is_left_out_past_its_budget_and_with_nothing_to_offer` already covers it, so check that it still does.
4. **Look for the same pattern in `crates/api/tests/*`.** That's any test that asserts an exact count from a budget-limited route (`exact=1` counts, recovery totals). List what you find. Fix those in this PR if they're the same one-line fixture change; otherwise, name them for the runner.

## Step 0
Before building, post as a PR comment whose first line is `runner question:` (open a draft PR):
- the assertion that failed, if the CI log is still readable, and whether the budget explains it;
- the API shape for the budget setting;
- the list from fix step 4.

Then wait for the runner's go.

## Owns
- `crates/api/tests/adult_visibility.rs`
- the hidden-count route in `crates/api/src/search.rs` and the budget field or builder in `crates/api/src/lib.rs`
- other `crates/api/tests/*` files only for the same fixture change, named at step 0
- `docs/decisions/*-X-flake-adult-visibility.md`

Ask the runner before touching anything else.

## Checks
- `cargo fmt --check`, `cargo clippy -p lodestar-api --all-targets -- -D warnings` and `cargo test -p lodestar-api`.
- Run the test file 20 times in a loop while another `cargo build` loads the CPU. Outside 06:00Z–15:00Z only: that's a CPU load test under the night rule.
- No fixed sleeps.
- Size: small, about 150 lines or fewer.
