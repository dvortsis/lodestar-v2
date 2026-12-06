# Runner records r44 (2026-12-05)

The build runner's records for 2026-12-05, after r43 (#1323).

## The pull_request_target block (owner-decisions §2.104)

- **What happened:** from 2026-12-04, every pull-request run of `unsafe-policy-guard` and `operator-tripwire` ended in startup_failure. The tripwire's scheduled and comment runs were fine (the guard has no other trigger), and neither file had changed. The first failure came at the first pull-request event after a quiet spell from 2026-11-30T15:14Z to 2026-12-04T00:33Z (the tripwire's first failure; the guard's came at 01:04Z), which is why it shows from 12-04, not 12-02.
- **The cause:** the owner read it on a failed run's page, and the runner proposed options. Since 2026-12-02, GitHub blocks the `pull_request_target` trigger in public repositories unless an Actions event policy allows it.
- **Decision:** keep both designs.
  - The unsafe-code guard runs main's copy of the check against the pull request's files as data (`docs/decisions/2026-11-30-X-sec-S8-42b.md`). On `pull_request`, the pull request's own copy of the workflow would run, so a pull request could change the check that judges it.
  - The tripwire needs to write to pull requests (`docs/decisions/2026-11-11-OP-4.md`).
  - Neither workflow runs code from the pull request, so allowing the trigger for exactly these two files is safe.
- **What the runner asks of the owner:** allow the trigger for these two files, or for the repository if the setting can't be narrower (`runner/dashboard.yaml` queue item 64, rewritten, with where the setting is and the fallback).
- **Until then:**
  - each pull request's own CI copy of the unsafe-code check still runs;
  - the tripwire's hourly sweep still runs;
  - **before each merge**, the runner runs main's copy of the check over the pull request's head, as the blocked workflow did, and fails the merge if a changed workflow adds `pull_request_target`. All four open pull requests passed on 2026-12-05;
  - after merge, the runner runs main's check over main on every 3-hourly heartbeat. It was ok at `a5d73ef0`. That is detection after merge: it can't catch a change that weakens the check itself, because the weakened check would then be main's;
  - two commits changed `.github/scripts/unsafe_policy.py` while the guard was down (2026-12-04T03:47Z and 04:32Z, both tightening). The check as it stood before them (2026-11-30) passes over current main, so nothing they could have loosened let anything in;
  - the runner's merge check (`tools/truth.py` on `runner-state`) lists these two startup failures as known and blocks on any other;
  - **kept for good, whatever the setting:** the runner's merge check fails any pull request whose changed workflows add `pull_request_target`, so a repository-wide allowance never lets a new one in unreviewed. Only the main-copy check over each head and the main sweep come off once the trigger is allowed.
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

- **Schedule:** every 6 h at :33 past 03, 09, 15 and 21 UTC (about 3 h off the throughput review), as a scheduled task in the runner session, and at once on a P1 seen on any wake.
- **First run, 2026-12-05T20:0xZ, five entries:**
  - B-1 and B-2 are the block above, known;
  - B-3: two re-runs that morning, both real flakes, already fixed by #1305 and #1306;
  - B-4: a pull request left from the Duet period, parked;
  - B-5: a ready held-fix slice couldn't launch: its held detail was on file under the ids it had before a renumbering, with no map. Recovered the same hour; the guard is a local index from current to old ids, and a rule to add the map whenever held ids are renumbered.
- **This PR's own review** tightened the sweep: failed API calls now print ERROR and exit non-zero; an 8 h default window usually keeps it under the API's 1000-run list, and a capped list is reported; the slot limit comes from `phase_total`. It also put the two known exceptions into `truth.py`.
- **Principles:** the review never lowers a gate, skips a test, loosens an owner or security decision, or works around a permission. Those go to the owner with a recommendation. The register is public, so held findings appear by id, severity and surface only.

## Flags for the owner (§2.19, §2.26)

- **The pull_request_target call is the runner's reading of "Go with what you think is the best strategy".** It keeps a security design and asks the owner for one GitHub setting, rather than rebuilding two workflows in a way that would weaken it. A rebuild would go to the owner first.
