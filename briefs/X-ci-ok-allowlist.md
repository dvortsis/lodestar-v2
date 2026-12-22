# X-ci-ok-allowlist: A failed or abandoned job always fails the required check, and a hung test job stops early

**Model:** Opus (the merge gate). **Kind:** core. **Branch:** `slice/X-ci-ok-allowlist`. Urgent: merge checks rely on this.

## Why (audit 2026-12-22, F-107 and F-108; confirmed by the runner)
`ci-ok` is the required check, and it can pass when a test shard failed. Both of its steps look only for the words `failure` and `cancelled`. On two main push runs (at 2f5683a5 and 830f91e5), one matrix shard of `test` failed and others were cancelled, yet `ci-ok` passed. The audit read `needs.test.result` as `abandoned` there. A deny-list lets any word it doesn't know through.

Separately, `test` has no useful time limit, so hung macOS jobs have run for hours.

## Do
1. **Confirm the cause** from those two runs' `ci-ok` logs (the step echoes the results). Quote the word in the PR.
2. **`ci.yml` `ci-ok`, both steps: an allow-list.** Each need passes only as `success` or `skipped`. Anything else fails, including a word nobody has seen yet.
   - Keep the replaced-heavy-job exception on main pushes, with the same proof as today (never started, and a newer main push run exists). It covers `cancelled`, and `abandoned` only when no job of that need failed: read the jobs' own conclusions, all pages of them.
   - A job that ended `failure`, `timed_out` or anything but `success`, `skipped` or an excused `cancelled` fails the check, whatever its need's summary says.
   - If the jobs can't be read, fail.
3. **The same for every aggregate check:** `e2e.yml` (around line 295), `web.yml`, and any other job that reads `needs.*.result`. List them in the PR.
4. **Make it testable:** put the decision in a small script in `.github/scripts/` (standard library, `python3 -I`), with unit tests over recorded needs and jobs JSON. Cover: all green; skipped; a failed shard beside cancelled ones; `abandoned`; an unknown word; replaced heavy jobs with and without a newer run; an unreadable API answer; more than one page of jobs. The two real runs are fixtures (names and conclusions only, no run ids).
   - Those jobs need a checkout for the script. On pull requests, the check must not run a version of the script that the PR changed: take it from the base commit, or keep the logic inline with the tests extracting it from the workflow. Say which you chose and why.
5. **`timeout-minutes` on `test`,** from measured times: at least twice the slowest normal shard on each platform. Do the same for any other heavy job without a limit.
6. If `runner_guard.py` pins any of this text, update the pin and its tests. Don't loosen a rule.

## Owns
`.github/workflows/ci.yml` (`ci-ok` and `timeout-minutes` only), the aggregate job in `e2e.yml` and `web.yml`, the new script and its test, `.github/scripts/runner_guard.py` and its test (pins only), `docs/decisions/2026-12-22-X-ci-ok-allowlist.md`, and this slice's entries in `runner/slices.yaml`. X-bench-open-vocab also edits `ci.yml` (one step beside `size-report --gate`): stay out of that job.

## Done when
- Each case in 4 fails or passes as listed, and the two fixtures fail with the new logic and pass with the old one.
- The runner guard and its tests pass, and /security-review is clean.
- CI is green on the PR, and the PR shows the check's output on its own run.
