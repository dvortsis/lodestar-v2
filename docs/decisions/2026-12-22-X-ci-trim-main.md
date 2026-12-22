# X-ci-trim decisions (PR 3: pushes to `main` run what they need)

CI only; the runner approved the plan and the rulings below on 2026-12-22. This refines `2026-12-20-X-ci-main-concurrency.md` and `2026-12-22-X-ci-ok-allowlist.md`, and tightens `ci-ok`.

## A push that touches nothing the heavy jobs test skips them
- **The rule is the pull request's own.** `ci_changes.py` looks at what the push changed, from its `before` to its head. If no file would select a heavy job on a pull request, `heavy` is `false` and all of them skip. It's all or none: any such file runs every heavy job, as before.
- **When it can't tell, they run:** no `before`, a commit missing from the clone, or a `changes` job that failed or gave no answer. In the last case `ci-ok` fails anyway.
- **The drift jobs still run on every merge,** and the nightly and manual runs still run everything.
- **What it saves:** 6,251 machine minutes in the week from 2026-12-15, fuzz included, on 46 of 158 pushes.
- **What could slip through:** a file the path rules miss. Pull requests already rely on the same rules, and the nightly doesn't use them.

## A job that won't run stays out of the shared group
- Heavy jobs share one group per job across pushes to `main`, and a newer one replaces a waiting one. GitHub doesn't say whether a skipped job takes a place there, and no past run shows it.
- So the group asks the same question as the job's `if:`. A job that won't run gets its own run's group, and can't replace anything either way (runner).

## `ci-ok` asks for more
- **A heavy job that never started is excused only if a newer push run has that same job** waiting, running, or ended after it started. Before, any newer run was enough, and now that run may have skipped the job.
- **A heavy job that reads `skipped` on a push fails the check** unless `changes` said the heavy jobs aren't needed.
- **A failed heavy job is never excused,** whatever a newer merge ran or skipped.
- **When they were skipped, the log says so:** `ci-ok: heavy jobs skipped, nothing they test changed; this run says nothing about them`.

## A green run on `main` no longer means everything ran
- **The runner's sweep** also reads the newest completed push run whose heavy jobs really ran, from the jobs' own conclusions (`skipped` isn't `success`). Without that, a docs-only merge would hide an older failure. The runner makes that change before this merges.
- **A release cut point** counts only if the commit's own run ran everything (runner).
- **The list of heavy jobs is `HEAVY` in `ci.yml`'s `ci-ok` job,** and only there. A test fails when a job with a shared group isn't on it.

## No 60-second fuzz on pushes to `main`
- `fuzz-nightly.yml` gives every target 600 s a night, and pull requests keep their 60 s. That saves another 2,998 minutes a week.
- **What could slip through:** a crash that only two merges together cause shows up the next morning, not within hours.
- `fuzz` is no longer a heavy job, because it never runs on a push.
