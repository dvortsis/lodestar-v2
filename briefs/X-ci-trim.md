# X-ci-trim: CI gives each change its answer faster, and `main` is red only when something is wrong

**Model:** Opus (the merge gate). **Kind:** core. **Branch:** `slice/X-ci-trim`.

## Why (measured 2026-12-22)
- CI is the build's bottleneck. A one-file test fix waited over 80 minutes, and 12 runs were queued.
- Job times on that fix (#1637, minutes): Windows tests 48, 35, 33 and 22; the Windows service smoke 37; Ubuntu tests 21, 19, 18 and 14; the Docker smoke 12; six fuzz shards of about 10 each; the rest under 8.
- **macOS isn't a shipped platform,** yet its four shards run on every push to `main` and nightly. GitHub often has no machine for them, so since X-ci-ok-allowlist `main` reads red with nothing wrong (de58b0e2, and the nightly at e9aed299).

## Step 0: no code, one message to the runner
1. **Where the minutes go:** for a week of runs, the total machine minutes and the queue wait by job and by kind of event (pull request, push to `main`, nightly, release).
2. **macOS.** The runner's proposal: its shards leave `ci.yml`'s `test` matrix and `ci-ok`, and run once a night in a workflow of their own. A failure there opens or updates one tracking issue, as the all-themes nightly does. A shard that gets no machine is reported as "not run", never as a pass. Say what is lost, and check that the macOS-only findings of recent weeks would still have been caught within a day.
3. **What else saves time without hiding a failure:** for example, building the tests once per platform and sharing them between shards; better caches; the fuzz shards and the Windows service smoke only for the paths they cover, plus nightly; lighter pull-request runs with the full set on `main`. For each: minutes saved, and what could slip through.
4. **What must not change:** `ci-ok`'s allow-list and its proof of a full job list; every Linux and Windows test still runs before a merge, or on the merge itself with an automatic stop if it fails; the release workflow; every pinned action and permission.
5. A target: the time from push to `ci-ok` for a typical change, now and after.
6. Size and split. One PR per idea is fine.

## Owns
`.github/workflows/ci.yml`, a new nightly workflow, `.github/scripts/ci_changes.py`, `test_shards.py` and their tests, `.github/scripts/test_ci_ok.py` and `test_workflow_concurrency.py` (to match, never to loosen), `runner_guard.py` and its test (pins only), `docs/decisions/*-X-ci-trim.md`. `runner/standards.md` and `runner/README.md` changes: propose the text in the PR, and the runner makes them.

## Process
`runner/standards.md`, the steward skill, `/security-review` and a fresh self-review. **Push only when the runner says so:** a release is using the queue.
