# Runner records r49

The build runner's records from 2026-12-07 to 2026-12-09, after r48 (#1367). The calls below are the runner's, under `docs/owner-decisions.md` §2.19 and §2.26. The owner's own decision moves building to the Duet builder; `docs/owner-decisions.md` §2.106 records it, and it changes who §2.102 names for building.

## Building moves to the Duet builder (the owner, 2026-12-08T17:00:39Z)
- **The owner's decision:** "Take over as builder. Manage 4 build slices." The Duet builder now:
  - lifts the 2026-12-06 pause for slots 1 to 4 (slots 5 and 6 stay paused);
  - launches, reviews and merges slice PRs by `runner/README.md`;
  - writes runner-state's `pause` and `slots` and its own `DUET-SLOTS.md`.
- **The runner stood down from building at 2026-12-08T18:40Z.** It launches no slice, fills no slot and merges no slice PR.
  - Its heartbeat now keeps only its own state fields, the blocker sweep (findings on `main` go to the builder), the unsafe-code guard on `main` and round 1.
  - The 2026-12-11T00:15Z resume check (r48, answer b) is switched off: the owner's decision replaces it.
- **The runner keeps:**
  - round 1 on lodestar-host and the crawler run path;
  - the test VM's inbox and the owner desk;
  - custody of held security detail, sent by message only to a session the builder names.
- **Stale ownership locks cleared:** S8-25 (#1125), S8-27 (#1131) and UP-2 (#1106) had all merged. The size file (`web/.size-limit.mjs`) has no holder.
- **Kept for the builder:**
  - the schema reservation (V20 for X-filter02-fix);
  - the landing lane;
  - the 06:00Z–15:00Z rule for CPU load tests (§2.89);
  - the merge gates.

## Merged after r48
- **#1364 X-filter12-fix-b.** The last in-flight slice of the pause. `CORE_VERSION` 7 is on `main`.
- **#1368, main's RustSec job (B-23).**
  - Every `Cargo.toml` and `fuzz/Cargo.lock` now set the advisories filter, because a dev-dependency that becomes a normal one leaves `Cargo.lock` unchanged but changes `fuzz/Cargo.lock`.
  - This supersedes the "When it runs" line in `2026-11-13-X-ci-advisories.md` and the CI line in `2026-11-22-X-fuzz-advisories.md`. `2026-12-07-runner-main-nightly.md` records the detail.
- **#1369, main's nightly reds (B-24, B-25):**
  - serde_json raised to 1.0.157 for two new advisories;
  - a plugin-state test that waits for a write instead of counting one during the commits;
  - the fixture Search baseline regenerated and checked against #1350's and #1356's intended change.
- **B-26 (the filter budget's "no attempt of 3 could decide"):** one re-run passed. If it recurs, it becomes a test-design slice.

## Main's health since the handover
- **B-27:** test (macos, lib) failed `lodestar-log` `a_credential_name_in_code_reads_as_before` on #1372's merge. This is a property test's generator gap in the log redaction tests, not a product regression: a generated word was itself a credential name, so the line held two. The scrubber hid the second one, which is the safe direction. The fix goes to the builder: keep credential names and parts out of the generated words, and pin the seed.
- **B-28:** serde, serde_core and serde_derive 1.0.229 were yanked upstream after they were locked. #1379 pinned 1.0.230, and `main` was green again at 76a81a54.

## Round 1 (queue item 63)
- **r1-a1/day1-repeat1 is invalid, class 1 (CR-SPEC-R1 §8):**
  - At 2026-12-07T16:11:42Z all three tunnels dropped together for 38 s. The owner confirmed their home network was reset then.
  - From 16:47:22Z, A's server stopped answering key registration (`restore_failed`).
  - The day ran to its end (archive at 21:16:08Z; every arm's window complete) and closed on 2026-12-08:
    - B's and C's after-tests passed. A's failed, so A stayed blocked until a retest.
    - Schedules were restored at 17:19:13Z.
- **r1-a1/day1-repeat2 is the round's last allowed repeat** (two repeated days).
  - The host's tools moved to ff29a942, which adds #1366's server-name lookup. The round's own tools are byte-identical to what repeat 1 ran: collect.py, host_samples.py, analyze_cr.py and round1-coordinator.py.
  - The other `infra/fleet` changes since repeat 1 are in the cloud fleet's control plane (#1362, f6bea1f55), which round 1 never runs.
- **The runner's server calls:**
  - **A moves to a new PIA server, which becomes exit Y for the round.** A's server failed every lookup on two days, so PIA has most likely retired it.
    - The coordinator allows a server change before a day's start, and the archive keeps both exit checks (the runner's ruling, 2026-11-27).
    - On day 2, the arm the layout's day-2 column gives Y uses the new server.
  - **B is the candidate.** It gets three more checks about 5 min apart before it may move to a new server (exit X) the same way.
  - C's check passed.
- **The day starts only after the owner confirms** that nothing scheduled will reset the home network in the next 26 h.

## New slices (from the builder's follow-ups)
| Slice | From | Note |
|---|---|---|
| X-sampler-streak-collect-allowlist | #1376 | collect.py keeps the sampler's two new gauges and its streak-event counter. After round 1 (CR-R1): collect.py's hash is in the round's record |
| X-capacity-collect-allowlist | #1372 | collect.py keeps the capacity rejections by source. After round 1, for the same reason |
| X-capacity-source-by-pool-reason | #1372 | On the shipped defaults every refusal is `source="final"`; carry the pool's own reason |
| X-bt-count-heal | #1373 | The BitTorrent caps heal as usenet's does; the recount cost at the 2M cap is a §2.26 call |
| X-pia-region-id-check | #1370's review | A malformed region shape drops every region (fails closed). Test VM's login only; clear of any held slice, since X-sec-S5-08-09 merged as #1362. Built as #1386 |
| X-rowactions-cards-arrowdown | #1377 | The loaded menu's ArrowDown in Cards |
| X-alert-noun-rest | #1381 | API errors, OpenAPI text, the alert routing setting and code comments |
| X-regex-percolate-scope | #1382 | A run's first search and a promoted row's first due take the unsealed path, so they don't narrow by the range yet (r17) |
| X-shell-nav-cls-b | #1384 | The retry of X-shell-nav-cls under a fresh id, so the dashboard doesn't show it done |

## Refinements for the owner's flag list (§2.19), from the builder
- #1373: the usenet heal's bounded window.
- #1374: its Serve check.
- #1375 and #1377: size raises under §2.26.
- #1378: reverted by #1384, because its spec flaked. X-shell-nav-cls is back in the queue and needs a machine with Chromium (`docs/decisions/2026-12-09-X-shell-nav-cls-revert.md`).
- #1382: a search with no results widens its regex lease within its own 2 s budget, so recovery counts verify nothing new (option a).
