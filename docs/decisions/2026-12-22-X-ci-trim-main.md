# X-ci-trim decisions (PR 3: pushes to `main` run what they need)

CI only; the runner approved the plan and the rulings below on 2026-12-22. This refines `2026-12-20-X-ci-main-concurrency.md` and `2026-12-22-X-ci-ok-allowlist.md`, and tightens `ci-ok`.

## A push skips the heavy jobs when nothing they test has changed since they last passed
- **The rule is the pull request's own.** `ci_changes.py` looks at what changed; if no file would select a heavy job on a pull request, all of them skip. It's all or none.
- **"Since" is the newest older push run whose heavy jobs all passed, or are running now,** not the push's `before` (runner). A merge whose run was cancelled is covered by the next one. On 2026-12-22 seven push runs were cancelled before their tests were chosen, one of them for a Rust change.
  - A waiting job doesn't count, because it can still be replaced or cancelled. Nor does a failed one: a docs merge must not go green over a red Rust merge. A run that skipped its heavy jobs doesn't count either.
  - **One gap is left:** a run whose heavy jobs were running can still fail, or be stopped by hand, after a docs merge relied on it. The docs merge stays green while the older run reads `failure` or `cancelled`. The next push covers it. Until then only the runner's sweep shows it, by reading the newest run whose heavy jobs all ran, and treating a cancelled one as untested.
  - `filter budget (§20.8)` has to have passed too, although it's outside `ci-ok`. When it fails on a noisy runner, the next merge runs everything.
- **When it can't tell, they run:** no such run among the last 20, an API error or a short listing, a commit missing from the clone or not in the head's history, or a lookup job that failed or said nothing.
- **Three files that Rust tests read join the Rust path rules:** `release.yml`, the Dockerfile and the portable README. Pull requests missed them too, and `main` was the backstop. A test now finds any file in the main folders outside the crates (`docs/`, `packaging/`, `.github/` and so on) that Rust code names in full and the rules miss.
- **`.gitattributes` and the clippy and rustfmt settings join them too** (runner): the first decides line endings on Windows for files Rust tests read.
- **The unsafe-code check gets a job of its own on every run** (runner). It reads workflows, scripts and Dockerfiles that no Rust path rule selects, so its static part (`--static-only`) has no path rule and needs no other job. The full check stays in `fmt + clippy`.
- **The drift jobs still run on every merge,** and the nightly and manual runs still run everything.

## The lookup is a job of its own, `untested`
- **It has `actions: read`, and runs only on pushes to `main`,** so no pull request run has that scope unless it edits the workflow (runner). Its token is on the one step that reads the API, before anything is checked out.
- **`changes` doesn't need it,** though the ruling said so. GitHub's docs say a skip applies to every job down the chain. The lookup is skipped on pull requests, so every job after `changes` would have been skipped too, with `ci-ok` green. Only the heavy jobs need the lookup, and their `if:` starts with `!cancelled()`, which stops that. A test keeps any other job from following it.
- **If the lookup job itself fails,** the heavy jobs run and `ci-ok` fails, as for any other need.

## A job that won't run stays out of the shared group
- Heavy jobs share one group per job across pushes to `main`, and a newer one replaces a waiting one. GitHub doesn't say whether a skipped job takes a place there, and no past run shows it.
- So the group asks the same question as the job's `if:`. A job skipped by the lookup gets its own run's group (runner).

## `ci-ok` asks for more
- **A heavy job that never started is excused only if a newer push run has that same job** waiting, running or finished. One that was stopped before it finished doesn't count. Before, any newer run was enough, and now that run may have skipped the job.
- **A heavy job that reads `skipped` on a push fails the check** unless `untested` said the heavy jobs aren't needed.
- **A job in `ci-ok`'s needs that `changes` selected must not read `skipped`,** on any event (runner, for the heavy jobs; this covers the others in its needs too). On a push the heavy jobs follow the rule above instead. `ci-ok` accepts a skip, so whatever wrongly skipped the tests on a pull request would have read green. Two more skips are allowed: the 60 s fuzz job on a push or the nightly, and the Windows service smoke on release branches and tags, which it refuses. `filter budget (§20.8)` stays outside `ci-ok`'s needs, so none of this covers it.
- **Every matrix leg `changes` asked for must be there.** A matrix that lost its Windows shards, or a fuzz shard, would otherwise have ended as a success.
- **A failed heavy job is never excused,** whatever a newer merge ran or skipped.
- **When they were skipped, the log says so:** `ci-ok: heavy jobs skipped, nothing they test changed; this run says nothing about them`.

## A green run on `main` no longer means everything ran
- **The runner's sweep** also reads the newest completed push run whose heavy jobs really ran, from the jobs' own conclusions (`skipped` isn't `success`). Without that, a docs-only merge would hide an older failure. The runner makes that change before this merges.
- **A release cut point** counts only if every heavy job ran in the commit's own run (runner). `ci.yml`'s fuzz job never runs on a push, so it isn't part of that.
- **The list of heavy jobs is `HEAVY` in `ci.yml`'s `ci-ok` job.** A test fails when a job with a shared group, or one that reads `heavy`, isn't on it. `HEAVY_OUTPUTS` in `ci_changes.py` names the path rules that select them, and a test keeps the two in step.

## No 60-second fuzz on pushes to `main`
- `fuzz-nightly.yml` gives every target 600 s a night, and pull requests keep their 60 s.
- **What could slip through:** a crash that only two merges together cause, or a fuzz build they break together, shows up the next morning, not within hours.
- **The nightly now saves the build cache those pull requests start from.** Pushes to `main` used to. Both jobs share one cache key, and the nightly sets the same two `CARGO_` variables, which are part of it. A cache saved by the scheduled run on `main` is visible to pull requests.
- **A missing cache only costs time:** about 4.6 minutes a shard, by the reviewer's measurement (455 s against 180 s). The key includes the compiler, so pull requests pay it from the first new toolchain of the day until the nightly has saved. The nightly often starts hours late, so that can be half the day.
- A test holds the two jobs' key, workspace, toolchain, build command and variables together.
- `fuzz` is no longer a heavy job, because it never runs on a push.

## What it saves
- **Replayed over the push runs from 2026-12-15 to 2026-12-22:** 4,638 machine minutes of fuzz, and 2,337 of other heavy jobs on 11 runs. Before the lookup rule, the estimate was 9,249 in all.
- In 100 of that week's 158 push runs `changes` never ran, many of them under the rules before X-ci-main-concurrency, so a normal week will differ.

## Follow-ups from the review of #1652
- **A hung macOS shard fails.** The nightly's test step stops after 70 minutes, before the job's 80. A job that hits its limit ends `cancelled`, which could mark the whole nightly cancelled, and the runner's sweep skips those.
- **Tests now hold** the exact systems `ci_changes.py` names for each kind of run, the nightly's triggers, and that its tests run on every pull request.
