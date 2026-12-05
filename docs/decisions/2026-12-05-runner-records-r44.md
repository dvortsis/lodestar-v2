# Runner records r44 (2026-12-05)

The build runner's records for 2026-12-05, after r43 (#1323).

## The pull_request_target block (owner-decisions §2.104)
- **What happened:** from 2026-12-04, every pull-request run of `unsafe-policy-guard` and `operator-tripwire` ended in startup_failure. Their scheduled and comment runs were fine, and neither file had changed.
- **The cause:** the owner read it on a run's page. Since 2026-12-02, GitHub blocks the `pull_request_target` trigger in public repositories unless an Actions event policy allows it.
- **Decision:** keep both designs.
  - The unsafe-code guard runs main's copy of the check against the pull request's files as data (`docs/decisions/2026-11-30-X-sec-S8-42b.md`). On `pull_request`, the pull request's own copy of the workflow would run, so a pull request could change the check that judges it.
  - The tripwire needs to write to pull requests (`docs/decisions/2026-11-11-OP-4.md`).
  - Neither workflow runs code from the pull request, so allowing the trigger for exactly these two files is safe.
- **What the owner does:** allow the trigger for these two files, when convenient (`runner/dashboard.yaml` queue item 64, rewritten).
- **Until then:**
  - each pull request's own CI copy of the unsafe-code check still runs;
  - the tripwire's hourly sweep still runs;
  - the runner runs main's check over main on every 3-hourly heartbeat. It was ok at `a5d73ef0`, which also covers the pull requests merged since 2026-12-04;
  - the runner's merge check expects these two startup failures and blocks on any other.
- **When the trigger is allowed:** the runner confirms the next pull request's runs start, then drops the stopgap check and the two exceptions (`X-guard-startup`, notes updated).
- **Principles:** no gate is lowered and no test is skipped. This keeps a security decision rather than loosening it.

## A standing blocker review (owner-decisions §2.105)
- The owner asked for "a process to review and assess any blockers or issues to development, root cause, identify, and implement solutions".
- The rules are on `runner-state`, in `reviews/blockers.md`: find, assess and root-cause, fix and verify, learn, record. `runner/README.md` gains a "Standing reviews" section that points to them and to the throughput review.
- **Sweep:** `tools/blockers.py`, on `runner-state`, is read-only and uses public API data. It reports:
  - main red;
  - a workflow failing or unable to start on three or more branches;
  - re-runs;
  - CI queue delay;
  - conflicted, stale or slow pull requests;
  - idle or long-running slots.

  Signals already in the register print as known.
- **Schedule:** every 6 h at :33 past 03, 09, 15 and 21 UTC, as a scheduled task in the runner session, and at once on a P1 seen on any wake.
- **First run, 2026-12-05T20:1xZ, five entries:**
  - B-1 and B-2 are the block above, known;
  - B-3: two re-runs that morning, both real flakes, already fixed by #1305 and #1306;
  - B-4: a pull request left from the Duet period, parked;
  - B-5: a ready held-fix slice that can't launch until the runner recovers its held detail.
- **Principles:** the review never lowers a gate, skips a test, loosens an owner or security decision, or works around a permission. Those go to the owner with a recommendation. The register is public, so held findings appear by id, severity and surface only.
