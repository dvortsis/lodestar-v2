# runner-records-r29 decisions

This file records:

- the fix slices and helper slices added since r28;
- the scope grants the runner gave fix sessions;
- the runner's calls since r28.

The rulings are the runner's under §2.19 and §2.26. Flagged calls are listed for the owner, who can veto them (queue item 60). Held findings are named by id, severity and surface only (`docs/security/v1/README.md` §5).

## Plan changes

- **X-filter03-fix-b split at step 0** into two slices (the runner's call). Both are child-safety core, and the detail goes to the session by message only:
  - **X-filter03-fix-b:** FILTER-03's second part. It's building in the runner's slot 6.
  - **X-filter03-fix-c (new):** FILTER-03's third part. It follows X-filter03-fix-b, because the two share their owns.
  - X-filter03-leftovers and X-sec-S8-39 now wait for X-filter03-fix-c. R-v1-cut and G-v1-security gain X-filter03-fix-c.
- **X-upd-notice-owners (new, helper):** the Updates screen explains a Windows update refused with `owners_unconfirmed` in plain words, with its next step, in English and Chinese.
- **X-stream-client-key (new):** the event and log streams use one client key with the rest of the API (the runner's call). It runs in the API lane, one at a time with the other slices that own `crates/api/**`.

## Scope grants

- **X-sec-S5-11-12** had `crates/lodestar/src/windows/**` from its launch. `runner/slices.yaml` now lists it.
- **X-sec-S8-28** has `crates/lodestar/src/windows/**`. Its store changes go by request while X-filter03-fix-b changes the store. It never runs beside X-win-upd-first-rollback.

## Runner calls since r28

- **The API lane.** X-sec-S8-18 (#1214) ran beside the FILTER-03 fix in `crates/api/**`, because the two changed no file in common. X-sec-S8-16 follows in the same lane.
- **#1204 was rebuilt as #1213.** The repository merges with merge commits, so every commit on a PR lands in `main`. #1204's history had work-in-progress commits with no body (`runner/standards.md`), so its session rebuilt the same reviewed change as one commit. The runner checked that the code differs only in the review's last asks, then closed #1204 as superseded.
- **A merge commit title slip.** The runner wrote one merge commit title by hand instead of copying the PR's title, and it carries an extra "Track Q:". It can't be changed on `main`, and the dashboard reads the PR title, not the merge commit. The runner now copies the exact title before every merge.
- **The dashboard estimates** moved by a day at the 12:03Z review: the 1.0 cut is likely 2026-12-06, and the tag 2026-12-08 (2026-12-09 in the slow case). M8-SEC-5's held fix slices run only in the runner's two slots.

## Runner refinements since r28 (§2.19): flags for the owner

1. **The search lease counts per client** (X-sec-S8-18, #1214). Architecture §9's "64 per session" is refined to 64 per client. A client is a signed-in session, an API key or feed token, a trusted proxy's user, or else the client address. For a signed-in browser, this is the same as before. A user who signs in through a trusted proxy is one client on every device.
2. **Three rulings in the FILTER-03 fix (#1213) were the runner's.** Their detail is held, so the runner gives it to the owner directly.

## Still in the owner queue

- **Item 57:** a third slot for the held fixes, since several are waiting for one of the runner's two slots.
- **Item 60:** the r27 and r28 flags and this file's flags.
- **Items 45 to 56, 58 and 61** are unchanged.
