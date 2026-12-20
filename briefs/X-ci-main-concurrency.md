# X-ci-main-concurrency

Slot 1. CI. Branch `slice/X-ci-main-concurrency` from current main. PR title `X-ci-main-concurrency: A newer push to main cancels the heavy jobs of a superseded main run`.

## Goal
Blocker register B-12: at dozens of merges a day, main's push runs queue behind each other. A newer push to main cancels the heavy jobs of the superseded main run.

## Rules
- **Every post-merge drift check still runs on each merge:** status-connector, size, and the slices and dashboard check. Only heavy test and build jobs are cancelled.
- **Pull-request runs keep their behaviour.** Release, nightly and tag runs are never cancelled.
- **`ci-ok`** (the required check) must still report correctly on pull requests.
- **Step 0:** list which jobs in `ci.yml` and `web.yml` are heavy and which are drift checks, the `concurrency:` design (workflow-level or job-level, the group key, `cancel-in-progress` only for `refs/heads/main` pushes), and how a cancelled main run shows in the blocker sweep (`tools/blockers.py` in runner-state reads `cancelled`; say whether it needs a note). Wait for the go.
- **Reviews:** ci.yml changes get a fresh review and /security-review (owner-decisions §2.99). No `pull_request_target`.

## Owns
- `.github/workflows/ci.yml`, `.github/workflows/web.yml`;
- `docs/decisions/2026-12-20-X-ci-main-concurrency.md`.

Never beside X-guard-startup.
