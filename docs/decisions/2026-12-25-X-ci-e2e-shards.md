# X-ci-e2e-shards decisions (PR pending)

- **A pull request's browser tests run as three jobs side by side** (runner, 2026-12-25). The one job, `playwright (core, matrix, sample, motion, keyboard)`, took 19 to 25 minutes in four runs that day: 17 to 22 minutes of tests on four workers and 2 to 3 minutes of start-up. Now `playwright (1 of 3)` to `(3 of 3)` each run one part of Playwright's own `--shard`. Those runs' test times, replayed over the parts, give 6 to 8 minutes of tests for the longest one, so about 9 to 11 with the start-up. That's an estimate; the pull request has the first run's times.
  - **`results-scroll.routes.test.ts` runs its own tests side by side.** Playwright gives a spec file to one worker, and this one took 7 to 9 minutes there: it alone would have kept its part at 11 to 13 minutes of tests. Its tests share nothing, so it now sets `mode: 'parallel'`.
  - **Three, not four:** a fourth adds 2 to 3 machine minutes and another job in the queue, and by the same replay the longest part gets no shorter, since `--shard` splits by the number of tests, not their time.
  - **By `--shard`, not by project:** `core` alone is over half of the test time.
- **The parts are always the whole suite.** Each job runs part `n` of as many parts as the matrix has jobs, so the list and the total can't disagree. The rotating themes come from the run's number, which every part and a re-run share.
- **Pictures are still made in one job.** With the marker file or the manual input the matrix is a single job that runs everything, as before. A job that makes pictures uploads every picture in the tree, so three would overwrite each other's new ones with old ones. The step refuses to make pictures when it isn't the only job. `commit-baselines` is unchanged.
- **`e2e-ok` reads the parts' combined result,** which is `success` only when every part passed. It fails when a part failed or was cancelled, and when the parts were skipped although the browser tests apply. It still passes when they don't apply.
- **Every part runs to its end** (`fail-fast: false`), and a failed one uploads its own report, `playwright-report-<n>`.

`E2eShardsTest` and `OtherAggregatesTest` in `.github/scripts/test_ci_ok.py` hold these; every pull request runs them.
