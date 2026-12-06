# runner-records-r31 decisions

This file records the owner decisions from 2026-11-29 and 2026-11-30 (`docs/owner-decisions.md` §2.96–§2.101), the runner's grants since r30 (#1219), and the refinements flagged to the owner. It's the first records PR from Claude Duet acting as the runner (§2.101). The rulings below are the runner's under §2.19 and §2.26.

## Owner decisions recorded

- **§2.96:** Duet runs all six build slots, and held-fix detail travels by private message only.
- **§2.97:** normal build steps need no owner input.
- **§2.98:** the release go/no-go is the runner's call against the gates. It also settles two things: there's no public pre-release before 1.0, and Duet's PRs merge once reviewed and green.
- **§2.99:** the owner no longer reviews code changes. Every change to `runner_guard.py`, `runner-guard.yml`, `bench-10m.yml`, `ci.yml` and `.github/scripts/` gets a fresh review plus `/security-review`. The three guard and bench files land in their own small PRs.
- **§2.100:** no Lodestar updates to the owner unless something is needed from them.
- **§2.101:** full dev orchestration moves to Duet. The runner session keeps round 1 on lodestar-host and the X-test-vm inbox.

## Runner grants (§2.26)

- **#1235's web event-name size limits:** search 2560 B and pipeline 3904 B. These are the slice's own budgets for the event names it adds. No owner-set number changes.
- **The earlier test grants to X-filter03-fix-c:** the store tests' import, workers, import_insights and swarm files, for that slice's tests only.

## Refinements flagged to the owner (§2.19)

- **The S5-01 password dialog opens with focus in the password field,** not on Cancel (#1230). This refines §10.10.7: the dialog asks for one thing, and typing it is the expected next step.
- **WK-13's release action asks for a fresh password,** with the same `confirm_fresh_password` check as purge (#1233's step 0). Release reverses a protective action on a worker that failed a check, so it's held to the purge bar, not the `resume` bar. This tightens a rule and loosens nothing.

## Rulings in this round

- **X-healthz-store-writes (#1236):**
  - `/healthz` answers 503 `store_writes_failing` once store writes have failed for 60 s without a success between. The 60 s figure is the runner's number, not an owner number.
  - The update probation ignores that one reason, so a full disk can't roll back an update. This loosens nothing compared with today, because `/healthz` never reported store writes before.
  - `lodestar stats` and `lodestar reindex` treat any HTTP answer as a running server, so a 503 no longer reads as stopped.
- **X-e2e-events-nudge (#1237):** the e2e harness keeps nudging the shell until the shell's own events stream starts, not any stream.
