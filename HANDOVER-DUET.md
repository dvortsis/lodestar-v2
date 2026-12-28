# Hand-over: the runner role goes to Claude Duet (2026-12-28)

**The owner's decision** (2026-12-28, about 05:00Z, in the runner session): "Start moving dev sessions to claude duet. Up to 6 concurrent sessions." and "Duet will take over as runner".

- **Duet is "the runner"** wherever `CLAUDE.md`, `runner/README.md`, `runner/standards.md` and `docs/owner-decisions.md` say so, merging included. At most **six** build sessions at once; that replaces eight (§2.127).
- **It started at 2026-12-28T05:19Z:** Duet set `runner_session` in `state.json` to its own session, session_01MMjhnB1NabG7qqzGfcLyRM. The old session merges nothing since then and has removed its merge marker.
- **The merge marker:** the hook lets only a session with `~/.lodestar-runner` merge. In the runner's own container: `echo "session_01MMjhnB1NabG7qqzGfcLyRM" > ~/.lodestar-runner` (`runner/README.md`, "Who merges"). The file is lost with the container.
- **Private security notes** go by direct message only, to the one session Duet names. Nothing here hints at them. This file says "private notes" where something is missing on purpose.
- The hand-overs of 2026-11-30 and 2026-12-20 are in this file's git history. `DUET-SLOTS.md` is history too.

## 1. Where the build stands
- **Released:** 0.6.0 (2026-12-24), 0.6.1 (2026-12-25, security). **Next: 1.0, then 1.1 with the new design.** What 0.6.1 fixed stays private; the private notes say until when.
- **main** is `be721b3a`, green with every test. The store is at V30.
- **One pull request is open:** #1851, X-sec-PURGE-H9, reviewed and approved at `fc306ac7`. Duet merges it when it's green. Leave #632, #821, #920 and #1231 alone.
- **testerbox** runs the full Bench 10M, started by hand at 2026-12-28T03:17Z; it may take up to 23 h. No full run has finished before. GitHub's own schedule may queue a second one hours late: cancel that one.

## 2. The way to 1.0, in order
1. **#1851** merges.
2. **Bench 10M ends.** Read the Insights rows if one is over 40 ms.
3. **G-cr-qual-3, the 36 h crawl test** (§4). It may start with any main that holds #1846, #1848, #1850 and, best, #1851.
4. **CR-COMB:** the settings that passed become the defaults. After a PASS, `crawl_changes.py <commit> <candidate>` lists what changed on the crawl's path; write down why each can't change the rate, or order a fresh run.
5. **The comparison with bitmagnet's search:** `docs/operations/v1-testerbox/bitmagnet.md`. Both restores stay stopped but for it. bitmagnet's pin is v0.10.1 by digest. About 125 GiB free.
6. **The recovery run again** with 1.0's settings: `docs/operations/imports/pilots/recovery/README.md`. Its entry names what an earlier run left and what goes: `$S/src`, `$S/image-src`, the report folder and the leak test's folder; never the stack's folder. The settings have to be on: an image with them as defaults, or an edit.
7. **Just before the cut:** M8-DOC-3a-3 (the guide's chapter 3: long, random passwords).
8. **R-v1-cut,** then on the candidate:
   - M8-DOC-3b-5 (the guide's last part);
   - the companions' pins checked again, and gluetun's newer version only if it has been out for some days without a follow-up fix, its firewall still fits ours, and the leak test passes;
   - the 24-hour runs, a short run with one real worker (its memory against 256 MB), and a trial with a real Prowlarr that always asks for a login.
9. **The owner's part:** `docs/operations/release-day.md`. The owner pushes the tag and approves in the `release` environment; no session does either. For the tag they get one tested PowerShell script. The old runner has the one used for 0.6.1 and can write 1.0's.

`docs/build-plan.md` §0.9 says the same in short.

**Forecast told to the owner:** two to three more days to 1.0, no exact date; 105 to 125 torrents a minute with the new settings.

## 3. Sessions
The old runner's sessions finish and aren't refilled. New work starts in Duet's own.

| Old slot | Session | State | What it knows that new work needs |
|---|---|---|---|
| 3 | session_01MMjhnAAC7unWF5zsptM2Xj | idle | the qualification, comparison and recovery sheets; the update tests; 1.0.0's row there after the release |
| 5 | session_01MMjhnAUYRtDGSa1h77KTLN | idle | M8-DOC-3b-5: a script of 133 places is prepared; it also holds unpushed private work, so don't archive it before asking the old runner |
| 6 | session_01MMjhn9967votNowqnLYsCH | finishing #1851 | companions, their pins and gluetun's rules |
| 8 | session_01MMjhnCTTFYSPvMWKH7a8r5 | idle | memory of `serve`, the harness in `tools/memh`, M8-DOC-3a-3 |

**Their titles are from their first slices,** all merged long ago: slot 3 is "R-sec-cut", 5 "X-sec-SD-09 (held)", 6 "X-sec-S6-01-09", 8 "X-va-legal-summary". None has unfinished work under those names.

Slots 1, 2, 4 and 7 are free and their sessions archived. **Easiest for the two guide slices:** ask sessions 5 and 8 to finish them, since they're prepared, and count them in the six. Or start new ones from `runner/slices.yaml`.

**Next small pull request, built by slot 3 but not pushed at the hand-over** (it was asked on 2026-12-28 to push it to `slice/X-sheets-guard-ci`, without a pull request)**:** CI runs the guard test of the three run sheets when only a sheet changes (a line in `ci.yml`'s path filter), and the release candidate's sheet tries `docker start gluetun` before it stops. Slot 3 knows both.

## 4. testerbox
- **It can't be messaged.** Its session (session_01MMjhnAevWKp87DwSJpJN18) reads `inbox/testerbox.md` on this branch: put the newest entry on top, before the first `## `, with the real UTC time. It answers by message to the runner session. **Duet's first entry must tell it the new runner's session id.** Reading its last results with `list_events` works.
- **Limits:** every crawl needs a run entry (sheet, commit, preset, duration) and a passed leak test first; the owner needn't be asked (§2.133). A gap is a stop; runs are never stitched. The VPN login, keys, addresses, raw logs, databases and binaries never leave the machine or go in a report. Change nothing outside testerbox. The VPN connection stays up; if it drops while idle, restart gluetun at most three times, ten minutes apart. Never remove the VPN container, `wg0.conf` or the stack's folder.
- **Keep:** `data50m`, `/opt/lodestar-v061`, both bitmagnet restores (stopped), the report folders, `/opt/lodestar-recovery` with its `secrets`.
- **G-cr-qual-3's entry:** sheet `docs/operations/crawler-qual/README.md` at the pinned commit; `PRESET=balanced`; **`NOTICE=7`** (the Legal Notice is at version 7; older entries say 6); 36 h, about 38 h in all. The sheet's `fresh` line needs `/opt/lodestar-qual-report` and `/opt/lodestar-qual-src` gone, and `/opt/lodestar-qual-report` holds G-cr-qual-2's evidence: the entry must say where it goes (`mv` to `/opt/lodestar-qual-2-report`). The bench loop is paused for the run and comes back after it. The dry run with the new image is the changed script's first real try.
- **What to read in it:** `fetch_pending_peers`, new with #1850. The last run's memory rose slowly and smoothly, by 1.55 MiB an hour, while the fetch queue was full. The best explanation: keys with addresses still to try keep their places and collect more. The run shows whether that's so.

## 5. How the old runner merged
1. A fresh Opus reviewer who sees the code, not the runner's opinion; `/security-review` where security matters. Small changes and last differences the runner reads itself (§2.137).
2. `tools/runner/watchpr.sh "PR FULLSHA"` in the background; it also ends at the first red job, so read its output.
3. `S=<your scratchpad> bash tools/runner/mt.sh PR FULLSHA`: every job's own result, the unsafe-code guard and the size limits on the merged tree. It needs `~/.lodestar-runner` to hold the runner's session id, as `state.json` does. Paths in it assume the checkout is `/home/user/lodestar-v2`.
4. Merge with a merge commit and the full head: `gh api -X PUT repos/dvortsis/lodestar-v2/pulls/N/merge -f merge_method=merge -f sha=<head> -f "commit_title=Merge #N: <title>"`, written out in full: the hook refuses variables there.
5. `mainwatch.sh`, then give the owner the PowerShell line that deletes the branch. Name only branches that `git ls-remote` still shows; with one missing, Git deletes none.

**Every 3 hours:** state.json and the notes (the watchdog starts a new runner after 4 h without a commit here), `tools/blockers.py`, `tools/red_runs.py 4` with new causes into `notes/ci-lessons.md`, and the unsafe-code guard over main. **Scheduled tasks:** the old runner turns its own three-hourly one off when Duet takes over; Duet makes its own. The watchdog follows `runner_session` and stays.

## 6. Rules the owner set that bite most
- Speak to the owner in plain, non-technical words, and only when they need to know or do something. After each merge the delete command. No pull request waits for the owner's review.
- **Only the owner:** loosening a security or content-safety rule, accepting a security finding as a risk, the Legal Notice's words, the tag, approvals in the `release` environment, deleting branches.
- **Scale down** (§2.137): six is a ceiling. The account's weekly usage matters.
- A finding with held detail is public only as id, severity and surface (`docs/security/v1/README.md` §5). Never tie one to a release.
- Prowlarr's login is public only as "always asks for a login (owner, 2026-12-26)".
- New sessions start by model family, never a pinned version. No model ids in commits, PRs or code. UTC with `Z`. No run or job ids, addresses or host names.
- Never touch the owner's soak host, Windows host or Unraid box; no AWS tools. Never message a session of the Cloud Tester (X-test-vm).
- No session pushes tags or release lines, or re-runs a release.

## 7. What waits for the owner
- **Before the 1.0 cut: queue item 62.** X-sec-S5-08-09, which R-v1-cut depends on, needs it first (the private notes have the detail). Nothing else here blocks.
- Whether to archive the old Glancelot sessions of October and November, all but S2. Not without a yes.
- Some GitHub settings only they can change: one short list for one sitting, together with item 62 (queue items 64 and 71, and the private notes).
- Release approvals from 1.0 on: whether to drop the first of the four.
- Which Windows PC runs the 24-hour Windows test (queue item 75).
- Told, with no answer needed: the list in `notes/to-name-with-1.0.md`, which the 1.0 release message has to carry.

## 8. Records still to write (r67)
`notes/runner-pending-notes.md` from 2026-12-28T00:45Z on. Among them:
- this decision (§2.143): Duet is the runner, at most six sessions; `limits.phase_total` to 6 in `runner/slices.yaml`; the lines in `CLAUDE.md`, `runner/README.md` and `docs/handoff.md` that say Duet doesn't build or merge;
- the memory rulings of #1846, #1848 and #1850, and #1845's and #1851's places in the register;
- `search-bench --dir` on a used folder always ends with an error (small, after 1.0).

## 9. 1.1: the new design
Branch `runner/ui-new-design`: the plan with rulings 1 to 24, what the first look taught, and the kit. The first look is on `slice/UI-look`, not for merging. **Nothing of it merges before `release/v1.0` is cut** (§2.142). Slices UI-0 to UI-13 are in `runner/slices.yaml`. Since #1849 the kit is also a skill, `app-design-kit`, with the same files; UI-0 needn't copy it again.
