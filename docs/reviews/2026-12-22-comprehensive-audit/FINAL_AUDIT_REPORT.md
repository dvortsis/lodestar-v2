# Lodestar v2: comprehensive audit of the application and the plan, final report

**Revision:** `main` @ `21a5b2c9d27d04eaa79b3902cf371e6b0815771c` (merge of #1632, 2026-12-22T02:12Z)
**Audit date:** 2026-12-22 (UTC)
**Framework:** comprehensive application audit, 58 areas
**Mode:** audit only. No application code, tests, dependencies, configuration or data were changed. The only writes were this folder and, during the audit, a git-ignored `target/` build folder that was removed afterwards.
**Companion files:** `AUDIT_COVERAGE.csv` (58 rows), `FINDINGS.csv` (37 rows), `EVIDENCE_INDEX.md`, `REMEDIATION_ROADMAP.md`. The reviewers' working reports are not published.
**Findings are stated as at the baseline.** What the build runner and the owner did with them in the hour after is in section 11.
**Finding ids** start at F-101, so they don't collide with the 2026-12-12 audit's F-001 to F-032, which the plan already cites.

**Security disclosure:** a security finding whose fix is not in a published release carries only its id, severity and surface here. Its detail went to the build runner directly and is held until a release with the fix is published (`docs/security/v1/README.md` §5). No new code-level security or content-safety flaw was found in the code sampled.

---

## 1. Executive summary

**Project and stage**
- **What it is:** a self-hosted DHT crawler and torrent-metadata search engine: one Rust binary with an embedded Svelte 5 UI.
- **Releases:** v0.5.1 is the only public release (2026-11-07). One security release from `main` comes next (R-sec-cut), then 1.0.
- **Stage:** active development, pre-release. 151 of the 173 direct dependencies of the 1.0 cut (R-v1-cut) are merged. None of the 14 release-candidate gates has run.

**Overall assessment**
- **The code is in good shape and should be kept.** Migrations, the index-repair guards, parser limits, bounded queues, the content-safety invariants sampled, configuration handling and the release supply chain are sound. Section 7 lists what to leave alone.
- **The risk has moved from the code to the plan.** Since about 2026-12-17 the plan's records stopped while merges continued (112 pull requests), and the six build slots went to work found by the 50M import pilot. Meanwhile both release cuts stood still.
- **No P0.** Two P1 findings, twelve P2, eighteen P3 (two held), five P4.

**The two P1 findings**
- **F-103: the security release is ready and idle.** Every one of its 35 dependencies has been merged since 2026-12-17T17:37Z. It has no slot, branch, brief or owner-queue item. v0.5.1 has carried a public "known security problems" notice since 2026-12-12.
- **F-101: the crawler gate's path is a dead end.** The slice that sets 1.0's crawler defaults depends on round 1, which the owner stopped unjudged (§2.112). All 12 crawler switches still default off, which is the configuration measured at 12.3 torrents a minute against a gate of 100. The owner's "newest finds first" choice (§2.115) does nothing at those defaults. The 1.0 cut does not wait for the defaults, so a change after the cut repeats four gates of 24 hours or more.

**The P2 findings, in one line each**
- **F-102:** the crawler re-measure is likely to read "not judged" again; nothing lowers the VM's CPU steal.
- **F-104:** the security release won't reach users the guide told to pin `0.5.1`, and the plan removes the notice at ship.
- **F-105:** six held fix slices rated important are ready and unstarted; four are in the child-safety core.
- **F-106:** no build slot holds a dependency of either cut; 14 dependencies of the 1.0 cut have no pull request.
- **F-107:** `ci-ok`, the required merge check, passes when a test shard fails.
- **F-108:** 5 of `main`'s last 100 CI runs succeeded; 147 merges went by without one.
- **F-109:** the full 10M bench has never run; the "10M passed" corpus has no file list for 82 % of torrents.
- **F-110:** no host gate is rehearsed before the cut; there is no long-run evidence on `main` since 2026-11-06.
- **F-111:** three rows of the bitmagnet scorecard have no method.
- **F-112:** the 50M import is running before 1.0; whether it gates 1.0 is unsettled, and the dashboard shows it done.
- **F-113:** 1.0 as planned has no optional source a user can turn on except the Sonarr/Radarr webhooks.
- **F-114:** after some filter changes, Search shows only rechecked torrents with no notice on the page.

**Most important decisions**
1. **Runner:** start the security release and model the owner's steps for it (F-103, F-104).
2. **Runner, then owner:** name 1.0's crawler defaults and measure them once before the cut (F-101, F-102).
3. **Runner:** put the slots on the cuts' dependencies, the held fixes first (F-105, F-106).
4. **Runner:** fix `ci-ok` and get `main` green (F-107, F-108).
5. **Owner, four questions asked together:** the crawler defaults (F-101), the bitmagnet rows (F-111), whether 50M gates 1.0 (F-112), and whether Prowlarr, the torrent cache and identification are in 1.0 (F-113). The runner reports that the owner answered all four on 2026-12-22 (section 11).

**Release readiness:** assessed against the 1.0 gates. **Not ready**, which is expected at this stage. The security release is technically ready to prepare today.

## 2. Scope and baseline

- **Baseline:** shallow clone (332 commits), tree clean. About 908k lines of Rust in 27 crates (tests included), about 153k lines in `web/`, 59 fuzz targets, packaging for Docker, Unraid, Windows and Linux, `infra/` for the cloud test fleet.
- **Authority used:** `CLAUDE.md` → `docs/owner-decisions.md` (to §2.119) → `docs/architecture.md` and `docs/decisions/*` (about 1,300 files) → the contract docs → `docs/build-plan.md` §0, `runner/slices.yaml`, `runner/dashboard.yaml`, `runner/standards.md`.
- **Live plan state:** the status connector at 2026-12-22T02:16Z; `state.json` on `runner-state` (updated 2026-12-22T02:06Z).
- **Prior audit:** `docs/reviews/2026-12-12-comprehensive-audit/` at `963f4fa8`. This audit records the status of each of its 32 findings (section 5.3) and does not repeat them.
- **The plan is an audit object here.** The owner asked for an audit of the application and the plan, so `build-plan.md` §0, `slices.yaml`, `dashboard.yaml`, `state.json`, the gates and the owner queue were checked against each other, against the owner's decisions and against `main`.
- **Tools:** cargo 1.100.1 and node 22 on a 4-vCPU, 15 GB cloud container. Read-only GitHub REST calls. One read of the AWS budget.
- **Not done:**
  - no web build, vitest or Playwright run (no package install was made);
  - no clippy run and no workspace-wide test run;
  - no live crawl, soak, clean install or benchmark;
  - no read of round 1's reports, which are kept off the repository;
  - no read of draft advisories, environment protection rules or the fork-approval setting, which a session can't see.
- **Local test baseline:** five core crates, 1,524 tests passed, 0 failed, 24 ignored (section 10). The search crate's test build was stopped at the disk guide before any test ran; CI is the evidence for it.

## 3. Current-state assessment

- **Topology (observed in `crates/lodestar/src/services.rs`):** one process. DHT crawler → metadata fetch → content filter → SQLite store (the source of truth) → Tantivy index → HTTP API → embedded UI. Optional: sources and plug-ins, companions, remote workers, the updater, integrations, notifications.
- **Changed since the prior audit (about 210 merges):**
  - notification delivery and the digest;
  - the filter's "core re-judge", pack switch-on scan and put-aside paths;
  - keyed pair records, worker-id uniqueness across a restore;
  - reindex-log pruning with a start-time guard; search schema 9;
  - a multi-core import write leg; cold-search warm-up;
  - release provenance (pinned toolchain, SBOM, attestation);
  - ten of the prior audit's fix slices.
- **Measured since the prior audit:** import at 1M and 10M passed on the dedicated test machine. The 50M pilot is in flight and missed three lines at 46.76M torrents.
- **Not measured:** the crawler at its 1.0 defaults; the architecture §3 table on the synthetic 10M dataset; anything long-running on current `main`.
- **Documented versus observed:** the architecture's §7 write model and §13 crate list have drifted (F-124). The plan files are five to ten days behind `main` (F-115).

## 4. Audit coverage summary

**All 58 ids have a disposition:**
- **Reviewed, findings recorded:** 35.
- **Reviewed, no material findings:** 7 (08, 09, 15, 20, 30, 37, 47).
- **Partially reviewed:** 16 (03, 05, 11, 12, 14, 16, 21, 22, 24, 25, 27, 38, 41, 46, 49, 50).
- **Blocked:** 0. **Not applicable:** 0.

**Totals:** 35 + 7 + 16 = 58. **Owners:** A 15, B 18, C 14, D 10, parent 1 (area 44).

**Why more areas read "partially reviewed" than on 2026-12-12:** this audit marks an area partial whenever the review was a sample or static only. Most of the 16 are UI areas that need a running build, or code areas where a sample found nothing.

**Audit coverage verdict: complete, with partial reviews disclosed.** The ratio measures the audit, not the product.

The full matrix, with evidence ids and remaining verification per area, is `AUDIT_COVERAGE.csv`.

## 5. Consolidated findings

`FINDINGS.csv` holds every field. This section gives the evidence and remedy for the P1 and P2 findings, a table for the rest, and the status of the prior audit's findings.

### 5.1 P1 and P2

#### F-101 (P1): the crawler gate's path is a dead end, and the release candidate would be cut with unqualified crawler defaults
- **Continues:** F-001. **Areas:** 53; 18, 40, 51, 52, 54, 55, 58. **Checked by the parent.**
- **Observed:**
  - All 12 crawler switches default off (`crates/lodestar/src/config.rs:318-329`).
  - The fresh band, which is the owner's "newest finds first" (§2.115), is built only when `coordinated_admission` is on (`crates/sources/src/pool.rs:1573`). On a default build it does nothing.
  - CR-COMB, the only slice that changes the defaults, depends on CR-R1. CR-R1 reads "ready", but the owner stopped round 1 unjudged (§2.112).
  - Runner records r57, r58 and r59 each leave "which defaults the release candidate is measured with" to the next plan record. None exists after r62 (2026-12-17).
  - R-v1-cut doesn't depend on CR-COMB. G-v1-crawler's own note allows "a backport or a new RC if CR-COMB merges after the cut".
- **Impact:** either the release candidate is measured at the 12.3-a-minute configuration, or the defaults change after the cut. A change after the cut repeats G-v1-crawler, G-v1-soak-linux, G-v1-windows and G-v1-vs-bitmagnet, each 24 hours or more on hosts the owner runs by hand.
- **Remedy:**
  1. Write the promised plan record: the switch set 1.0 defaults to, and on what evidence.
  2. Close CR-R1 as ended under §2.112. Re-point CR-COMB at the qualifying run in F-102.
  3. Add CR-COMB to R-v1-cut's dependencies.
  4. Update the roadmap steps and the crawler gate's measure on the dashboard.
- **Owner question:** "Should 1.0's default crawler settings be the round-1 all-on set at Balanced, chosen and measured once before the release candidate is cut? Recommended: yes."
- **Acceptance:** the defaults in `config.rs` match the recorded set and a test asserts them; R-v1-cut lists CR-COMB; no gate waits on a slice that can't finish.

#### F-102 (P2): the crawler re-measure is likely to read "not judged" again
- **Areas:** 53; 09, 18, 40.
- **Observed:**
  - Round 1 failed validity: CPU steal p95 about 6.5 % against a 5 % limit on every counting day. No slice, record or owner item lowers it.
  - Round 1's per-arm rates are not on `main`, on the dashboard or on `runner-state`.
  - The best evidence in the repository is a 6-hour cloud screen the plan calls non-qualifying: 97.35 gross a minute.
  - §2.107's decision tree covers "neither arm reaches 100". It doesn't cover "not judged again".
- **What limits the rate (from the CR-0 ledger and the code):** lookup service. About 30 of 32 lookup slots are busy at about 24 s each. Discovery and metadata fetch are not the limit. Only the switches that shorten or widen lookup can move the rate, and they are the ones that are off.
- **Remedy, before the cut:**

| Step | Run | Pass | If it fails |
|---|---|---|---|
| 1. Steal screen | 2 h on the experiment host: 1 h idle, 1 h with one all-on Balanced arm alone | Steal p95 ≤ 5 % in the loaded hour | Change the VM's CPU reservation or the host, or ask the owner how the 5 % rule reads for a solo arm. Don't start step 2 |
| 2. Solo qualifying run | 24 h, one arm, all-on Balanced, on a `main` build with #1499 and #1511, judged by the gate tool under the §2.115 regimes | Net mean ≥ 100 a minute; no hour < 70; backlog p50 ≤ 120 s; no-backlog p95 ≤ 600 s; steal ≤ 5 %; memory slope bound ≤ 2.0 MiB/h | Mean 85 to 100: Aggressive solo for 24 h. Below 85 on both: §2.107's ship-or-hold choice goes to the owner before the cut |

- **Changed by the runner, with the owner's yes (2026-12-22):** step 2 runs on the physical test machine, where CPU steal doesn't arise, so step 1 isn't needed there. It keeps the same pass lines.
- **Also:** publish round 1's per-arm rates as an informational line, marked not judged. The runner holds no figures; the owner keeps the round's reports.
- **Side benefit:** step 2 is the first long-run memory evidence on `main` since rc.4 (F-110).

#### F-103 (P1): the security release is ready and has not started
- **Continues:** F-002. **Areas:** 36; 07, 31, 43, 52, 58. **Checked by the parent.**
- **Observed:**
  - All 35 dependencies of R-sec-cut are merged; the last, #1535, at 2026-12-17T17:37Z.
  - It is in no slot and has no branch, pull request or brief.
  - Its notes need four things only the owner can do: the branch and tag, the version, a 24-hour soak on the experiment host, and the draft advisories (queue items 20, 38, 54). None is an `ext:` condition, a gate or an owner-queue item for this release, so the dashboard shows the owner nothing to do.
  - Security slices merged after the dependency list was drawn have no `slices.yaml` entry, so "a blocking held fix sliced later joins it" can't be checked from the plan.
- **Impact:** v0.5.1 users stay on a build the project has publicly said is missing security fixes for as long as this is idle. Every further day on `main` also widens what the release carries.
- **Remedy:**
  1. Add `ext:` conditions and one owner-queue item, "Security release: your steps", done in one sitting with items 64 and 71.
  2. Write the brief from the v0.5.2 cut's brief and start it ahead of fill work.
  3. Record which later security slices join it.
  4. Require one fully green `main` run on the commit it takes (F-108).
- **Acceptance:** R-sec-cut shows as waiting on named owner conditions, a brief exists and a slot holds it; or a release is published.

#### F-104 (P2): the security release won't reach pinned users, and the notice comes off at ship
- **Areas:** 36; 32, 34, 07. **Checked by the parent.**
- **Observed:** v0.5.1 has no in-app update notifier. The guide tells users to pin `:0.5.1` (`docs/user/02-…md:6`). Users on `:latest` move with a one-way data migration. R-sec-cut's notes end "the security notice … comes off when it ships".
- **Remedy:** at ship, replace the notice ("update to X.Y.Z; back up first; how to change a pinned tag") and keep it until 1.0. Put the one-way migration and backup lines first in the release notes. Ask the owner to publish the advisories with the release: GitHub notifies watchers, the only push channel v0.5.1 users have.

#### F-105 (P2): six held fix slices rated important are ready and unstarted
- **Areas:** 07; 31, 52.
- **Observed:** X-store02-pipe02-fix, X-cluster06-fix, X-filter12-fix-c, X-filter16-fix, X-filter06-07-09-fix and X-filter04-08-fix all read "ready" with no branch or pull request. As a group they have waited between days and more than a month. Two carry notes that name arrangements that no longer exist. Four are child-safety core. They block the 1.0 cut, not the security release.
- **Expected:** `docs/security/v1/README.md` §3: "'Important' never means 'may wait'".
- **Remedy:** start them ahead of fill work. The four filter fixes share files and run one at a time, so that chain starts now. Decide CLUSTER-06: build the fix, or take the evidence to the owner for closure.
- **Declined by the runner:** the audit also proposed asking the owner whether the security release waits for these six. §2.107 already answers it: the release doesn't wait, and any of the six that merges before its branch is cut goes in.

#### F-106 (P2): no build slot holds a dependency of either cut
- **Areas:** 52; 54, 57, 58.
- **Observed at 2026-12-22T02:06Z:** the six slots held X-regex-tie-order, X-flake-snapshot-clock, X-files-si-floors, X-bench-open-vocab, X-pilot-diag and X-index-bytes. Four come from the 50M pilot. The dashboard's wait list for R-v1-cut names 14 real slices with no pull request: M8-PERF-2, M8-CHAOS-2, -3 and -4, M8-CI, M8-DR, M8-DOC-3a (then 3b), X-aud-soak-screen-main and the six of F-105.
- **Correction of a reviewer's count:** one reviewer counted 16 and reported two dependencies as invisible to the dashboard. The connector reads X-filter13-fix, X-filter14-fix, X-logscrub-fix-4 and X-sec-cr-sources as done. The only false wait is X-sec-cr-cmp06 (F-115).
- **Remedy:** keep one slot on the filter-core chain. Put M8-DR next, since it is the only dependency that can create new ones. Start M8-CI and X-aud-soak-screen-main early, because they start clocks. Run M8-CHAOS-2 to 4, M8-PERF-2 and M8-DOC-3a beside the chain. Mark cut dependencies so the ready list sorts them first.

#### F-107 (P2): `ci-ok` passes when a test shard fails
- **Areas:** 31; 10, 48, 40. **Checked by the parent.**
- **Observed:** both steps of the `ci-ok` job fail only on the words "failure" or "cancelled" in the needed jobs' results. When a shard failed and another leg of the matrix never got a runner, GitHub reported the `test` result as "abandoned", and `ci-ok` succeeded. Runs on `main`: 50908190588 (macOS lib shard failed) and 50921062231 (Windows lib shard failed), `ci-ok` success on both. The pull-request step has the same list; no case was found in 120 failed pull-request runs sampled.
- **Impact:** the signal the runner uses to stop merging into red code didn't fire while tests failed. On a pull request, GitHub's auto-merge would not apply the runner's separate "every check green" rule.
- **Remedy:** accept only "success" and "skipped" per needed job and treat every other word as a failure, keeping the replaced-heavy-job exception. Do the same at `e2e.yml:295`.
- **Acceptance:** a dry run with results "success" and "abandoned" exits 1.

#### F-108 (P2): `main` has almost no green signal
- **Regression of:** F-017. **Areas:** 48; 10, 31, 40. **Checked by the parent.**
- **Observed:** of the last 100 CI push runs on `main`, 5 succeeded, 17 failed and 76 were cancelled as superseded. No run succeeded between 2026-12-14T12:00Z and 2026-12-20T22:46Z, across 147 merges. The nightly CI run failed or was cancelled on 8 of 8 nights. At least 15 macOS test jobs hung for the default 6 hours; the `test` job has no timeout. Two macOS-only breaks reached `main` in five days, because macOS runs only after merge.
- **Remedy:** a timeout on the `test` job; fix slices for the unfixed flakes; a "last fully green `main` commit" record kept each wake; a green run required on the commit each cut takes; a decision on what macOS runs are for, since it isn't a shipped platform.

#### F-109 (P2): the full 10M bench has never run
- **Continues:** F-005. **Areas:** 19; 18, 40. **Checked by the parent.**
- **Observed:** the only successful Bench 10M run (49721648742) skipped its `size-report (10M)` and `search-bench (10M)` steps. The scheduled run of 2026-12-21 was still queued. The dashboard reads the benchmark runner as "met" on that smoke run. The import pilot's 10M corpus has no file list for 82 % of torrents, while architecture §3's dataset is 10M torrents and 300M files. Rows with no 10M measurement anywhere: typeahead, facets, regex, new-to-searchable, the Insights page, ingest overhead, rollup storage and the worker rows.
- **What is sound:** the pilots' method (dataset, hardware, cache state, concurrency and repetitions are all recorded).
- **Remedy:** one full bench dispatch on `main` in a window between pilot entries, filed as a rehearsal. Correct the dashboard text.

#### F-110 (P2): release-qualification procedures are unstarted or unrehearsed
- **Continues:** F-004. **Areas:** 40; 41, 25, 10.
- **Observed:** M8-CI, M8-CHAOS-2 to 4, M8-PERF-2 and X-aud-soak-screen-main are ready and not started. The soak screen failed on all 10 release-branch pushes it completed and has never run on `main`. The last soaked build is rc.4 (2026-11-06); about 900 pull requests have merged since. No host gate is rehearsed before the cut, and the plan's own note says a failed soak "costs a new rc and a rerun". The nightly real-backend suite has 1 of the 7 consecutive green nights its acceptance needs.
- **Remedy:** start X-aud-soak-screen-main and M8-CI. Use F-102's 24-hour run as the Linux soak rehearsal. Add the bitmagnet rehearsal the run sheet recommends. Have the owner dry-run the Windows runbook once on a `main` build. Write the release-candidate run sheets for the Linux soak and the crawler gate from the rehearsal.

#### F-111 (P2): three bitmagnet scorecard rows have no method
- **Continues:** F-005. **Areas:** 03; 43, 51, 58. **Checked by the parent.**
- **Observed:** owner decision D13 B gates every scorecard row except crawl rate. The run sheet leaves out "the worst hour, discovery to searchable, and memory and CPU per stored torrent at the crawl rate" (`vs-bitmagnet-runsheet.md:63`). No slice covers them. Worst hour is a crawl-rate measure, and "per stored torrent" divides by the count stored, so the exempted row comes back through both. The sheet has no CPU-steal guard. Its latency row measures keyword search only.
- **What is sound:** the turn order, the shared corpus, cold caches, and the rule that compares Lodestar's worse turn with bitmagnet's better one.
- **Owner question:** rate-normalise those rows and report worst hour ungated, or drop them from the gate and publish them.

#### F-112 (P2): the 50M import's place in the plan is unsettled
- **Areas:** 58; 19, 21, 43, 51, 53. **Checked by the parent.**
- **Observed:** G-v1's note says that if the 50M import runs before 1.0, it and its approval "go back into these deps". It is running, and they are not there. The dashboard shows G-import-50M "done" because #1545, which only added the run sheet, carries the gate's id. At 46.76M torrents the run missed three lines: index size 658.6 B a torrent against 560 B, 403.9 torrents a second against 2,000, and a first cold search that answered 503. Fix slices exist for each.
- **Owner question:** does it gate 1.0, or stay 1.0.x with the user-visible fixes on the cut? Recommended: 1.0.x.

#### F-113 (P2): 1.0 as planned has no optional source a user can turn on
- **Areas:** 56; 01, 02, 13, 50, 51. **Checked by the parent.**
- **Observed:** the frozen 1.0 scope begins "Everything merged today: search, storage, UI, sources and plug-ins…". The server registers four plug-ins. The consent gate refuses two of them: `consent_text_approved` returns false for the External and Account classes (`crates/pipeline/src/control.rs:649-654`). The other 19 plug-in manifests are library code. The two slices that open the gate are ready, their conditions met about 2026-11-13, and they are on no cut. The guide sends users to a Prowlarr source that refuses (`docs/user/08-add-companions.md:361`, `:451`), and the companions screen offers Prowlarr and FlareSolverr.
- **What is right:** the product is honest where it matters. The Legal Notice says what this version has, and a test pins it.
- **Owner question:** put the two slices on the cut, or ship without and correct chapter 8 and hide the two companions.

#### F-114 (P2): Search hides the library during a recheck and doesn't say so
- **Areas:** 11; 13, 16, 56. **Checked by the parent.**
- **Observed:** a filter change that sets the core gate makes Search and Browse serve only torrents the re-judge has passed. The search response has two notices, `AdultHidden` and `FieldsIncomplete` (`crates/api/src/dto/search.rs:457-465`). The explanation exists only in Insights. No search, shell or filters message mentions the recheck, and neither does the guide.
- **Impact:** after one click in Filters, searches that worked a minute ago return nothing. The likeliest reading is data loss. Hiding until rechecked is correct; the silence is the defect.
- **Remedy:** a third search notice above results and on the empty state, one sentence in the four confirm flows, a guide paragraph.

### 5.2 P3 and P4

| Id | Sev. | Finding | Disposition |
|---|---|---|---|
| F-115 | P3 | Plan files, runner records and the owner-decision record are five to ten days behind `main` (section 5.4) | Fix now |
| F-116 | P3 | Conditions the cut depends on are not in the plan: seven green e2e nights, three host conditions, one audit slice delivered under another id | Fix now |
| F-117 | P3 | The security review tables still read "held" for merged fixes; six ids name no slice | Before the security release |
| F-118 | P3 | `release.yml` never runs the Unraid pin check, so F-020's fix isn't enforced at a tag | Before the first tag |
| F-119 | P3 | Linux arm64 ships and is documented as supported; no CI job runs the binary | Before the 1.0 cut |
| F-120 | P3 | Nothing watches the web UI's dependencies for advisories | Before the 1.0 cut |
| F-121 | P3 | In-app help links point at `blob/main` | Before the 1.0 cut |
| F-122 | P3 | No qualified legal review exists, and scope has grown since the owner set that aside (§2.38) | Owner decision before v1.0.0 |
| F-123 | P3 | The filter's re-judge state is about 27 settings keys across five crates; six fixes in ten days | Late 1.0 or 1.0.x |
| F-124 | P3 | Architecture §7 (write model) and §13 (crate list) no longer describe the code | Docs before 1.0 |
| F-125 | P3 | A failed notification shows only in the log; six Serve KPIs are fixed at "not available" | Before the cut if cheap |
| F-126 | P3 | 32 Chinese strings in Sources are English, including the purge confirmations | Before the 1.0 cut |
| F-127 | P3 | `discovered:` uses a UTC day while `time:` uses the local zone; the reference is stale | Doc fix before the cut |
| F-128 | P3 | Search 503 refusals aren't counted; nothing checks `/metrics` against `docs/metrics.md` | Before release |
| F-129 | P3 | Three confirmed fixed-sleep or wall-clock tests remain | Planned |
| F-130 | P3 | The restore drill has no backup-under-ingest or damaged-copy case | Before release |
| F-131 | P3 | Held security finding (surface: repository governance) | Held |
| F-132 | P3 | Held security finding (surface: CI guard) | Held |
| F-133 | P4 | Three pieces of misleading copy: the timeout advice, the size echo, "Stremio" | When convenient |
| F-134 | P4 | Three ranking features are "not built yet" with no recorded deferral | Record the decision |
| F-135 | P4 | 1,272 branches and three stale pull requests, which only the owner can clear | When convenient |
| F-136 | P4 | Cargo sources are clean but not enforced | Backlog |
| F-137 | P4 | No early warning for a filling disk | Backlog |

### 5.3 Status of the 2026-12-12 findings

| Status | Count | Findings |
|---|---:|---|
| Fixed and verified | 9 | F-006, F-007, F-008, F-011, F-016, F-018, F-019, F-022, F-024 |
| Fixed, not yet seen in a run | 1 | F-021 (no release run has attested yet) |
| Closed by the owner's deferral to 1.1 | 1 | F-009 |
| Partly fixed | 7 | F-004 (→ F-110), F-005 (→ F-109, F-111), F-013, F-014 (→ F-115, F-124), F-015, F-020 (→ F-118), F-023 (→ F-127) |
| Regressed | 1 | F-017 (→ F-108) |
| Open | 6 | F-001 (→ F-101, F-102), F-002 (→ F-103), F-003 (owner-only), F-010 (X-aud-read-pool), F-012 (1.1), F-025 (X-coldstart-walk) |
| Open, no slice | 7 | F-026 to F-032 |

Notes:
- **F-007:** the backups row and the restore drill are fixed; scheduled backups moved to 1.1 by the owner. F-130 is the residue.
- **F-016:** delivered by #1534 under another slice id; X-aud-fuzz-corpus still reads "ready" (F-116).
- **F-003 (held, P1):** open and owner-only. It was first asked 39 days before this audit.
- **F-012:** has grown. `actor.rs` is now in 40 slices' `owns`, and the switch set is on the 1.0 path through F-101.

### 5.4 F-115, itemised

One records pull request and one `state.json` update cover these.

| Where | What is wrong |
|---|---|
| `runner/slices.yaml` | About 70 merged slice ids have no entry. Three slot slices and five open-PR slices aren't listed (the dashboard's own warnings) |
| `runner/slices.yaml` CR-R1 | Reads "ready" after the owner stopped round 1 |
| `runner/dashboard.yaml` `state_override` | X-sec-cr-cmp06 isn't there. Its `status: done_elsewhere` keys in `slices.yaml` aren't read, so it counts against the 1.0 cut and the security gate |
| `runner/dashboard.yaml` gates and roadmap | G-import-50M reads "done". Steps `tag`, `crr1`, `crreh`, `crtune`, `unhold` and `v06` describe states that no longer apply. The benchmark runner reads "met" on a smoke run |
| `runner/dashboard.yaml` notes | Dated 2026-12-12T07:30Z. Line 2596 is an unquoted scalar containing ` #811`, so the note renders cut off at "merged as" |
| `runner/dashboard.yaml` `owner_queue` | Item 51 names a branch that no longer exists |
| `docs/owner-decisions.md` | Nothing after §2.119 (2026-12-16). The 2026-12-20 decision that Duet's builder merges its own pull requests loosens §2.22 and is recorded only in a decisions file and `CLAUDE.md`. §2.110 says four slots; six run |
| `docs/build-plan.md` | §0.0 is dated 2026-12-12 and says round 1 "is under way". §0.1 says store V14, search schema 7 and 588 slices; `main` is at V26 and schema 9. §0.9 starts with v0.5.2 |
| `docs/handoff.md:5` | "last brought up to date 2026-11-12" |
| `runner/README.md:23` | Says only `ci-ok` is required; the ruleset requires `ci-ok`, `web-ok`, `e2e-ok` and `runner-guard` |
| `runner-state` `state.json` | `migration_order`, `next_pick`, `queue_note`, `orchestration`, `pause`, `builder`, `plan_ref` and `main_health` are stale |

## 6. Conclusions by area

Findings are referenced, not repeated. `AUDIT_COVERAGE.csv` has the evidence and the remaining verification for each area.

**Tier 1, foundations (01 to 10)**
- **01, 02 requirements and scope:** complete and frozen. One gap between the scope sentence and what a user can turn on (F-113).
- **03 competitive:** the bitmagnet run sheet's design is sound for the rows it covers; three rows have no method (F-111).
- **04, 05 architecture and stack:** one composition root, no dependency cycles, clean layering. Documentation drift only (F-124).
- **06 data:** migrations, snapshots, the reindex log and retention are sound. The filter's re-judge state is the weak spot (F-123).
- **07 security:** all eight surface reviews are done and 141 of 152 fix slices are merged. The open risk is sequencing and release, not code (F-103, F-105).
- **08, 09 protocols and algorithms:** explicit limits on every untrusted input; the crawler's limit is lookup service. No material findings.
- **10 testing:** strong at unit, property and fuzz level. The merge gate and `main`'s signal are the problems (F-107, F-108).

**Tier 2, product (11 to 17)**
- **11, 13, 16 UX and interoperability:** one silent state that reads as data loss (F-114); notification failures invisible (F-125).
- **12 accessibility:** automated coverage is broad. No manual screen-reader, zoom or forced-colours pass is recorded. No findings.
- **14 business logic:** every identifier in the relevance reference resolves in code. Day-boundary inconsistency (F-127).
- **15 defaults:** safe. The crawler's defaults are F-101.
- **17 localisation:** exact key parity; 32 untranslated strings (F-126).

**Tier 3, performance and reliability (18 to 26)**
- **18, 19 performance and scale:** good evidence at 1M and 10M on one corpus; the synthetic 10M bench and the 50M lines are open (F-109, F-112).
- **20, 22 resources and caching:** bounded and yielding. No material findings.
- **23, 24, 25 storage, edge cases, recovery:** disk-full handling exists at each layer. Chaos parts 2 to 4 are unbuilt (F-110).
- **26 backup:** one restore drill; two cases missing (F-130).

**Tier 4, engineering (27 to 32)**
- **27, 28 code and maintainability:** sound, with debt concentrated in a few 7k-to-10k-line files and the filter state (F-123).
- **29 supply chain:** strong for Rust; npm unwatched (F-120).
- **30 configuration:** fails closed. No material findings.
- **31, 32 governance and documentation:** a mature process whose records fell behind (F-115), and a merge check with a hole (F-107).

**Tier 5, delivery (33 to 40)**
- **33, 34 platforms and packaging:** arm64 never run (F-119); the Unraid pin check not enforced at a tag (F-118).
- **36 updates:** the v0.5.1 upgrade test is on `main`. The security release is the finding (F-103, F-104).
- **37 operations:** no material findings.
- **38 cost:** the AWS budget is within its cap, about a third used. EC2 inventory was not readable.
- **39 legal:** engineering controls are good; an owner reconfirmation is due (F-122).
- **40 release qualification:** gates are defined; few are rehearsed (F-101, F-109, F-110).

**Tiers 6 to 8, whole-system and remaining work (41 to 58)**
- **43, 45, 51 traceability and drift:** F-115, F-116, F-124.
- **52, 54, 57, 58 sequencing and roadmap:** F-101, F-103, F-106. Section 8 gives the shortest path.
- **53 feasibility:** the crawler gate is the one item with an unknown outcome (F-101, F-102).
- **55 temporary code:** very few markers; the crawler switches are the material case (F-101).

## 7. Cross-domain synthesis

**Common root cause.** Four reviewers reached the same place from four directions. After round 1 ended without a verdict (2026-12-15) and the 50M pilot started (2026-12-17), the plan was not redrawn. Records stopped at r62, the ready list kept offering whatever was easiest to pick, and the pilot produced a steady stream of easy follow-ups. F-101, F-103, F-105, F-106, F-112, F-115 and F-116 are all symptoms of that.

**Agreement between reviewers.** The crawler dead end was found independently by three reviewers, the idle security release by three, the slot allocation by three, and the `ci-ok` defect by two.

**Disagreement resolved.**
- **Severity of the security release:** one reviewer rated it P1, two P2. It is P1 here: it continues a P1 finding, the remedy is already paid for, and the notice is public.
- **Count of open dependencies of the 1.0 cut:** 14, not 16 (see F-106).

**Trade-offs in the remedies.**
- **Security release now, or after the six important fixes (F-105)?** The release's own soak and owner steps take days, so most of the six can land first at no cost to its date. It doesn't wait for them (§2.107, as the runner pointed out).
- **Cut first, or crawler defaults first (F-101)?** §2.107 freed the cut from round 1 to save time. It did not foresee a cut with no defaults chosen. Measuring once before the cut costs about 26 hours of host time and removes the largest source of repeated gates.
- **Does 50M gate 1.0 (F-112)?** Gating adds a gate whose first passes found three defects. Not gating leaves four slots on 1.0.x work. The recommendation is not to gate, and to keep the user-visible fixes.

**Leave these alone.** They were checked and are sound:
- migrations V1 to V26, the snapshot-before-migrate path and its space check;
- the reindex log's prune floor, reader watermarks and start-time guard;
- the private-infohash rule (a private key makes no public lookup; six tests name it);
- the explicit limits on every untrusted input, and the fuzz and property portfolio;
- bounded queues, yielding background jobs and search load-shedding;
- configuration that denies unknown fields and records which layer set each value;
- the Legal Notice fact tests;
- the import pilots' method and the bitmagnet run sheet's design;
- the release provenance work (#1625, #1632);
- the unsafe-code policy: six blocks, all on the guard list.

**No rewrite is recommended.** The largest code change proposed is one slice (F-123).

## 8. Shortest credible path to 1.0

`REMEDIATION_ROADMAP.md` has the work packages. In order:

1. **Green `main` and a truthful merge check** (F-107, F-108).
2. **One records pull request** so the plan can be read (F-115, F-116, F-117).
3. **The security release** (F-103, F-104, F-118), with the owner's steps in one sitting.
4. **Slots onto the cuts' dependencies**, the held fixes first (F-105, F-106).
5. **Four owner questions, asked together** (F-101, F-111, F-112, F-113; answered on 2026-12-22, section 11.2), plus the legal reconfirmation (F-122).
6. **The crawler plan record, the steal screen and the 24-hour qualifying run**, then the defaults (F-101, F-102). This is the longest pole and the only one with an unknown outcome.
7. **Rehearsals before the cut:** the full 10M bench, the Linux soak (shared with step 6), the bitmagnet rehearsal, the Windows dry run (F-109, F-110).
8. **The 1.0 cut**, with F-114, F-119, F-120, F-121, F-126 and F-127's doc line in it.
9. **The 14 gates on the release candidate**, then the owner's tag.

**Keep off the critical path:** the 50M import and what it finds, unless the owner makes it a gate; further crawler arms; remote-worker rate.

**Already deferred to 1.1, no change proposed:** the low-resource mode, scheduled backups, the off and all file-index modes, the unstarted v0.7 tails, v0.8.

No dates are estimated. The plan's own dated estimates are withdrawn until the crawler path is redrawn.

## 9. Requirements and release gates

| Gate | State at this baseline | Blocking findings |
|---|---|---|
| R-sec-cut (security release) | Ready, not started | F-103, F-104, F-118; F-108 for the commit it takes |
| R-v1-cut (1.0 release candidate) | Waiting on 14 slices with no pull request | F-105, F-106; F-101 (the owner agreed on 2026-12-22 that the defaults come first) |
| G-v1-ci | Not run | F-107, F-108; M8-CI unstarted |
| G-v1-relevance | Not run | No run sheet for the held-out run; F-134 |
| G-v1-10m | Not run | F-109 |
| G-v1-crawler | Not run; path blocked | F-101, F-102 |
| G-v1-windows | Not run | Host not named (F-116) |
| G-v1-soak-linux | Not run | F-110 |
| G-v1-chaos | Part 1 merged | M8-CHAOS-2 to 4 unstarted |
| G-v1-audits | Audits done once; re-run on the release candidate | None new |
| G-v1-security | Reviews done; delta review on the release candidate | F-105, F-117 |
| G-v1-design | Early part done | M8-DR unstarted |
| G-v1-ui | Nightly only | None new |
| G-v1-vs-bitmagnet | Not run | F-111 |
| G-m6 | Not run | Owner's manual Windows install on the release candidate |
| G-import (1M, 10M) | Passed on one corpus | F-109 for what it does and doesn't show |
| G-import-50M | In flight; shown "done" in error | F-112 |

## 10. Verification record

**Local tests (2026-12-22, revision `21a5b2c9`, debug profile, one invocation at a time)**

| Command | Exit | Passed | Failed | Ignored |
|---|---|---:|---:|---:|
| `cargo test -p lodestar-bencode` | 0 | 30 | 0 | 0 |
| `cargo test -p lodestar-metainfo` | 0 | 90 | 0 | 0 |
| `cargo test -p lodestar-release-parser` | 0 | 15 | 0 | 0 |
| `cargo test -p lodestar-filter` | 0 | 512 | 0 | 10 |
| `cargo test -p lodestar-store` | 0 | 877 | 0 | 14 |
| `cargo test -p lodestar-search` | Stopped by the audit | – | – | – |

- **Total:** 1,524 passed, 0 failed, 24 ignored. The ignored tests are labelled measurements or long runs.
- **The search run was stopped, not failed:** its test build took `target/` past the audit's disk guide before any test ran.
- **Not run:** the workspace as a whole, clippy, the web checks, Playwright, benchmarks.

**CI evidence read (GitHub REST, read-only)**
- The last 300 CI runs on `main`, the jobs and logs of the failed ones, and 120 failed pull-request runs.
- The run history of the e2e, fuzz-nightly, soak-screen, Bench 10M, companions-smoke, freshness and release workflows.
- The parent re-read the counts for F-107, F-108 and F-109 directly.

**Other reads**
- The AWS budget for the test account: within its cap, about a third used.
- The rulesets API for the `main` and release-branch rulesets.

**Observations versus forecasts:** every "likely" in F-101 and F-102 is a forecast from the accepted 12.3-a-minute baseline and the plan's own arithmetic. Round 1's rates would sharpen it and were not available.

## 11. Outstanding decisions, the runner's response and residual risks

### 11.1 What happened after the baseline (2026-12-22T02:55Z to 03:02Z)

The findings went to the build runner as numbered steps at about 02:50Z. This is what its session shows it did. None of it is this audit's work, and none of it had merged when this report was written.

**The runner checked the main claims itself** against `main` and GitHub before accepting them: F-107, the security release's dependencies and notes, the crawler switch defaults, CR-COMB and CR-R1, the consent gate and the six held slices. It reported that all hold as written.

**Its answers to the audit's four questions**

| Question | Answer |
|---|---|
| What holds the security release? | Nothing. It became ready on 2026-12-17 and nobody picked it up. "Report it as missed, not blocked." `main` also needs a fully green run first |
| What is the route for the crawler defaults? | None is recorded. The runner holds no round-1 rates; the owner keeps the round's reports |
| Does 50M gate 1.0? | Not settled at the time; put to the owner (below) |
| Who decided the slot changes? | The owner: six slots (2026-12-19), Duet's builder merging its own pull requests and taking slots as slices finish (2026-12-20), the slots back with the runner (2026-12-22T01:49Z). Records PR r63 writes them into `docs/owner-decisions.md` |

**What it did with the findings**

| Finding | Runner's response |
|---|---|
| F-107 | Accepted. Slice X-ci-ok-allowlist started at 02:57Z; it also covers `e2e.yml` and the `test` job's timeout from F-108. Until it merges, the runner reads every job's own result before a merge |
| F-103, F-104 | Accepted. The security release takes the next free slot. The owner's steps go into one sitting. The notice is replaced, not removed, and stays until 1.0. Step 1 of the preparation is the check of which findings reach v0.5.1, which has no record of having been done |
| F-105 | Accepted. One slot stays on the held chain; the runner is locating the held detail first. CLUSTER-06 gets verified against `main`, then goes to the owner to close or is built. The proposal to ask whether the release waits was declined (§2.107 answers it) |
| F-106 | Accepted. M8-CHAOS-2 started at 02:39Z. Then M8-DR, M8-CI, X-aud-soak-screen-main, M8-CHAOS-3 and -4, M8-PERF-2, M8-DOC-3a. Fill work waits behind them |
| F-101, F-102 | Accepted, with one change: the 24-hour run goes on the physical test machine, not a VM |
| F-108 (rest), F-109, F-110, F-114, F-118 | Accepted. The full 10M bench runs when the test machine is free |
| F-115, F-116, F-117 | Accepted into records PR r63, in preparation at 03:00Z |
| F-119 to F-121, F-123 to F-130 | Accepted as small slices or docs, after the cuts' dependencies |
| F-131, F-132 | Accepted. Parts were acted on at once; the rest joins the owner's sitting for the security release |
| F-122 | To be raised with the owner once this report is final |
| F-133 to F-137 | No response yet |

### 11.2 Decisions for the owner

The runner put four of these to the owner at 02:57Z with its recommendations. Its session records the owner's reply at 02:58Z: "Go with all four." The answers below are as the runner recorded them; r63 will write them into `docs/owner-decisions.md`.

| # | Question | Status at 2026-12-22T03:02Z | Finding |
|---|---|---|---|
| 1 | Should 1.0's crawler defaults be the faster set, chosen and measured once before the cut? | **Answered: yes.** A 24-hour test on the test machine before the cut, after its current run | F-101, F-102 |
| 2 | Does the 50M import gate 1.0? | **Answered: no.** Anything a user would notice still gets fixed first | F-112 |
| 3 | Are Prowlarr and Jackett sources in 1.0? | **Answered: yes.** The two slices start as slots free | F-113 |
| 4 | Bitmagnet scorecard: what happens to the three live-crawl rows? | **Answered:** published, and 1.0 doesn't depend on them | F-111 |
| 5 | Your steps for the security release: branch and tag, version, the 24 h soak, the draft advisories (items 20, 38, 54), items 64 and 71, and the owner-only part of F-131 | **Open.** The runner is preparing one sitting | F-103, F-131 |
| 6 | Confirm or revisit §2.38 (no qualified legal review) for 1.0 | **Open.** Not yet asked | F-122 |
| 7 | The runner's request of 02:57Z to pass a note to Duet, so it can get the held detail for the six important fixes | **Open.** Those fixes can't start without the detail | F-105 |

**A note on question 3.** The owner's answer as recorded names Prowlarr and Jackett. F-113 also covers the torrent cache and identification, which sit behind the same consent gate. Whether those are in 1.0 should be stated in r63.

### 11.3 Residual risks

- **The crawler gate may not be reachable at Balanced.** The plan's own arithmetic says so; Aggressive is authorized and unmeasured. The test-machine run settles it.
- **A physical machine removes CPU steal, and it changes the host of record.** The gate was defined on the experiment host (§2.85 D2). r63 should say which host's result judges G-v1-crawler.
- **Code merged after each security review's head** has per-PR review only until the delta review on the release candidate.
- **The six open important findings' detail** was not available to this audit, so their impact is rated from their severity word and surface only. The runner didn't hold it either at 02:57Z.
- **Whether any open finding reaches v0.5.1** is not evidenced (the prior audit's F-002).
- **Nothing in this audit was observed in a running build.**

## 12. Final independent review and conclusion

- **Reviewers:** four specialist reviewers (A product and plan, B architecture and data, C performance and reliability, D security and delivery) and the parent. All share one model family, so independence is procedural.
- **Checked directly by the parent** against source, plan files or GitHub: F-101, F-103, F-104, F-106 (the dependency list, which it corrected), F-107, F-108, F-109, F-111, F-112, F-113, F-114 and F-118. That is both P1 findings and nine of the twelve P2.
- **Rest on a reviewer's reading, sampled or not re-checked:** F-102, F-105 and F-110 among the P2 (round 1's data and the held detail were not available), and every P3 and P4 except F-118. Within F-115, the count of about 70 missing slice ids is one reviewer's and was not recounted.
- **Checked by the runner as well:** F-101, F-103, F-105, F-107 and F-113 (section 11.1).
- **No separate reciprocal round was run.** Every P1 and most P2 findings were reached independently by two or three reviewers, and the parent's re-check stood in for the round. It found one reviewer error (the dependency count in F-106), corrected here.
- **Duplicates removed:** 48 reviewer findings became 37.
- **Remaining P1:** F-101 and F-103, plus the prior audit's F-003 (held, owner-only).
- **Audit coverage:** complete, with 16 partial reviews disclosed.
- **Project state:** pre-release; the 1.0 cut waits on 14 unstarted slices and one unproven gate.
- **Release assessment:** 1.0 not ready, as expected. The security release can be prepared now.
- **Remediation:** not implemented by this audit. The plan changes were sent to the build runner on 2026-12-22 as numbered steps; it accepted all but one and had started on them by 03:00Z (section 11).
- **Changes made by the audit:** none to the application. This folder only.

## 13. Visual audit (added 2026-12-22)

The owner then asked for a full visual audit of every screen, menu and layer, judged against the `ui-design-skills` with Lodestar 1 as inspiration. It is a separate record in this folder:

- `VISUAL_AUDIT.md`: 125 findings (3 blocking, 37 important, 66 polish, 19 notes), 22 opportunities, proposed plan changes and the owner's decisions.
- `VISUAL_FINDINGS.csv`: the same findings as a list.
- `visual-scripts/`: the capture scripts.

Its three blocking findings are all on Search (the results list, a clipped row on phones, a clipped row with the "Suspect seeders" badge). They bear on the `G-v1-design` gate, which needs no blocking design findings. They do not change this report's 58-area coverage or its findings F-101 to F-137.
