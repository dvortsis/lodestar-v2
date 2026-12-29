# Hand-over: the runner role goes back to Agent Runner (2026-12-29)

**The owner's decision** (Ben, in Claude Duet): "Pass back control to agent runner. When slices finish, give the slots to agent runner for control." (2026-12-29T15:09:04Z) and "Once all slots are migrated, pause duet" (15:09:23Z).

- **Claude Duet (session_01MMjhnB1NabG7qqzGfcLyRM) stays the runner until Agent Runner answers "taken back at <time>".** It merges and starts nothing new from now on. After that message it removes its merge marker, and Agent Runner writes `runner_session` in `state.json`.
- This file replaces `HANDOVER-DUET.md` as the current one. That one is right for how things work (testerbox, sessions, merging), and its §1, §2 and §4 are out of date.
- **Private notes:** they exist, in Duet's conversation only, and nothing in them changed since 2026-12-28. Agent Runner has the originals. This file says nothing about them.

## 1. Where things stand
- **main is `94fde477`.** Last merge: #1867, 2026-12-29T12:02Z. No merge or push is half done.
- **Merged by Duet:** #1851 to #1865 and #1867. #1866 (X-search-plain-scan) was closed without a merge; r69 says why.
- **Leave alone:** #632, #821, #920, #1231.

## 2. Slices in flight
| Slot | Slice | Branch and head | State | Left |
|---|---|---|---|---|
| 1 | G-cr-qual | none | the 36 h run, §3 | Agent Runner has it from the take-back |
| 2 | CR-COMB | `slice/CR-COMB`, `83130a526`, pushed, no pull request | reviewed at `a6e92d091`: one finding (the uTP setting on the command line), fixed since; the rest ready once the evidence is in | after a PASS: merge main, fill the lines marked `TO FILL AFTER THE PASS` in its decisions file and in `reports/cr-comb-pr-draft.md` here, open it, a short fresh review of what changed since `a6e92d091`, CI |
| 3 | X-win-soak-limits | #1869, `fc722a9e6` | reviewed: FIX, one small item (the build's own slot gauge needs the preset's number as a ceiling) | Duet fixes it and sends `ready` |
| 4 | X-cut-ready | #1868, `b8cf2ab71`, green | reviewed at `51446eb9c`: FIX; all findings and the runner's rulings are in since | a fresh look at the last push |
| 5 | M8-DOC-3b-5 | session_01MMjhnAUYRtDGSa1h77KTLN, idle | comes at the candidate | it holds unpushed private work: don't archive it |
| 6 | X-v07-gates | #1870, `3be86504c` | tests and records only; no fault found; CI running, no review yet | a fresh review, CI |

**Records r69:** `runner/records-r69`, `f1ce8d735`, pushed, no pull request. It has the search and comparison slices of 2026-12-29 and three dependency lines. Still to add: G-cr-qual-4's result, the search-only benchmark, the owner's answers below, X-search-headroom's figure for one common word, `docs/build-plan.md` §0.0 and §0.9. It holds no owner answer that isn't on main: "Own memory only" (2026-12-29T03:54:13Z, to "Should your 1 GB memory limit count only Lodestar's own memory?") is `docs/owner-decisions.md` §2.146.

## 3. testerbox
- **G-cr-qual-4 runs** on `69618c90`, preset `balanced`, `NOTICE=7`, 36 h. Crawling since 2026-12-29T05:17Z; hour 1 was 146.87 a minute. It should end at about 2026-12-30T18:20Z. **Nobody ends or changes it.**
- **testerbox reports to the runner named in its inbox,** now Duet's session. The next reports: 12 h in (about 17:17Z today), the end of hour 24 (about 06:20Z on 2026-12-30), the end. Agent Runner's first inbox entry should name its own session. Duet passes on whatever still reaches it.
- **After the run, in this order:**
  1. **PASS:** CR-COMB, as above. Changes on main since `69618c90` are on the query side or in tests only; the reason for each file is in CR-COMB's decisions file.
  2. **The search part of the 10M benchmark alone** (`bench-10m.yml`, `search_only`, about 40 min) on main. X-search-headroom should bring word and filter to about 22 ms, OR'd swarm to 13, phrase to 20, the cold broad file clause to 118. The row to watch: one common word without a lease, 22 to 29 of 30. The committed digest line is the new one, so the library check passes.
  3. **The bitmagnet comparison's steps 1 to 4** (a rehearsal, about a day): `docs/operations/v1-testerbox/bitmagnet.md`, `TOOLS` at `94fde477` or later, `BESIDE` is `gluetun`. No GitHub job may be queued before its `on hold` line, because the crawl test's `back.sh` takes the bench pause away.
  4. **The candidate's crawl run, its dry run only,** with an image of main after CR-COMB.
  5. **The recovery run again** with 1.0's settings (`HANDOVER-DUET.md` §2, item 6).

## 4. Waiting on the owner
Asked and not answered:
1. **Item 62:** the lodestar-operator app gets **Actions: Read-only**, and he accepts it (asked 2026-12-28T22:41Z; due before the candidate). Then one small pull request: `infra/operator/ghapp.py` `PERMISSIONS` gains `"actions": "read"`, with the plan line and tests. It merges after his step, never before.
2. **75 ms for cold swarm sorts:** told as the runner's reading of his 50 ms; he hasn't objected or confirmed. The second run had 48 ms.

Not asked yet:
1. **Which memory figure gates the bitmagnet comparison:** `MEMORY_GATE` in `cmp.py` is `pss`, which counts Lodestar's mapped index but not PostgreSQL's page cache. The other is own plus shared memory, as §2.146 counts it. Ask before the rehearsal shows figures.
2. **§2.113 item 47** gave the candidate's install on Unraid to a session; #1868 makes it his own part. To be flagged to him (§2.19), with whether a test crawl from his own installs needs the VPN (§2.85).
3. **Low and Aggressive** get the new switches unmeasured: flag it with CR-COMB (§2.19).
4. **One GitHub sitting:** items 64, 71 (only after that check has run green once), a ruleset for `v*` tags, 79. Then 75 (which Windows PC), 78, and 77 at the cut.

**Told to him:** the candidate can't come before 2027-01-02, and he only hears when something needs him.

## 5. Between now and the cut
- G-cr-qual, then CR-COMB.
- Seven green real-backend nights: 27, 28 and 29 December are green; the seventh is 2027-01-02, at about 11Z.
- The benchmark's misses measured again (§3, 2), item 62 and its pull request, M8-DOC-3a-3's leftovers if any.
- After the cut: `docs/operations/v1-gates.md` in #1868, 1½ to 2 days from the first candidate, one in reserve.

## 6. Follow-ups nobody has started
- The cold walk needs a testerbox sheet, and `linux/collect.py`'s plain mode still has 32 lookups in it.
- The user guide's memory row: what to do if Lodestar's own memory keeps growing.
- After #1868 and #1869: remove "Wait for the runner's word" from the Windows sheet and question 1 from `v1-gates.md`.
- `bench/search/baseline-200k.txt`'s regex rows, after 8 green runs on main. `ci_changes.py` doesn't pick the soak tools when only `crates/dht`'s slots change. `watch.py` stays "unsure" after an unread exit. The index size on the live 46.8-million library may pass 560 B a torrent: measure it, then ask the owner.

## 7. Scheduled tasks
Duet made none that act as the runner. The watchdog trig_0172BngAUoA4NRaRWBYiRWVf is Agent Runner's; it needs a push here at least every 4 h.
