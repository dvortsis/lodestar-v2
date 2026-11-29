# X-ci-fuzz-pack (runner brief, 2026-11-29; for a Duet-owned slot)

- **Slice:** X-ci-fuzz-pack. Sonnet, CI workflows (CLAUDE.md). It touches `ci.yml` and `.github/scripts/`, so the runner runs `/security-review` before merging.
- **Branch:** `slice/X-ci-fuzz-pack` from current `main`.
- **PR title (exact):** `X-ci-fuzz-pack: The fuzz targets run in a few packed jobs, 60 s each as before`
- **Drive the PR with** `.claude/skills/steward/SKILL.md`. **Ready signal:** a PR comment whose first line is `ready <full sha>`. Only the runner merges.

## Why (the runner's throughput review, 2026-11-29T00:20Z)
- CI job queue delay p90 went from 0.2 min to about 50 min. The cause is the fuzz matrix.
  - A PR touching the store or filter starts 35 to 58 one-target `fuzz (<target>)` jobs.
  - Each spends about 3 min on checkout, toolchain and build for 1 min of fuzzing, and they fill the account's runners.
  - Every other job, on every PR, queues behind them, and `ci-ok` waits for all of them.

## Goal
The same coverage, the same 60 s per target, in at most 6 jobs.

## What to build
1. **`.github/scripts/ci_changes.py`:**
   - keep the `fuzz` output (the list) for anything else that reads it;
   - add a `fuzz_shards` output: the selected targets split round-robin into at most 6 groups, as JSON, e.g. `[["a","d"],["b","e"],["c"]]`, or `[]` when none are selected.
   - Unit-test it next to the existing tests: 0, 1, 6, 7 and 58 targets. Every target appears exactly once, there are never more than 6 groups, and the order is stable.
2. **`ci.yml` `fuzz` job:**
   - matrix over `fuzz_shards`, named `fuzz (shard N)`;
   - build the fuzz workspace once (`cargo +nightly fuzz build --target x86_64-unknown-linux-gnu`);
   - run each target in the shard in turn with exactly today's command: the same seeds and corpus handling, and `-- -max_total_time=60`;
   - **don't stop at the first failure:** run every target, record which failed, upload each failed target's `fuzz/artifacts/<target>` under its own name (as today), then fail the job if any failed;
   - **job summary:** the targets run and their results.
3. **Keep:**
   - `if: needs.changes.outputs.fuzz != '[]'`, and `ci-ok`'s `needs`;
   - the job's permissions, pins and `runs-on`.

   Don't change any other job.
4. **Runner guard:** the matrix stays computed from `changes`, as today's is. `.github/scripts/runner_guard.py` and its tests are **not yours**: the guard is security-sensitive, so it's never edited on Sonnet (CLAUDE.md). If they check the fuzz matrix's shape and fail, stop and tell the runner (a `runner question:` comment); the runner or an Opus slice makes that edit.
5. **`ci.yml` is shared** with M8-REL-2 (one relevance step, slot 5). Whichever lands second merges `main`.
6. **Owner review:** until the owner answers queue item 50, the owner reviews `ci.yml` and `.github/scripts/` changes before merge (`docs/operations/bench-runner.md` step 3). The runner asks the owner when it's ready.

## Rules
- Never shorten the 60 s or drop a target: that would loosen a gate.
- Per-target crash artifacts stay separate. A held crash input still never goes into a commit or a public artifact beyond today's behaviour (`docs/security/v1/README.md` §2).
- **Owns:**
  - `.github/scripts/ci_changes.py` and its tests;
  - the `fuzz` job in `.github/workflows/ci.yml`;
  - `docs/decisions/*-X-ci-fuzz-pack.md`.
- **Evidence in the PR body:**
  - on the PR's own CI, the number of fuzz jobs and their total runner-minutes, against a recent store PR's 58 jobs;
  - one forced failure on a scratch branch (never merged) showing the failed target named and its artifact uploaded. Describe it in words, with no CI ids.
- **Step 0 first** (PR comment `runner question:`, or through the Duet chat): the shard count, the job's step list, and how a failure is collected. Then wait for the runner's go.
