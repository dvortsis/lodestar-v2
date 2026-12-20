# X-ci-main-concurrency decisions

Blocker register B-12: at dozens of merges a day, main's push runs queued behind each other in `ci.yml` and `web.yml`. A burst of merges waited on one full run (about 50 minutes with Windows), and a run that was replaced while pending was dropped whole, its drift checks included. The design below is the runner's call (`docs/owner-decisions.md` §2.33), and it refines X-ci-main-signal (2026-11-12).

Owns:
- `.github/workflows/ci.yml`, `.github/workflows/web.yml`;
- `.github/scripts/test_workflow_concurrency.py`, by the runner's grant;
- the `ci-ok` script extraction in `.github/scripts/test_test_shards.py` and `test_ci_changes.py`, and a comment in `ci_changes.py`, by the runner's grant;
- this file.

## Every merge's run starts
- **Each push to main gets a workflow group of its own,** `main-<run_id>`, in `ci.yml` and `web.yml`. So every merge's run starts, and every drift check runs on every merge.
- **What counts as drift:** in `ci.yml`, `changes`, the openapi drift, the size budget, the small tool checks, `windows-service-smoke` and `ci-ok`. In `web.yml`, the one `web` job, which holds the size check.
- **The status-connector, slices and dashboard checks** are in `status-connector.yml`, which this change leaves as it is.
- **Pull requests, the nightly and dispatch** keep their groups: a pull request's newer push still cancels its superseded run, and the nightly has its own group.
- **Release and tag runs** are in `release.yml`, which this change leaves as it is.

## Heavy jobs replace a pending one, never a running one
- **The heavy jobs in `ci.yml`:** `lint`, `test`, `fuzz`, `importer`, the latency, relevance, filter and logging benchmarks, `mmap-retention`, `windows-gc-stress` and `soak-collector-windows`.
  - On a push to main, each one (each matrix leg) shares one group across runs, with `cancel-in-progress: false`.
  - A running heavy job finishes. A newer merge replaces only the one waiting behind it.
- **Main keeps its Windows signal.** A running Windows test always completes, so main gets one about every 50 minutes, not only from the nightly. That was X-ci-main-signal's reason for never cancelling main runs. Cancelling a running heavy job would have lost it.
- **The group is shared only by a push to `refs/heads/main`.** Every other event uses its own run id.
  - A scheduled run's ref is `refs/heads/main` too, so a group keyed on the ref alone would let a merge replace the nightly's pending Windows and macOS legs.
  - A dispatch on main is kept apart in the same way.
- **`windows-service-smoke` is drift, never replaced.** It checks a push's changes from `before` to its head, so a replaced run would leave that push's changes unchecked.
- **`reporting-overhead` and `insights-budget` have no group.** They run only on the nightly and a manual run, never on a push, so no merge can queue behind them.
- **The cost:** every merge starts its own run, so the drift jobs, and `windows-service-smoke` when its paths change (about 35 minutes cold), run once per merge. That adds load on the Windows runners. A replaced pending run used to drop them.

## `ci-ok` on main
- **A heavy job replaced while pending reads `cancelled`.**
  - On a push to main, `ci-ok` passes a `cancelled` need only when all three hold:
    - it's one of the heavy jobs;
    - it never started: the Actions API shows no runner for any cancelled job in the run, which rules out a timed-out or hand-stopped job;
    - a newer main push run of this workflow exists: the newest run's `run_number` is higher than this run's.
  - A cancelled drift job always fails.
  - It reads that through the Actions API, with `actions: read` on the `ci-ok` job only. The token and values reach the script through `env`.
  - A `failure` still fails.
- **On pull requests and every other event,** `ci-ok`'s check is the same step as before, byte for byte.
- **A superseded main run** then ends `cancelled`, which the blocker sweep doesn't count as red. That relies on the runner's sweep (`tools/blockers.py`, kept outside this repository): it skips `cancelled` runs when it picks main's latest result, so a superseded run never hides a failed one. Nothing in this repository tests it.

## The test
`.github/scripts/test_workflow_concurrency.py` pins all of the following:
- pull-request-only cancellation at workflow level;
- the per-run main group in both files;
- the nightly's own group;
- the heavy jobs' groups: shared only by main pushes, never cancelling, with each matrix leg's keys;
- no shared group on any other job;
- `ci-ok`'s permissions (`actions: read` only) and its check off main, byte for byte;
- the main-push check, run against a stand-in `gh` in each case: a failure, a replaced heavy job, no newer run, an unreadable answer, a job that had started, and a cancelled drift job.
