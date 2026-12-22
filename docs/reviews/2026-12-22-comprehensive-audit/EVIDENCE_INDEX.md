# Evidence index

**Revision:** `21a5b2c9d27d04eaa79b3902cf371e6b0815771c` (`main`, merge of #1632, 2026-12-22T02:12Z)
**Audit date:** 2026-12-22 (UTC)
**Environment:** cloud container, Linux, 4 vCPU, 15 GB RAM, cargo 1.100.1, node 22.24. The clone is shallow (332 commits).

**Rules for this index**
- It holds no secrets and no detail of a held security finding. Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5).
- Paths are relative to the repository root. `path:line` refers to the revision above.
- The reviewers' working reports are not published. Their findings are merged into `FINDINGS.csv`.

**Evidence classes**
- **E1:** observed by running something or reading a live system (a test run, a CI run, an API).
- **E2:** read in source, configuration or a workflow file.
- **E3:** read in a project document or record.
- **E5:** inference or forecast.

**"Parent"** in the last column means the lead auditor re-read the source itself. Everything else rests on one or more reviewers' reading.

| ID | Class | Source | What it shows | Result / limitation |
|---|---|---|---|---|
| E-001 | E2 | `git status`, `git rev-parse HEAD`, `git log` | Baseline revision; the tree was clean at the start and the only change is this folder | Shallow history |
| E-002 | E1, E3 | Status connector (`plan_meta`, `plan_notes`, `plan_gates`, `plan_owner`, `plan_road`, `plan_crawler`, `plan_nodes`; built 2026-12-22T02:16Z); `runner/slices.yaml`; `runner/dashboard.yaml` | Slice and gate state; the 14 open dependencies of R-v1-cut; the connector's own warnings; dashboard notes dated 2026-12-12T07:30Z | The connector derives state from pull-request titles and branches. Parent (the node dump of 1,401 nodes was read locally) |
| E-003 | E1 | `state.json` on branch `runner-state` (updated 2026-12-22T02:06Z); the runner session's status | The six slots and what each held; stale keys | Slots changed after the baseline (report section 11.1) |
| E-010 | E2 | `crates/lodestar/src/config.rs:316-329`; `crates/sources/src/pool.rs:1573` | All 12 crawler switches default off; the fresh band is built only with coordinated admission | Parent |
| E-011 | E2 | `runner/slices.yaml:752` (CR-COMB), `:757` (CR-R1), `:792` (G-v06-crawler), `:1376` (R-v1-cut), `:1630` (R-sec-cut), `:1632` (G-v1-crawler), `:1641` (G-v1) | CR-COMB depends on CR-R1; R-v1-cut has 173 dependencies and doesn't list CR-COMB; G-v1's note on the 50M import | Parent |
| E-012 | E3 | `docs/owner-decisions.md` §2.107, §2.112, §2.115; `docs/decisions/` runner records r57, r58, r59, r62 | Round 1 stopped unjudged (CPU steal p95 about 6.5 % against 5 %); the latency split; the defaults question left to "the next plan record" three times | No record after r62 at the baseline |
| E-013 | E3 | `docs/plan/2026-11-27-revised-path-to-100.md`; `docs/reviews/2026-11-20-path-to-100-review.md`; the CR-0 ledger | Baseline 12.3 stored a minute; lookup service is the limit (about 30 of 32 slots busy, about 24 s each); a 6-hour screen at 97.35 gross a minute, non-qualifying | Round 1's per-arm rates are kept off the repository and were not read |
| E-020 | E1 | GitHub REST: the pull request behind each of R-sec-cut's 35 dependencies | All merged; the last (#1535) at 2026-12-17T17:37:11Z. #1299 closed unmerged, replaced by #1303 | Parent |
| E-021 | E2 | `README.md:16`; `docs/user/02-*.md:6` | The public security notice of 2026-12-12; the advice to pin `0.5.1` | Parent |
| E-022 | E3 | `docs/security/v1/README.md` and the eight review reports | 141 of 152 fix slices merged; tables that still read "held" for merged fixes; six ids that name no slice; "'Important' never means 'may wait'" (§3) | Finding detail is held and was not available to the audit |
| E-023 | E1 | GitHub REST: rulesets, repository settings, branches, open pull requests | Required checks are `ci-ok`, `web-ok`, `e2e-ok` and `runner-guard`; 1,272 branches; open pull requests #632, #920, #1231 | Environment protection rules, runner lists and the fork-approval setting could not be read (refused to a session) |
| E-030 | E1, E2 | `.github/workflows/ci.yml:1236-1304` (job `ci-ok`); CI runs 50908190588 and 50921062231 on `main`; `e2e.yml:295` | The check fails only on "failure" or "cancelled"; both runs had a failed test shard, a `test` result of "abandoned" and a green `ci-ok` | Parent. No pull-request case found in 120 failed runs sampled |
| E-031 | E1 | GitHub REST: the last 300 CI push runs on `main` | Last 100: 5 success, 17 failure, 76 cancelled, 2 not finished. No success between 2026-12-14T12:00Z and 2026-12-20T22:46Z (147 merges) | Parent (the last 100) |
| E-032 | E1 | Run histories of the nightly CI, e2e (real backend), fuzz-nightly, soak-screen, companions-smoke and freshness workflows | Nightly CI failed or cancelled 8 of 8 nights; soak-screen failed on all 10 release-branch pushes it completed and never ran on `main`; 1 of 7 green e2e nights; macOS test jobs hung for 6 hours | The flake list is one reviewer's reading of job logs |
| E-033 | E1 | Bench 10M workflow runs 49721648742, 49371839420, 50782368521 | The only successful run skipped `size-report (10M)` and `search-bench (10M)`; one failed; one queued since 2026-12-21T10:39Z | Parent |
| E-034 | E3 | Import pilot reports and decisions: `docs/decisions/2026-12-20-X-cold-search-503.md`, `2026-12-21-X-import-throughput.md`; pull request #1633's description | 1M and 10M passed on one corpus (82 % of torrents without a file list); 50M at 46.76M torrents: 658.6 B a torrent against 560 B, 403.9 a second against 2,000, a cold 503 | Project records, not re-measured |
| E-035 | E1 | `cargo test -p` on `lodestar-bencode`, `-metainfo`, `-release-parser`, `-filter`, `-store` | 1,524 passed, 0 failed, 24 ignored | `lodestar-search` stopped for disk before any test ran. No workspace run, no clippy |
| E-040 | E2 | `crates/pipeline/src/control.rs:649-654`; `crates/lodestar/src/services.rs` (plug-in registration); `docs/user/08-add-companions.md:361`, `:451` | The consent gate refuses the External and Account classes; four plug-ins registered, two refused; the guide points at a source that refuses | Parent (the gate). Static only |
| E-041 | E2 | `crates/api/src/dto/search.rs:457-465`; `web/src/lib/features/**/messages/en.json` | `SearchNotice` has `AdultHidden` and `FieldsIncomplete` only; no search, shell or filters message mentions the recheck; the timeout copy | Parent. Not seen in a running build |
| E-042 | E3 | `docs/soak/runsheets/vs-bitmagnet-runsheet.md` (line 63) | Three scorecard rows are left out of the sheet; no CPU-steal guard; latency row is keyword search only | Parent |
| E-043 | E2, E1 | `runner/slices.yaml:1641`; pull request #1545 | G-v1's note; #1545 added only the run sheet, yet carries the gate's id, so the dashboard reads the gate as done | Parent |
| E-044 | E2 | Scan of en and zh message files in 48 folders | 4,990 keys each; 0 missing, extra or mismatched placeholders; 32 zh values identical to English, all in `web/src/lib/features/sources/messages/zh.json` | One reviewer's script |
| E-045 | E2 | `crates/api/src/insights/stages.rs:862-873`; `docs/decisions/2026-12-18-X-notify-dispatch.md` | Six Serve KPIs fixed at `None`; a failed delivery shows only in the log | — |
| E-046 | E2, E3 | `docs/user/` query-language and relevance references against `crates/search` | Every identifier resolves; `discovered:` uses a UTC day; three ranking features marked "not built yet" | Sampled |
| E-050 | E2 | `crates/store/src/schema.rs` (V1 to V26); `crates/store/src/snapshots.rs`; reindex-log decisions | Migrations, snapshot before migrate with a space check, prune floor and start-time guard | Read, plus the store crate's tests in E-035 |
| E-051 | E2, E3 | `docs/architecture.md` §7 and §13 against `crates/` | The write model and crate list (27 crates) no longer match the document | — |
| E-052 | E2 | `crates/store/src/filter.rs` and the settings keys used by the core re-judge across five crates | About 27 keys; six fixes in ten days | Count is one reviewer's |
| E-053 | E2 | `Cargo.toml` workspace and crate dependency graph | No cycles; one composition root; file sizes of the largest modules | — |
| E-060 | E2 | `.github/workflows/release.yml`; `.github/workflows/ci.yml:969`; `packaging/unraid/validate.py` | The pin check is called once, in CI, without `--release`; never in `release.yml` | Parent |
| E-061 | E1, E2 | `.github/workflows/*.yml`; GitHub REST `dependabot/alerts` (403, disabled) | No `npm audit` step, no Dependabot configuration for `web/` | — |
| E-062 | E2 | `web/src/lib/features/wizard/guide.ts:4`; `settings/overview/logic.ts:234`; `insights/overview/Exceptions.svelte:23` | Help links built on `blob/main` | — |
| E-063 | E3 | `docs/owner-decisions.md` §2.38; the Legal Notice and its fact tests | No qualified legal review; scope has grown since the owner set it aside | A legal judgement is outside the audit |
| E-064 | E2 | `.github/workflows/release.yml:881`, `:950`, `:1593`; the CI matrix | arm64 is cross-built and published; only `smoke (linux/amd64)` runs a binary | — |
| E-065 | E2 | `deny.toml`; `Cargo.lock`; `.github/workflows/ci.yml:1009-1012` | All crates from crates.io, `--locked` everywhere; no `[sources]` table and only `check advisories` runs | — |
| E-066 | E2 | `crates/api/src/search.rs` (search gate); `crates/api/src/insights.rs:1812-1819`; `docs/metrics.md` | One 8-slot gate answers 503 with no counter; three health conditions and none for low disk; no test compares `/metrics` with the contract | Static only |
| E-067 | E2, E1 | `crates/api/src/jobs.rs:846-859`; `crates/api/tests/upload.rs:627-633`; `crates/store/src/user_data.rs:127`; CI run 49970107849 | Three fixed-sleep or wall-clock tests; the first has failed on `main` | A sample, not a census |
| E-068 | E2 | `crates/lodestar/tests/backup_restore.rs`; `crates/lodestar/src/cli/backup.rs` | One restore test on a 6-torrent fixture with no ingest running; no checksum manifest or verify command | Not run locally |
| E-069 | E2 | Keyboard and axe e2e specs; component scan | Accessibility mechanics present | No manual screen-reader, zoom or forced-colours pass |
| E-070 | E1 | AWS Budgets, one read of the test account's budget | Actual and forecast spend within the owner's cap, about a third used | EC2 inventory could not be read (the session's role is denied) |
| E-071 | E2, E3 | `infra/`; fleet limits in the plan | Limits on the cloud test fleet | Not checked against live resources |
| E-080 | — | The four reviewers' working reports | Source of the 48 reviewer findings merged into 37 | Not published |
| E-081 | — | held | Supports F-131 and F-132. Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). | Sent to the build runner by direct message on 2026-12-22 |
| E-090 | E1, E2 | The lead auditor's re-checks listed in the report's section 12 | Both P1 findings and nine P2 findings confirmed; one reviewer error corrected (F-106) | — |
| E-091 | E1 | The build runner's session, 2026-12-22T02:55Z to 03:02Z | Its replies to the audit, the slices it started, and the owner's answers as it recorded them (report section 11) | Read from another session's transcript; nothing had merged |
