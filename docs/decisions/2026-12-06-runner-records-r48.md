# Runner records r48

The build runner's records for the evening of 2026-12-06, after r47 (#1346). The calls below are the runner's under `docs/owner-decisions.md` §2.19 and §2.26. The §2.19 flags were sent to the owner before this PR. No owner decision changes.

## Building is paused (the owner, 2026-12-06)
- **The owner's answers to the pause's two questions:**
  - **(a)** If round 1 finds a bug in Lodestar or in the round's tools, one fix session may run for it. X-tunnel-watch-cn (below) is that session.
  - **(b)** Building resumes by itself once the account's seven-day usage limit resets, or earlier if the owner says so. The runner checks at 2026-12-11T00:15Z that the limit no longer warns. It then lifts the pause, turns its throughput and blocker reviews back on, and fills the slots, X-logscrub-cut first.
- **Slices that finished and merged after r47:**
  - X-sec-S5-08-09: #1362.
  - X-welcome-network-step: #1363.
  - X-logscrub-anchored: #1365, the rebuilt branch.
  - X-tunnel-watch-cn: #1366.
  - Each slice's session was archived once it had merged.
- **Still in flight:** X-filter12-fix-b (#1364), on its review round. Its slot pauses after it merges.
- **Superseded branches:** `slice/X-logscrub-anchored` and `slice/X-filter12-fix-b` were rebuilt as fresh branches. Deleting the old ones is the owner's call; the runner listed them for the owner.

## Round 1 (queue item 63)
- **Day 1 started again at 2026-12-06T20:10:40Z**, from the run sheet, through the owner.
- **Step 12 was held before the start.** The tunnel watcher's `check` failed for one arm, because PIA's server list shows a varying subset of servers on each fetch. The runner offered two ways on:
  - A: retry `check`, then run the drill;
  - B: stop and restore.

  The owner chose A. Every drill passed.
- **One arm's leak test failed before the start, and its retest passed.** That's recorded as a note for the day, not a failure.
- **Step 16 runs at or after 2026-12-07T21:15Z,** once `archive.json` exists and the watch and tunnel sessions have ended. No arm is stopped by hand.
- **Day 2 and the watcher fix.** Before day 2, the runner tells the owner whether to run day 2's watchers from a commit with X-tunnel-watch-cn.

## New slice
- **X-tunnel-watch-cn** (core, Opus; round 1's step-12 hold): merged #1366, under the owner's answer (a).
  - The watcher looks the arm's server up in PIA's list up to 12 times, 10 s apart, within 2 min.
  - It keeps the name it finds beside the stack's secrets, tied to the endpoint with a keyed hash.
  - The run sheet's day steps say so (this PR), including that a server the list never shows is looked up again about every 7 min.

## Size raises (§2.26)
- **#1363 (X-welcome-network-step):** the first view is unchanged.
  - `Welcome route (own JS + CSS)`: 12,246 → 12,316 B (+70 B).
  - `Wizard steps (on demand)`: 58,612 → 58,926 B (+314 B), under the +330 B the runner allowed. The answer and address lines reserve room for every text they can show.

## Flags for the owner (§2.19), sent before this PR
- **X-tunnel-watch-cn (#1366):**
  - The lookup loop lives in `Watcher.lookup_cn`, which has the clock and the stop flag. `PIA.server_name` stays one fetch.
  - `check` now writes the kept name file. That's its only write, and it's what lets the drill use the name `check` found.
- **X-sec-S5-08-09 (#1362):** one refinement (detail held until disclosure).
- **Settings for the owner:** the runner sent the owner six GitHub settings steps that finish S5-08 (detail held). S5-08 stays open in substance until two of them are done.

## Fixed forward in this PR
- **`runner/slices.yaml`:**
  - **X-tunnel-watch-cn:** a new entry, and its placement in `runner/dashboard.yaml`.
  - **X-welcome-network-step:** the owns as #1363 merged them, adding `WizardPage.test.ts`, the welcome screenshot baselines and the Wizard steps size entry.
  - **X-filter12-fix-c and X-logscrub-cut:** each gains follow-ups from the reviews of #1364 and #1365 (detail held). The runner gives them to each session by message.
- **`docs/soak/runsheets/host-round1-runsheet.md`:** the drill step and the watcher step describe the new lookup and its timing.

## Process
- **Every round of a held fix gets a hygiene review before its push, not only the first.** The steward skill's §1 item 7 already says so, but one rebuilt branch was pushed before its review. Its text turned out neutral, and the session was reminded.
- **A held branch's later rounds are further neutral commits on the same branch**, with the same subject. The branch is never force-pushed or squashed once pushed. A branch whose history says too much is rebuilt on a fresh `-r2` branch instead.
- **The runner reproduces a blocking finding before ruling on it** wherever a probe exists. This round it confirmed a "hides less than `main`" finding on #1365 that the PR's own oracle couldn't see. The fix pinned that test to `main`'s behaviour.
- **A slice session's own permission check refused a push.** The runner asked the owner rather than pushing the commit another way.

## Candidates for later (no slice yet)
- **Once the owner finishes the control-plane settings step (S5-08):** a small PR that sets the App's bot user ID in `infra/fleet/reader.py`. The runner opens it during the pause, as an exception.
