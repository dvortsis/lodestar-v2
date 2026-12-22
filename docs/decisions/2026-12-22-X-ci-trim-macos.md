# X-ci-trim decisions (PR 2: macOS runs nightly, outside `ci-ok`)

CI only; the runner approved the plan on 2026-12-22. This refines `2026-11-12-X-ci-main-signal.md` and `2026-11-28-X-ci-test-shard.md` (macOS on every push to `main`) and leaves `ci-ok`'s check as it is.

## Why
- **macOS isn't a shipped platform, and GitHub often has no machine for it.** Since `ci-ok` became an allow-list, that alone turned `main` red (de58b0e2, and the nightly at e9aed299).
- **The cost:** 11,632 machine minutes on pushes to `main` from 2026-12-15 to 2026-12-22. Of those, 7,956 were shards cancelled after they started, mostly a hang since fixed, so a normal week is nearer 3,700.

## What changes
- **The four macOS shards leave `ci.yml`** and run in `macos-nightly.yml`, scheduled for 05:23Z daily (GitHub often starts these hours late) and by hand. They run the same script as `ci.yml`'s `test` job; a test compares the copies.
- **The `full-ci` label no longer runs macOS.** Run the workflow by hand on the branch instead.
- **A shard that gets no machine is tried once more** in the same run, after the others. In the eight nightlies of that week, 8 of 32 shards got none, on five nights.
- **Each shard reads "passed", "failed" or "not run".** Only a job that had a machine counts as a result, a failure outweighs a pass, and any word but `success` is a failure. The job's steps must all have passed too. "Not run" is never a pass: the run is green only when all four passed.
- **One tracking issue** (label `nightly-macos`), from runs on `main` only: opened or updated by a failure, or by a shard without a result two scheduled nights running. If the night before can't be read, the issue says that instead. It closes when all four pass, unless a newer run on `main` exists.
- **The report job alone decides the run.** The shard jobs have `continue-on-error`, or a shard whose second try passed would still leave the run red. Two things can't be checked before the file is on `main`: how GitHub treats that setting for a job that never got a machine (at worst the run stays red), and that the API still shows a failed job as failed. The second is why the steps are read as well.
- **`issues: write` is on the report job only.** It checks nothing out, and nothing the tests print reaches it.

## What is lost
- **A macOS failure shows up to a day later, or two if no machine is found,** and covers a day of merges.
- **A timing race gets one try a night instead of several a day.** The week's failed macOS shards had six distinct causes, and of those a nightly would have caught three within a day (the `serve` hang, `mknodat`, the pair-key folder). Linux caught a fourth (the change-scan race). The other two each failed once, and a nightly would probably have missed them.

## For the runner
- `G-v1-ci` dispatches `ci.yml`, which no longer covers macOS. It should dispatch `macos-nightly.yml` on the release candidate too.
- `docs/architecture.md` line 1747 still lists macOS under `ci`; that file isn't this slice's.
- Cancelling a run by hand may start second tries for the shards that were still queued; cancel it again.
- The sweep will see a red `macOS nightly` run on `main` when a shard was "not run". The report job's error says which it was.

## PR 1's result (#1648)
Moving the Windows temp folder to `D:` took the time spent running tests from 71.9 to 50.4 minutes over the four shards, and the longest shard from 45.7 to 38.6 (medians of six runs before, one run after).
