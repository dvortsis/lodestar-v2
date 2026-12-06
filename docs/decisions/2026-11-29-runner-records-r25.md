# runner-records-r25 decisions (#1196)

This file records the owner's split of the build slots with Claude Duet (owner-decisions §2.94), the slice entries and plan changes since r24 (#1188), the runner's first 6-hourly review after the six-slot yes, and the runner's calls since r24. The rulings are the runner's, under §2.19 and §2.26, except where they apply an owner answer. A ruling that only grants owns or records a slice isn't flagged. The owner can veto any flagged call.

## The owner's answers

- **§2.94, Claude Duet takes four of the six slots** (2026-11-28T21:44:54Z and 21:46:45Z). As each of the runner's slices merges, its slot goes to Duet until the runner runs 2 and Duet 4.
  - **Handed over so far:** slot 5, M8-REL-2 (2026-11-28T22:02:51Z, freed by X-ci-test-shard, #1189), and slot 3, X-flake-adult-visibility (2026-11-28T22:27:00Z, freed by X-row-rail, #1187).
  - **Next:** slot 1 when X-flake-trio (#1195) merges, then slot 4 when X-help (#1192) merges. Duet's queue starts with X-ci-fuzz-pack and X-flake-pool-pause.
  - **The runner keeps:** slot 6, X-wk12-rail-full, then the held filter fixes, then WK-13; slot 2, X-vpn-bind-win, then the core M8-SEC slices (see the review below).
  - **Where it's kept:** `runner-state` has the slots (`owner: duet`), the briefs, and `DUET-SLOTS.md`, which holds the queue, the ready signal and the rules Duet follows.
- **Not yet answered:** whether the rehearsal image's revision label is right (queue item 49). The runner had recorded it in `runner-state` as confirmed by the owner. That was wrong: no owner message confirmed it. The record now says it's unconfirmed.

## New slice entries

**To build:**

- **Duet's queue:**
  - X-ci-fuzz-pack (Sonnet, CI): the fix for the CI queue. It doesn't own `runner_guard.py` or its test (flag 11).
  - X-flake-pool-pause (Opus): the sources pool's pause race that turned `main` red at 2026-11-28T19:11Z.
  - X-flake-adult-visibility (Opus, now in slot 3).
  - X-shell-home-help-link and X-field-note-describedby (Sonnet).
  - X-flake-timing-1184 (Sonnet): #1184's two test-timing follow-ups.
  - X-glossary-drift, D-search-rescue-guide and D-alerts-guide (Sonnet, docs).
- **The runner's:** X-wk12-rail-full (Opus, slot 6): the full store rail WK-12 started. WK-13 now waits for it.
- **1.0 work:** X-vpn-companions (Opus): see flag 6.
- **Fill work:**
  - X-ci-shard-followups: #1189's nits. It comes after X-ci-fuzz-pack, since both edit `ci.yml`.
  - X-torrent-fixture-baseline: the nightly fixture screen of the torrent page is stale on `main`.
  - X-help-terms, X-help-estimate-note and X-help-preauth: X-help's follow-ups.
- Each has a placement rule.

**Changed entries:**

- **X-flake-trio:** `owns` names `crates/pipeline/src/core_rejudge/tests/stored.rs`, where the moved tests live, instead of `crates/pipeline/tests/core_rejudge.rs`.
- **WK-13:** adds X-wk12-rail-full.
- **R-v1-cut:** adds X-vpn-companions.
- **M8-REL-2:** `owns` adds `bench/tests/relevance_real.rs` (step 0).
- **X-vpn-bind-win:** `owns` adds `crates/lodestar/src/config.rs`, for the Windows refusal only, and `Cargo.lock`, for the direct `windows-sys` edge. Its note records step 0 (flag 7).

**Not entered:** X-operator-cap-60 (#920). The operator is stood down, and that PR is left as it is.

## Doc fixes carried from reviews

- `docs/decisions/2026-11-28-X-row-rail.md` and `-X-vpn-bind-ui.md` gain their PR numbers (#1187, #1191).
- `docs/decisions/2026-11-28-M8-PERF-3.md` already has #1186.

## The 6-hourly review, 2026-11-29T00:20Z (runner-state `reviews/throughput.log`)

- **Merges:** 42 in the last 24 h. Open to merge: median 1.3 h, 90th percentile 3.0 h.
- **The CI queue:** the 90th percentile of a job's wait rose to about 48–53 min, from about 0.2 min.
  - **The cause:** the fuzz matrix. A PR that touches the store or the filter starts 35 to 58 one-target jobs. Each spends about 3 min on set-up for 1 min of fuzzing, and `ci-ok` waits for all of them.
  - **The fix:** X-ci-fuzz-pack packs them into at most 6 jobs, with the same 60 s per target. It is first in Duet's queue.
- **`main` was red at 2026-11-28T19:11Z** for two reasons:
  - the macOS `vpn_hold` tests, already fixed by #1185;
  - the sources pool's pause test (X-flake-pool-pause). The pool's biased select polls replies before it reads commands, so cancelled lookups can be sent again before the pause lands.
- **The plan:** 60 nodes to G-v1. The longest chain is nine steps: X-filter03-fix → X-apifeat01-fix → X-filter13-fix → X-filter14-fix → X-filter12-fix → X-filter02-fix → R-v1-cut → G-v1-ci → G-v1.
  - X-filter03-fix is ready: its owner choice is met, and X-filter15-fix is merged.
  - It takes the runner's next free slot, ahead of WK-13 and the M8-SEC work, once X-wk12-rail-full, X-flake-adult-visibility and X-flake-trio have merged: its component-level owns overlap all three (docs/security/v1/README.md §5). X-vpn-bind-win isn't a 1.0 cut gate (§2.93).
- **Estimates** (`notes.now`):
  - v0.6 crawler gate: 2026-12-05;
  - 1.0 cut: 2026-12-05, or 2026-12-06 in the slow case;
  - 1.0 tag: 2026-12-08 in both cases.

## Runner refinements since r24 (§2.19): flags for the owner

1. **WK-12 (#1190): purging a worker deletes the owner imports it upgraded.**
   - A remote worker's result can upgrade a row the owner imported. That row then carries the worker's attribution, so a purge by worker removes it too.
   - The runner's call: that's the safe side, since the row's content came from the worker. WK-13's purge preview must say so, in plain words, before the purge runs.
   - **Also for WK-13:** the purge of unattributed remote rows runs on its own connection. Its first step is a full scan, which the preview skips.
   - **The rail, ruling (b):** #1190 refuses a remote row without its worker in `promote_from`, and in `write` when `prepared_by` isn't empty. Both refusals happen before anything is written. X-wk12-rail-full refuses it on every path.
2. **X-help (#1192, ruling B): no Help link in the Search header.**
   - It would cost 271 B of first-load JS. The overflow menu and the command palette already reach Help.
   - The Search route's table entry grows by its measured 45 B. Every other route gets its measured size plus at most 64 B. The step-0 ceiling was 96 B gzipped per route for the Help link.
   - CSS reuses existing utilities first.
   - A popover explains only what ≈ means. X-help-terms decides whether other terms earn one.
   - After merging `main`: the Alert route measures 35,623 B (limit 35.63 KB), and `/t` 15,837 B (limit 15.84 KB).
3. **X-row-rail (#1187): two of the runner's rulings were withdrawn.** Both were caught by the slice's own self-review.
   - **"Keep the v2 and Hybrid badges on the Comfortable row":** §10.4 puts v2, hybrid, backfill, leechers and trackers off that row.
   - **Ruling C, Discover's backfill marker through a prop:** no spec line asks for it, so the marker and the prop were dropped.
   - The limits it merged with are in its decisions file: measured, plus at most 64 B (§2.26).
4. **X-vpn-bind-ui (#1191):**
   - **Size limits:** its Search results grant (44,480 B) is superseded by X-row-rail's 44,672 B, which its build fits under. Insights Overview goes from 49.11 to 49.25 KB (measured 49,244 B).
   - **A saved interface that isn't a string** fails closed. It reads as an interface named "/", which never matches.
   - **The field's note** is read through the help text's `aria-describedby`. The same gap on older fields is X-field-note-describedby.
   - **The restart line** was left out, because it was 53 B over the grant. "Applies after restart" already says it.
5. **X-flake-trio (#1195): the scrub speed test.**
   - The review found the equal-work ratio, (1+16q)/(1+q) > 2.5, caught a quadratic share q only above 0.111. The test it replaced caught q above 0.031.
   - **Ruled:** 64 repetitions at 32 KiB, which catches q above 0.024. The 2.5× bound stays, and a sparse mutation (every 32nd byte) is added.
   - **Step 0:**
     - the dht proof test pins its spill keys through a `cfg(test)` helper, because a false positive of 1 in 4,096 per spilling run occurs only in the build without test seams;
     - the rejudge stall tests move into the module's own tests, with a clock that never fires.
6. **X-vpn-companions gates the 1.0 cut.**
   - Owner §1.7.2 says companion traffic follows the VPN settings. Nothing in `crates/companions` reads the crawl interface: on Docker and Unraid, a generated service stays on the VPN only if it joins gluetun's network.
   - The runner puts the fix on the 1.0 path (R-v1-cut), with its design at step 0, because 1.0 ships the VPN binding (D8).
   - X-vpn-bind-ui's help doesn't claim that companions are covered.
7. **X-vpn-bind-win, step 0:**
   - **The `unsafe` block is approved as written.** It uses `windows-sys` =0.61.2, already locked through socket2. `IP_UNICAST_IF` is set in network byte order and `IPV6_UNICAST_IF` in host order, with a SAFETY comment. It runs in the Windows pin after the down, family and address checks.
   - **A refused pin (`UnicastIf`):** a missing or zero index, or v4 and v6 indexes that differ.
   - **The read-back test** reads the options with getsockopt. That's a second `unsafe` block, which §2.90 doesn't cover, so it goes to the owner (queue item 48; the runner recommends `#[cfg(all(windows, test))]`). The slice builds without it.
8. **X-flake-adult-visibility, step 0:**
   - **The budget** becomes a router Extension, `HiddenCountBudget(pub Duration)`. It defaults to `HIDDEN_COUNT_BUDGET` (20 ms), and the route reads it as an `Option`.
   - **The test fixture** sets 10 s, and a test checks the default.
   - **Production doesn't change,** and no assertion is loosened. No follow-up is opened for other budgets.
9. **X-ci-test-shard (#1189):**
   - **The evidence the runner required:**
     - Linux test counts before and after;
     - Windows totals, checked per binary against `main`;
     - a mechanical check that every target is in exactly one shard.
   - **The Windows shard step runs under pwsh,** because Git bash's default owner broke the ACL tests. A test pins it.
   - **The branch `wip/X-ci-test-shard`:** the session's own delete of it was refused. The runner declined to delete it for the session, since a refused action isn't routed through another session. It's queue item 51.
10. **The owner-review list in `bench-runner.md` and `runner-guard.yml` is out of date** now that the test matrix is literal. The runner proposes a shorter list (queue item 50), and changes neither file until the owner answers. Until then, X-ci-fuzz-pack and X-ci-shard-followups wait for the owner's own review before merge, as that list says.
11. **The fuzz jobs packed into six (X-ci-fuzz-pack).**
    - Each target keeps its 60 s, but the jobs share one build each, and a job's targets run one after another. A slow target delays the others in its job, not the PR's other jobs.
    - The slice is Sonnet (CI workflows, CLAUDE.md). `runner_guard.py` and its test, the security guard for the self-hosted runner, stay out of its owns. If they need the new job name, the runner or an Opus slice makes that edit.
    - It shares `ci.yml` with M8-REL-2's one relevance step. Whichever lands second merges `main`.

## Also in the owner queue

- **Item 52, the 10M benchmark runner:** the runner asks for it to be set up before the cut, so G-v1-10m doesn't wait for registration after it. The steps are `docs/operations/bench-runner.md` 1 to 4. The fork-run rule and the ruleset patterns come from M8-PERF-3 (r24, flag 6).
