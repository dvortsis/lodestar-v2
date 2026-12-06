# X-win-service-smoke: Windows CI installs the service and runs its update and rollback steps for real

Runner brief, 2026-12-06. Opus, core: CI and the Windows service's update path. On R-v1-cut's path (§12.2). From runner records r30.

- **Branch:** `slice/X-win-service-smoke` from current main (after #1344, merged as 345aa05b). **PR title:** `X-win-service-smoke: Windows CI installs the service and runs its update and rollback steps for real`.
- **Owns:** `.github/workflows/ci.yml`, `crates/lodestar/tests/windows_service_smoke.rs`, `docs/decisions/*-X-win-service-smoke.md`. Test fixtures, a helper script under `.github/scripts/` and `.github/scripts/ci_changes.py` (if the job needs a change-detection entry) are granted at step 0.
- **No change to product code.** Anything the smoke finds goes to the runner as a finding, with a reproduction. The runner slices the fix.
- **Never beside another slice that changes ci.yml** (X-ci-main-concurrency, X-ci-fuzz-pack, X-crfix-ci-tests). None is running now.
- **Communication:** message the runner (`send_message` to `@parent`) for step 0 and `ready <PR> <full sha>`.

## Goal
Today the Windows service's update and rollback steps are tested only through fakes. Add one Windows CI job that:
1. builds (or reuses from the existing "MSI and portable zip" job's artifact) the MSI for this head, and installs it on the runner as the real service;
2. drives a staged update to a second, higher-versioned build through the real service control manager and the real helper;
3. drives a failed probation (the new version doesn't come up healthy) and its automatic rollback;
4. after each step, asserts the store (the version and schema the service opened), the service's start mode and state, and the update journal.

## Step 0
Send the runner:
- How the second, higher version is produced in CI. A rebuild with a bumped version, or a version override the product already supports? No product-code change is allowed.
- How signing and trust are handled on the runner. The helper verifies signatures and a trust floor: is there a test key path the product already supports, or does the job need a granted test-only trust root? Say exactly what it changes and why it can't reach a release build.
- How a failed probation is caused without product changes.
- The job's cost (minutes), and whether it runs on every PR touching the update path or only on main and on a schedule. Recommend one, given that each push already runs about 37 jobs.
- The files you'll change, an estimate of changed lines, and how a red smoke reads in the log (the journal and the service state dumped on failure).
Wait for the runner's go.

## Rules
- ci.yml changes get a fresh review and /security-review (owner-decisions §2.99). No `pull_request_target`, no secrets in the job, and least-privilege `permissions:`.
- No fixed sleeps. Wait on service state and health with deadlines of at least 10 s, and longer where the service's own timers need it.
- No CPU load tests 06:00Z–15:00Z. One Windows job per push is fine; don't loop it locally.
- Check every claim in the PR body and the decisions file against the job's real output before `ready` (B-7). Show one green run and one deliberately broken run (for example a wrong assertion, reverted before `ready`) in the PR body.
- Write the branch name out in full when pushing (`git push -u origin slice/X-win-service-smoke`). Push once per round of fixes.
- Follow `.claude/skills/steward/SKILL.md`. The runner merges.
