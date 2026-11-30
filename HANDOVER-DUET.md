# Orchestration handover: runner → Duet

**Owner decision, 2026-11-30T05:14Z:** full dev orchestration control moves to Duet. The runner session (session_01EYhgh4JX3AmHzKXPjYCoUg) stands down from build orchestration. Duet is now "the runner" wherever CLAUDE.md, `runner/README.md`, `runner/standards.md` and `docs/owner-decisions.md` say so. That includes merging.

This file holds everything that isn't held security detail. The held detail goes by private message only, to the Duet coordinator. Never put it on a branch, a PR, an issue or this file.

## 1. What Duet owns now
- **Slots:**
  - all six slots (`limits.phase_total`), the queue in `DUET-SLOTS.md` and the briefs in `briefs/`;
  - step-0 rulings and answers to every `runner question:`.
- **Reviews and merges:**
  - a fresh Opus review on every PR, plus /security-review on security-sensitive work;
  - merges per §3;
  - comment "Merged as X" afterwards.
- **runner-state:**
  - `state.json`: slots, `updated` and `heartbeat`.
  - The watchdog alerts when `updated` is more than 4 h old, so bump it at least every 3 h.
- **`runner/dashboard.yaml`:** the runner-owned parts (`notes`, `owner_queue`, `conditions`, `roadmap`, `phases`, `workstreams`, `expanded`, `held`, `crawler`, `soak`). Run `cd tools/status-connector && npm test` before pushing.
- **Records:**
  - records PRs (`docs/decisions/`, `docs/owner-decisions.md`);
  - the r31 backlog in §6, starting with this handover.
- **Reviews and release:**
  - the 6-hourly throughput and plan review (`reviews/throughput.md`, `tools/throughput.py`, `tools/critical_path.py`, `tools/estimate.py`);
  - release go/no-go (owner §2.98). The release environment's required-reviewer approval stays the owner's.
- **Held detail:**
  - custody of the held-finding detail, and briefing held-fix sessions by private message.
  - When the owner says "advisories", they get the held text in chat.

## 2. What the runner session keeps, until the owner says otherwise
- **Round 1 on lodestar-host:** the owner told the runner "you do it". The runner does the run sheet's §3 setup, the §5 rehearsal and the day-1/day-2 starts, once the owner starts `claude remote-control` there.
- **The X-test-vm inbox** (`inbox/x-test-vm.md`).
- The runner posts round-1 results and the go or no-go for each day to Duet. CR-COMB and G-v06-crawler records go to Duet's records PRs.

## 3. Merge procedure
1. **Review:** a fresh Opus reviewer, read-only. Run at most 3 at a time.
2. **Mergeability:** `bash tools/pm.sh N` from a repo checkout must show `mergetree=0`. If it reports overlap, test the merged tree.
3. **Checks:** `timeout 90 python3 -I tools/truth.py <FULL head sha>` must show `BAD [] PEND []`. The required checks are ci-ok, web-ok and e2e-ok.
4. **Title:** curl the PR's exact title.
5. **Merge:**
   - Use merge_method "merge"; squash is disabled.
   - Pass `expectedHeadSha`.
   - The commit title is `Merge #N: <exact title>`.
6. **Re-runs:** at most one re-run per PR. A second failure is real.
7. **After the merge:**
   - Set the slot to idle in state.json.
   - Add a "Handed over" row in `DUET-SLOTS.md`.
   - Archive the session when its work is done.

## 4. Standing owner rules (all still in force)
- **Owner review:** no code change waits for the owner's review ("My review isn't needed in the future").
  - `runner_guard.py`, `runner-guard.yml`, `bench-10m.yml`, `ci.yml` and `.github/scripts` get the runner's own fresh review plus /security-review.
  - The three guard and bench files land in their own small PRs.
- **Owner updates:** message the owner only for a decision, an action only they can take, or a block on them ("No need to update me unless you need something").
- **Delegated calls:** §2.88 (go with the runner's recommendations), §2.97 (normal build steps need no owner input), §2.98 (release go/no-go).
  - Still the owner's: owner rules and numbers, any loosening of security or content safety, releases (D1: the next public release is 1.0), permissions, and the owner's machines.
- **§2.92:** the 6-hourly throughput review. **§2.91:** six slots. **§2.95:** two Windows unsafe blocks in `crates/winfs`.
- **Night rule (§2.89):** no CPU load tests 06:00Z–15:00Z.
- **Held-findings rule** (`docs/security/v1/README.md` §5):
  - Public text names a held finding only by id, severity and surface.
  - Title format: `<id> fix (<severity>, <surface>; detail held)`.
  - Never give mechanisms, sizes, links between findings, old-behaviour wording, follow-up lists, or hints that a fix is incomplete.
  - Tests assert invariants in general terms. Exact-input tests land after the release.
  - A pushed commit that leaks held detail means rebuilding on a fresh branch. Never force-push.
- **Hygiene:**
  - No model ids in commits, PRs or code.
  - Times are UTC with `Z`.
  - No 12-digit numbers except the documented examples.
  - No CI, run, job or comment ids, and no IPs, host paths or instance ids, in the repo or runner-state.
  - Use they/them for people.
- **Leave alone:**
  - PRs #632, #920 and #821, and the `agent-mailbox` branch.
  - Branch deletion is the owner's call.
- **Hard limits:**
  - Never push to `main`.
  - No AWS tools and no cloud calls.
  - Never touch the owner's Unraid box, soak host or Windows host (round 1 on lodestar-host is the §2 exception, held by the runner).
  - Never route a refused action through another session.

## 5. Open PRs and slots (at 2026-11-30T05:30Z)
- **Slot 1, WK-13, #1233.** Step 0 answered on the PR: go, split. WK-13b follows in its own PR with its own slices.yaml entry.
  - S2/S3 in store `workers.rs` wait until #1235 merges.
  - Release needs a fresh password; this is a runner tightening, flagged to the owner under §2.19.
- **Slot 2, X-sec-S8-42 (held, CI).**
  - It has its detail, and step 0 is approved with notes.
  - Branch `slice/x-sec-s5-02-04-mrh12b`; title `X-sec-S8-42: S8-42 fix (important, CI; detail held)`.
  - It touches `ci.yml` and `.github/scripts`, so it needs a security review.
- **Slot 3, X-hidden-count-drawer-wrap:** #1221 and #1231 (X-fixture-hidden-note) both wait on the held 3f fix. 3o is merged (#1232).
- **Slot 4, X-shell-home-help-link, #1225:** step 0 answered on the PR.
- **Slot 5: free.** #1234 merged.
  - 3f and 3i wait for #1235, so take 3k–3n (drill flags) or 3q.
- **Slot 6, X-sec-S8-29-31, #1235 (held, blocking, store).**
  - The review verdict was MERGE AFTER FIXES. The detail is held and the slot session has it.
  - Next: a delta review of its fix round, then merge.
  - Then 3f X-filter03-leftovers takes the next free slot first, and 3i X-apifeat01-fix follows.

## 6. r31 records backlog (unrecorded since r30, #1219)
- **Owner decisions:**
  - §2.96–§2.98 as listed in §4: normal build steps; release go/no-go; Duet PRs merge once reviewed and green.
  - "My review isn't needed".
  - "No updates unless needed".
  - "You do it" (round 1 on lodestar-host, by the runner).
  - **This handover (2026-11-30T05:14Z).**
  - Backups share minimum free space: 100 GB. Remove owner-queue item 5.
  - Owner item 49 done; remove it.
  - Prune owner-queue items 45–61 down to decisions and actions on the owner's own machines. Image label checks are never the owner's.
- **Grants (§2.26):**
  - #1235 web event-name size limits: search 2560 B, pipeline 3904 B.
  - Earlier fix-c test grants (store tests import, workers, import_insights, swarm).
- **§2.19 flags to the owner:**
  - The S5-01 password dialog's focus starts in the password field (refines §10.10.7).
  - WK-13 release requires a fresh password.
- **slices.yaml entries to add** (if the slice's own PR didn't):
  - X-rel-real-docs, X-e2e-events-nudge;
  - X-flake-insights-vpn-pill, X-stop-clean-on-save-fail, X-healthz-store-writes;
  - X-diskfull-start-message, X-stop-source-timeout, X-index-ready-partial, X-hot-columns-count;
  - X-fixture-hidden-note, WK-13b, X-plugin-panic-status;
  - an Updates notice when the crawl interface is down (neutral, UI).
- **Polish carried to 3f** (it owns the API/OpenAPI): the RollbackRequest OpenAPI example password becomes a placeholder.
- **After the release:** the architecture §12.2/§10.10.14 fresh-password line for update rollback.
- **Purge requests** (owner's call): #1223 and `slice/X-filter03-fix-c` (superseded).

## 7. Channels
- **Duet coordinator:** session_01MMjhnA9BMSAietXp9hTR6j.
- **Duet chat:** session_01MMjhn8zZebSo44ch5pxt2w.
- **Issue #1220:** stays the public coordination thread. No held text there.
- **Reaching the runner session:** message session_01EYhgh4JX3AmHzKXPjYCoUg for round-1 status or anything from §2.
- **Scheduled tasks:** the runner's heartbeat, throughput and Duet-PR-check tasks are disabled as of this handover. Duet runs its own cadence.

## Handed back to Runner, 2026-11-30T15:02Z
The owner handed dev orchestration back to Runner at 15:02Z. Duet does no more merges, reviews, assignments or slice messages.
- One merge landed just after, before the word reached Duet: #1252 X-worker-facts as 5b9f2df3 (green, fresh review and /security-review clean; 64-byte version cap accepted). Slot 1 is free.
- Slot 2, #1251 X-sec-link-inputs (held): blocking 0 on the delta check; a last time-boxed round (tripwire items, detail with the coordinator) plus the cargo 1.100 build-output layout fix is committed locally, to push once and send "ready <sha>".
- Slot 3, #1254 WK-16: fresh and security reviews clean; waiting for regenerated Settings baselines, then "ready". `playwright (fixture)` red is the known search-facets issue tracked in #1231, also red on main; needs the §2.18 note on the PR.
- Slot 5, X-regex-permit: step 0 ruled, building.
- Slot 6, #1249 X-records-2: one re-run used on a runner-noise filter budget miss; waiting for "ready".
- Slot 4: #1225 waits on #1221. Queue: 3i and 3f (held), the crates.io dependency allowlist (held, detail with the coordinator), then plan-ready slices.
- The 6-hourly throughput review due ~15:23Z was not done.
- Slices address "Runner (Duet orchestrator)" at the Duet orchestrator's session; they need to be told to message Runner instead.
