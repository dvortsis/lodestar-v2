# X-release-publish-needs: a tag's images wait for every package and the draft

**What:** on a tag, the jobs that wait for the owner form one line: Windows package → draft release → images → release and update manifest. Until now the images waited only for the Docker smoke and the arm64 build, so they could be public, `:latest` included, before the Windows package was even built. In v0.6.0's run they went out while the ARM tarball was red, about 4 hours before the draft existed.

- **The draft** (`package-release`) also needs `smoke` and `build-arm64`. Its condition names the success of each of its seven jobs.
- **The images** (`publish`) also need the draft's success on a tag.
- **The last job** (`update-manifest`) is unchanged.

**A skipped or cancelled job counts as not done.** `build-arm64` depends on a job that's skipped on every tag, which would skip the draft too, so its condition needs `!cancelled()`. That turns off GitHub's own rule that every needed job succeeded; each success is therefore asked for by name.

**Four approvals instead of three** (runner, 2026-12-25), and about 10 minutes more per release when each is given at once, about 20 when the owner would have given the first two together. On v0.6.1 the Windows job took 18 minutes and the images 21. One approval covers every job that waits in the environment at that moment, so images and draft waiting together meant one click for both. In a line, each approval stands for one thing. One environment per stage would do the same with more settings and copies of the signing key; it isn't needed.

**The nightly's images** come 5 to 30 minutes later (6, 14 and 27 by the times of the last three): the job now waits until the package jobs have ended. They don't have to succeed, as before. A second job for the nightly would have been a second place with `packages: write`.

**The web UI build is kept 14 days,** like the packages, not 1 (runner, 2026-12-25). The Windows job waits for the owner before it reads it, so an approval a day later would have failed.

**Supersedes** two statements of `2026-12-24-X-release-publish-job.md`: that the image job doesn't wait for the draft job, and that three approvals are enough. Its check of the release's text before anything is built stays.

**The guard** (`runner_guard.py`)
- Both conditions and the `needs` of both jobs are pinned.
- New: of any two jobs of `release.yml` that can use the `release` environment, one must need the other, directly or through others. Any expression counts as `release`; only a plain other name doesn't. A job that waits can't have a matrix, and no job may call another workflow.
- New: the draft must rest on the success of every other job of `release.yml`, but for the two after it and the pull-request-only `arm64-needed`. A build or test job added later has to be put before it.
- New: no job and no step may have `continue-on-error`.
- New: the Windows package's and the draft's environments are pinned, as the other two already were.
- `test_runner_guard.py` evaluates the file's own conditions for each needed job failing, cancelled and skipped, on a final tag and on an `-rc` tag, and for the nightly.

**Unchanged:** the tag check, the fork and event conditions, permissions, environments, keys and signing. A pre-release still moves neither `:latest` nor `:X.Y` (`test_a_pre_release_takes_neither`).

**The runbook** is `docs/operations/release.md`: the approvals, what each makes public, and what a re-run does.

**Not provable before a real tag:** GitHub's own order of the approvals. A release candidate shows the first three; its last job publishes no release.
