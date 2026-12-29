# X-cut-ready decisions

A dry run of the path from `main` to v1.0.0 found steps that were missing or wrong. The runner ordered them written down (2026-12-29). Texts only: no product code, and nothing about a gate's limits changes.

## The cut
- **The owner creates `release/v1.0`,** at a commit the runner names, with a block in `docs/operations/release-day.md`. The ruleset "release branches" lets the repository's admin role do it, and sessions use that login, so it's `.claude/hooks/merge-guard.sh` that keeps sessions out (X-sec-S5-05-07). That stays.
- **The block can't move a line that exists:** its push goes through only if GitHub has no such branch. Its git commands were tried on a local repository: a new branch, the same commit again (nothing to do), and another commit (refused as `stale info`). The PowerShell around them wasn't run, for want of it on the machine.
- **One release pull request holds everything the candidate needs,** the release text included. Nobody merges into the line, so each further pull request would cost the owner a script. With all of it in the candidate, v1.0.0 can go on the candidate's own commit.
- **`main` goes to 1.1.0 after the line exists,** because the cut commit has to say 1.0.0.

## What was tried
In a throwaway checkout of `main` at `94fde4779`:
- `set_version.py 1.0.0 --release` changes the three Unraid templates and nothing else, and `validate.py --release v1.0.0-rc.1` accepts them.
- `check-metadata` refuses `v1.0.0-rc.1` without `docs/releases/v1.0.0.update.json` and accepts the draft in `docs/operations/v1-gates.md`. `claims.py` agrees with it on what `main`'s nightly of 2026-12-29 did from 0.5.1, 0.6.0 and 0.6.1.
- `release_ready.py v1.0.0-rc.1` on that commit names what is missing: the pins, the metadata, a higher version on `main`, and `e2e-ok`, which only a pull request gives.
- `set_version.py 1.1.0` runs clean.

## The gates' page
- **`docs/operations/v1-gates.md` has a row for each gate,** a short method for the four without one, the order of the days, and the questions. It takes every limit from a decision that exists.
- **The bounded-load check needs no run:** the 24-hour run's verdict already fails its settings checks when the crawler asks more than its preset allows. The per-node caps and the node ids can't be read from the metrics, which hold no address, so tests prove them.
- **The long GitHub checks run on the release pull request's head,** before the tag. The owner's script tags that very commit, and a fault found there costs no version number (`docs/owner-decisions.md` §2.145).
- **G-v07's four test files don't exist,** though G-v1-audits took over its checks. The page lists the tests that do, and asks for the comparison before the cut.

## Corrections
- **The candidate's MSI is `lodestar-1.0.0-x86_64.msi`.** Windows installers take a plain version, so every candidate's file has the same name as the final one. The Windows page named a file that won't exist, and v0.5.1 as the last release.
- **`docs/legal/operator-guidance.md` names version 7 of the Legal Notice,** as `main` carries since 2026-12-26. That status line is the runner's wording (`docs/owner-decisions.md` §2.57; `2026-11-12-X-event-log-followups.md`), and each raise of the version has changed the number in it. Nothing else on the page changes.
- **The notice itself isn't touched.** Its line for 1.0 is a proposal on the gates' page.
- **The times on the owner's page** follow testerbox's sheets, which have measured ones.
