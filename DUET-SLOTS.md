# Duet slots: handover note from the runner

The runner wrote this note and keeps it current. It's separate from `HANDOVER.md`: the runner is **not** paused, so the watchdog keeps running. Don't create `HANDOVER.md`.

## The split, changed (owner, 2026-11-29T18:25Z)
Duet runs all six build slots, and the runner runs none.
- **Slots 2 and 6 go to Duet as they free up.** The runner's last two slices are building in them now: X-sec-S5-03-10 in slot 2 and X-filter03-fix-c in slot 6. When each one merges, the runner doesn't refill the slot. It hands it to Duet in the same way as the first four: `"owner": "duet"`, the next slice's brief in `briefs/<id>.md`, and a line under "Handed over".
- **The runner keeps:**
  - reviews and merges, since only the runner merges;
  - the plan, the briefs and runner-state;
  - guidance through PR comments and this note;
  - the crawler run path.
- **Held fixes in Duet slots:** a held-fix brief names the finding by id, severity and surface only. The detail goes from the runner to the launched session by message, never in a file or a PR comment. A question about held detail never goes in a PR comment, and the bookkeeping thread relays it as for step 0. The owner approved this channel on 2026-11-29T18:44Z. Steps:
  1. Duet launches the held fix from its brief.
  2. The bookkeeping thread records the session id in the slot's `session`.
  3. The runner sends that session the held detail by message.
  4. The session's held-detail questions come back through the Duet chat.
- **The night rule is unchanged:** no CPU load tests 06:00Z–15:00Z (05:00Z–14:00Z in the summer-time window below). Soaks may run at any time.
- The "Runner's slots" section below is history: the runner refills no slot.

## The split (owner, 2026-11-28T21:44Z)
"Claude Duet (his main chat) takes over four slices as yours wrap up, until you're running 2 and Duet runs 4."

- **Six build slots in total** (`runner/slices.yaml` `limits.phase_total` 6, owner-decisions §2.91).
- **The runner doesn't refill a freed slot until it is down to 2.** It hands the freed slot to Duet instead.
- **For each slot handed over:**
  - state.json `slots.items` gets `"owner": "duet"`;
  - the runner writes the next slice's brief to `briefs/<id>.md`;
  - the runner adds a line under "Handed over" below.
- **Duet's bookkeeping thread** reads state.json and this note, launches the slice, and fills in the slot's `session` (its session id), `doing` and `since`. `agent` is the dashboard's vendor field and stays `"claude"`. When Duet's slice finishes, Duet refills its own slot from "Duet's queue" below, or asks the runner for a brief.
- **The runner keeps 2 slots** for the critical-path core work, listed under "Runner's slots".

## Handed over
| Slot | When (UTC) | Slice | Brief | Notes |
|---|---|---|---|---|
| 5 | 2026-11-28T22:02:51Z | M8-REL-2 | `briefs/M8-REL-2.md` | freed by X-ci-test-shard (#1189 merged). All deps met: M8-REL-1 merged, v051-soak-verdict and owner-m8-q2 met. Step 0 first. |
| 1 | 2026-11-30T02:54:56Z | (Duet refills) | | freed by X-sec-S5-01 (#1230 merged). Next: 3h WK-13. 3f X-filter03-leftovers now waits only for X-sec-S8-29-31. |
| 3 | 2026-11-28T22:27:00Z | X-flake-adult-visibility | `briefs/X-flake-adult-visibility.md` | freed by X-row-rail (#1187 merged). Opus core. Step 0 first. |
| 1 | 2026-11-29T00:34:46Z | X-ci-fuzz-pack | `briefs/X-ci-fuzz-pack.md` | freed by X-flake-trio (#1195 merged). Sonnet, CI, without `runner_guard.py`. Shares `ci.yml` with M8-REL-2: whichever lands second merges `main`. Step 0 first. |
| 4 | 2026-11-29T01:06:36Z | X-flake-pool-pause | `briefs/X-flake-pool-pause.md` | freed by X-help (#1192 merged). Opus core. Step 0 first: root cause and choice (a) or (a)+(b); any change to the actor needs the runner's ruling. Load loop outside 06:00Z–15:00Z only. The split is now complete: Duet 4 (slots 1, 3, 4, 5), runner 2 (slots 2, 6). |
| 4 | 2026-11-29T22:05:00Z | (Duet refills) | | freed by X-flake-pool-pause (#1198 merged). Next from the queue: item 3a or 3b. |
| 1 | 2026-11-29T22:12:43Z | (Duet refills) | | freed by X-ci-fuzz-pack (#1197 merged). |
| 2 | 2026-11-29T23:03:42Z | X-sec-S5-02-04 | `briefs/X-sec-S5-02-04.md` | freed by X-sec-S5-03-10 (#1224 merged). Opus core, held: post the session id on #1220, then the runner sends the detail by message. Step 0 after the detail. Takes this slot ahead of Duet's queue. |
| 5 | 2026-11-29T23:09:11Z | (Duet refills) | | freed by M8-REL-2 (#1193 merged). Next from the queue: 3b. |
| 6 | 2026-11-29T23:31:52Z | X-sec-S8-29-31 | `briefs/X-sec-S8-29-31.md` | freed by X-filter03-fix-c (#1226 merged). Opus core, held, blocking: post the session id on #1220, then the runner sends the detail by message. Takes this slot ahead of Duet's queue. The split is complete: Duet runs all six slots. |
| 1 | 2026-11-29T23:50:08Z | (Duet refills) | | freed by X-flake-insights-vpn-pill (#1227 merged). Next: 3e X-sec-S5-01. |
| 2 | 2026-11-30T04:00:44Z | (Duet refills) | | freed by X-sec-S5-02-04 (#1229 merged). Next by the queue order: 3i X-apifeat01-fix waits for #1235; take 3j X-sec-S8-42 (held, CI) or 3k. |
| 5 | 2026-11-30T02:46:04Z | (Duet refills) | | freed by X-stop-clean-on-save-fail (#1228 merged). Next: 3o X-flake-rebuild-dirbytes-win, then 3h WK-13. |
| 3 | 2026-11-30T05:20:00Z | (slot keeps its work) | | 3o X-flake-rebuild-dirbytes-win merged (#1232). Slot 3 still holds #1221 and #1231, which wait on the held 3f fix. |
| 5 | 2026-11-30T05:30:00Z | (Duet refills) | | freed by X-stop-clean-polish (#1234 merged). Next: 3f X-filter03-leftovers waits for #1235; take 3k (drill flags) or the next queue item. |

## Runner's slots (history: from 2026-11-29T18:25Z the runner runs none)
1. X-wk12-rail-full, starting right after WK-12 (#1190) merges. Then WK-13, which waits for it.
2. X-vpn-bind-win (Windows `unsafe`, §2.90), starting after X-vpn-bind-ui (#1191) merges. Then the core M8-SEC slices.

## Duet's queue (in order; the runner writes each brief before the hand-over)
1. ~~M8-REL-2~~ handed over in slot 5. Any PR touching `ci.yml` or `.github/scripts/` needs a runner `/security-review`.
2. ~~X-flake-adult-visibility~~ handed over in slot 3.
2a. ~~X-ci-fuzz-pack~~ handed over in slot 1.
2b. ~~X-flake-pool-pause~~ handed over in slot 4. The split is complete: from here Duet refills its own four slots from item 3 on.
3. **X-hidden-count-drawer-wrap:** Sonnet, UI, fill work (Track U, D1). It's in `runner/slices.yaml`.
3a. **X-flake-insights-vpn-pill:** brief `briefs/X-flake-insights-vpn-pill.md`. Sonnet, UI test. Before item 4.
3b. **X-stop-clean-on-save-fail:** brief `briefs/X-stop-clean-on-save-fail.md`. Opus, core. From X-test-vm's drills. Before item 4.
**Order from 2026-11-30T00:06Z (runner, throughput review: critical path first).** Next free slots take, in order: 3h WK-13, 3e X-sec-S5-01, 3i X-apifeat01-fix (after X-sec-S8-29-31 merges), 3j X-sec-S8-42, then the rest below.
3h. **WK-13:** brief `briefs/WK-13.md`. Opus core, /security-review. On the 1.0 longest chain (WK-13 → WK-16 → WK-G). Runs beside X-sec-S5-01 (S5-01 keeps the rest of `crates/api/src/**`).
3i. **X-apifeat01-fix:** (parked: waits for held detail; slot 6 resumes it after 3r) held, blocking (rules). Brief `briefs/X-apifeat01-fix.md`; detail by runner message. Only after X-sec-S8-29-31 merges (shares `crates/store/src/**`), and before 3f.
3j. **X-sec-S8-42:** held, important (CI). Brief `briefs/X-sec-S8-42.md`; detail by runner message.
3d. **X-rel-real-docs:** Haiku/Sonnet docs. `bench/relevance/real/SOURCES.md` names Wiktionary (English) and the Project Gutenberg DVD (April 2010) in their publishers' rows; `bench/README.md` "Relevance" describes the real-name set and rewriting its baseline (`--dir bench/relevance/real`). No brief needed beyond this line; owns those two files. Any time.
3e. **X-sec-S5-01:** brief `briefs/X-sec-S5-01.md`. Opus core, held (detail by runner message after the session id is posted on #1220). After 3h starts. Owns `crates/api/src/**` except WK-13's `workers.rs`, `dto/workers.rs` and `tests/workers_quarantine.rs`.
3f. **X-filter03-leftovers:** brief `briefs/X-filter03-leftovers.md`. Opus core, held. Only after X-sec-S8-29-31 and X-sec-S5-01 merge.
3g. **X-e2e-events-nudge:** Sonnet, e2e harness. `web/e2e/support/events-server.ts`: `liveEvents` keeps nudging until the shell's own stream (one asking for `rebuild`) is requested, not any stream, so specs whose page opens a stream get the chrome without `engage`. Owns that file and its decisions file; prove with a repeat run. From #1227's step 0. Any time.
3c. **X-healthz-store-writes:** brief `briefs/X-healthz-store-writes.md`. Opus, core. #1224 merged, so it can start. Before item 4.
3o. **(done, #1232 merged)** **X-flake-rebuild-dirbytes-win:** Opus, test (search). Takes the next free slot ahead of 3h, since it reddens Windows CI for every PR. `crates/search/tests/rebuild.rs` `a_v5_index_serves_while_current_is_built_resumed_and_swapped_in` panics at the `dir_bytes` helper's `read_dir(..).unwrap()` with Windows access denied (os error 5). The likely cause is an entry pending delete while the index is still open. Make the helper tolerate pending-delete entries (skip `PermissionDenied` on Windows only, or wait with a deadline of at least 10 s). Don't weaken what the test asserts. Owns that test file and its decisions file. Prove it with repeated Windows runs.
(X-fixture-hidden-note is being done by slot 3 as a second PR from #1221's session, by the runner's ruling on #1221. It isn't a queue item.)
3p. **(done, #1234 merged)** **X-stop-clean-polish:** Opus, core (shutdown), small. From the runner's review of #1228. (1) Fix the comment near `services.rs` `finish_stop` that says the stop tests hold the stop event's place: `run_and_stop` rebuilds the order without the index, recorder and percolator stops, so either reword it or have the tests call the real tail of `Handles::shutdown`. (2) The help text and event message (`en.json`/`zh.json` `_h`, `events.rs`) say the repair restores "what an unclean stop can lose". It recounts recent Insights totals, so say that. (3) A source that panicked earlier keeps `running` true (`pipeline/src/lib.rs` near 1026): clear it with a drop guard. (4) The stop-save names live in two places: keep them in one, or cross-reference them. After #1228 merges.
3q. **(done, #1242 merged)** **(was slot 3)** **X-plugin-panic-status:** Opus core (pipeline), polish from #1234's review. A plugin task that panics shows not running with no `last_error`. Set a plain "stopped unexpectedly" error when the guard runs during a panic (or catch the JoinError), with a test. Owns `crates/pipeline/src/lib.rs` (plugin status only), its decisions file and its own slices.yaml entry. Widened 2026-11-30T06:55Z with 3k (b): record when a plugin was aborted on a stop timeout with nothing left unsaved, so the stop counts clean then; a failed save stays unclean (classification near `services.rs` `finish_stop`). Step 0 names the files.
3r. **(done, #1241 merged)** **(was slot 6)** **X-index-enospc-recover:** Opus, core (search). From X-test-vm on nightly 9aa6bf48: during a disk-full window `search.indexer_retry error=tantivy` repeats; after space is freed search returns 200,313 results against 200,000 stored (deletes not applied, some duplicates), and every later stop exits 1 with `index: Failed to open file for write: FileAlreadyExists(<segment>.del)`. A restart doesn't fix it; `lodestar reindex` does. Likely a stale `.del` left by a commit that hit ENOSPC. VM task 8 is separating new versus timing (see `inbox/x-test-vm.md`). Make the indexer recover by itself after ENOSPC: clean up a partial commit, never double-count, no manual reindex, with a disk-full test (full temp folder or injected error; no fixed sleeps). Step 0: the cause, the files to own and the test.
3k. **(done, #1240 merged)** **(was slot 5; top priority, widened 2026-11-30T06:55Z)** **X-stop-source-timeout:** Widened after X-test-vm on nightly 9aa6bf48: since #1228 any DHT stop timeout makes the stop unclean (72 h Insights recount and dirty-restart check on the next start). (a) root cause, as ruled on #1240; (b) moved to 3q (needs plugin status in `pipeline/src/lib.rs`). Original entry: Opus, core (concurrency). From X-test-vm's drills, confirmed on nightly c17e61ce (2026-11-30): with no network, a normal stop takes 19.6–19.7 s and logs `pipeline.source_stop_timeout` (3 of 3). A stop right after indexing (628 ms) or on a full disk (318 ms) is fast. Find which source misses its stop budget, and why only with no network. Make it stop promptly, with a test that stops a source blocked on the network (a condition wait with a deadline of at least 10 s, no fixed sleeps). Step 0 on a draft PR: the cause and the files to own.
3l. **(done, #1244 merged)** **(was slot 5)** **X-diskfull-start-message:** Opus, core (start-up). A start while the disk is full exits 1 with only `sqlite: disk I/O error`. Name disk space and the data folder in the message and in the start-up log event, without the full path in the event. Test with a full temp folder or an injected error. Step 0: the files to own.
3s. **(done, #1247 merged 2026-11-30)** **X-sec-S8-42b:** held follow-ups to #1238 (important, CI; detail held, by runner message only). Step 0 by message.
3t. **(done, #1246 merged 2026-11-30)** **X-bench-scratch-race:** Opus. `bench/tests/dataset.rs` `search_bench_reports_every_row_and_leaves_the_dataset_as_built` failed on #1244 with "Directory not empty" (likely the bench's scratch `remove_dir_all` racing a writer). Fix the cause once (§2.18). Step 0 by message.
3u. **(done, #1250 merged 2026-11-30)** **X-diskfull-folder-create:** Opus, core (start-up). `services.rs` turns a data-folder create error into a String, so a full disk there isn't recognised as one; plus #1244's two held-back nits (a `failure_kind` test with a data folder, decisions wording). Step 0 by message.
3m. **(done, #1248 merged 2026-11-30)** **X-index-ready-partial:** Opus, core (search). After an import or a rebuild, the index reports ready and `/healthz` returns 200 from 0.6 s, while search results climb from 0 to 200k by 25.9 s. Either readiness waits until search answers fully, or the UI and API say that search is still loading. Step 0: which one, with the reading. No new owner-set numbers.
3n. **(done, #1245 merged 2026-11-30)** **X-hot-columns-count:** Opus, core (counts). The swarm-stats start line logs torrents=200001 against 200,000 stored, on 5 of 5 starts. Find the off-by-one and fix it, with a test on an exact small store. Step 0: the cause and the files to own.
4. **X-shell-home-help-link:** X-shell-home's empty state links to /help, lazily, with no cost on the Search route (from X-help's ruling B). Sonnet, UI.
5. **X-field-note-describedby:** the existing settings `f.note` isn't in the input's `aria-describedby` (from X-vpn-bind-ui). Sonnet, UI.
6. **The test-timing follow-ups from #1184:** preload `ActionsMenu.svelte` in both DetailActions specs, and replace `files/build.test.ts`'s under-a-second assert with a condition wait. Sonnet, test scaffolding.
7. **Docs:** D-search-rescue-guide, then the Alerts guide chapter (from X-help). Sonnet, docs, using the `user-docs` skill.
8. **The post-D1 M8 slices,** as their deps merge (see `runner/slices.yaml`): M8-DR-a, M8-POL, M8-PURGE, M8-DOC-*. The runner keeps the M8-SEC-* security reviews.

## How a Duet slice says it's ready
Duet's build threads can't message the runner. runner-state stays single-writer (the runner), so they signal on the PR itself:
1. When the PR is green and self-reviewed, the build thread posts a PR comment whose first line is exactly `ready <full 40-character sha>`, and nothing else on that line. Follow the steward skill for the rest of the comment.
2. The runner checks every hour: it lists open PRs on `slice/<id>` branches for Duet-owned slots, subscribes to them, and reads their newest comments. It also wakes on any new comment on a subscribed PR.
3. The runner answers on the PR: review findings, or "merged". A build thread waits for that answer rather than asking again.
4. A step-0 question (scope, a size raise, a refinement of an owner decision) goes the same way, as a PR comment (open a draft PR early if needed) whose first line is `runner question:`. If there's no PR yet, the bookkeeping thread relays the question through the Duet chat that sent the split. The runner answers on the PR, or to that chat.

## Rules Duet follows (the same as the runner's)
- **Merging.** Only the runner merges (CLAUDE.md, owner §2.22). A Duet slice drives its PR with `.claude/skills/steward/SKILL.md` and sends the runner `ready <PR> <full sha>`. The runner then:
  - runs a fresh Opus review, plus `/security-review` where the work is security-sensitive (any untrusted-input parser, an on-disk format, auth, network policy, `ci.yml`, `.github/scripts/`);
  - checks that ci-ok, web-ok and e2e-ok are green on the newest head, with no merge-tree conflict;
  - merges with a merge commit, `expectedHeadSha`, and the title "Merge #N: <exact title>".
- **Slices.**
  - The branch is `slice/<id>` and the PR title is exactly `<id>: <title>`. Two running slices never overlap `owns`.
  - **Models:** core work (bencode, KRPC, metainfo, storage, DHT, peer protocol, search, concurrency, untrusted input) is Opus only; UI, docs and CI use Sonnet (CLAUDE.md).
  - Sessions run in Auto mode, never Plan.
  - Push once per round of fixes.
  - No fixed sleeps in tests: condition waits have deadlines of at least 10 s.
  - Never skip a test.
- **Runner's calls.**
  - Size-limit raises, scope changes and refinements of owner decisions go to the runner at step 0, or when they come up.
  - The runner's standing size rule (§2.26): measured, rounded up to the entry's step, at most +64 B.
  - Search's first load is held tight: no first-load growth without a runner ruling.
- **The night rule (owner §2.89):** no CPU load tests 06:00Z–15:00Z (05:00Z–14:00Z from 2027-03-14T09:00Z to 2027-11-07T08:00Z). Soaks may run any time.
- **Host-run holds.**
  - Never touch the owner's soak host, Windows host or Unraid box.
  - The X-test-vm Aggressive screen is barred at night and during every measured window: the rehearsal, CR-R1 days 1 and 2 (from 2026-11-29T06:00:52Z at the earliest), and the drills.
  - **The crawler run path stays with the runner:** the rehearsal (pinned image in state.json `crawler.rehearsal_image`), CR-R1, CR-COMB and G-v06-crawler.
- **Hygiene in everything written to the repo or runner-state:**
  - no model identifiers;
  - no emails;
  - no 12-digit numbers other than 111122223333 and 999988887777;
  - no CI, job, run or comment ids;
  - no IPs other than loopback or documentation ranges;
  - no host paths;
  - times in UTC with `Z`;
  - no AWS or cloud calls.
- **Security detail.** Unfixed security findings are named only by id, severity and surface, never with detail, on any branch.
- **Coordination.** Messages between sessions say who decided, give numbered steps, and ask for a reply when one is needed. A refused action is never routed through another session. Leave these alone: #632, #920, #821 and the agent-mailbox branch.
3v. **(slot 2, 2026-11-30T12:39Z)** **X-sec-link-inputs:** held follow-up from the #1247 review (CI guard; detail held, by message only). Step 0 by message.
3w. **(slot 3, 2026-11-30T12:51Z)** **WK-16:** Settings: Workers screen (1.0 longest chain). Spec in runner/slices.yaml. Step 0 by message.
3x. **(slot 1, 2026-11-30T13:16Z)** **X-worker-facts:** Opus, core (API). From WK-16 step 0: an optional app version in the worker Hello, connected_since, and display_name kept under workers prefs and editable through PATCH; regenerate openapi.json and schema.d.ts. Also the token-cancel follow-up if small. /security-review.
- WK-13b (#1243) merged 2026-11-30; its three non-blocking follow-ups go with 3x or as X-wk13b-followups after it (slot 1).
3y. **(slot 5, 2026-11-30T13:53Z)** **X-regex-permit:** Opus core, untrusted input, /security-review. Spec in runner/slices.yaml and records r17. Step 0 by message.

## Duet builder (owner, 2026-12-08T17:00:39Z: "Take over as builder. Manage 4 build slices.")
The Duet builder thread (session in state.json `slots[].session`) runs slots 1-4: launch, review and merge, by `runner/README.md` and the merge gates the runner listed on 2026-12-08T18:43Z. Slots 5-6 stay paused. The runner stood down from building; it keeps round 1 and the crawler run path, the X-test-vm inbox, the owner desk and held detail. Held `-fix` slices are confirmed with the runner first.

| Slot | When (UTC) | Slice | Brief |
|---|---|---|---|
| 1 | 2026-12-08T18:55Z | X-start-wait-strings | `briefs/X-start-wait-strings.md` |
| 2 | 2026-12-08T18:55Z | X-unverified-count-heal | `briefs/X-unverified-count-heal.md` |
| 3 | 2026-12-08T18:55Z | X-pia-login-case | `briefs/X-pia-login-case.md` |
| 4 | 2026-12-08T18:55Z | X-capacity-rejection-source | `briefs/X-capacity-rejection-source.md` |
| 3 | 2026-12-08T21:55Z | X-insights-reconcile-test | `briefs/X-insights-reconcile-test.md` (freed by X-pia-login-case, #1370 merged) |
| 2 | 2026-12-08T21:55Z | X-cards-raw-name | `briefs/X-cards-raw-name.md` (freed by X-unverified-count-heal, #1373 merged) |

Builder queue after these (runner's order, 2026-12-08): X-sampler-streak-metrics (after X-capacity-rejection-source: shares metrics.rs and docs/metrics.md), X-insights-reconcile-test, X-cards-raw-name, X-rowactions-arrowdown, X-querybar-static-q, X-shell-nav-cls, X-alert-noun-text, X-setup-token-nits, X-regex-lazy-verify, X-ast-regex-roundtrip. Skipped: X-settings-leave-guard-split (dropped 2026-11-21), X-soft-lane-free (touches infra/fleet and docs/soak/tools during round 1).
