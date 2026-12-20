# Lodestar v2: comprehensive audit, final report

**Revision:** `main` @ `963f4fa86db8b133c2f93832b4f96805e6e371dd` (2026-12-11T21:35Z)
**Audit date:** 2026-12-12 (UTC)
**Framework:** `COMPREHENSIVE_APPLICATION_AUDIT.md` v1.0, 58 areas
**Mode:** audit only. No application code, tests, dependencies, configuration or data were changed by the audit. This folder was published after a hygiene review by the build runner.
**Companion files:** `AUDIT_COVERAGE.csv` (58 rows), `FINDINGS.csv` (32 rows), `EVIDENCE_INDEX.md`, `REMEDIATION_ROADMAP.md`. The audit's working material (specialist reports, scratch files) is not published.

**Security disclosure:** a security finding whose fix is not in a published release carries only its id, severity and surface here. Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). No new blocking or important code-level security flaw was found.

---

## 1. Executive summary
**Project and stage:**
- **What it is:** Lodestar v2 is a self-hosted DHT crawler and torrent search engine, shipped as a single Rust binary with an embedded Svelte 5 UI.
- **Releases:** v0.5.1 is public (2026-11-07). By §2.93 the next public release is 1.0.
- **Stage:** active development / pre-release. About 1,076 of 1,245 tracked slices are done. 39 of the 134 dependencies of the 1.0 release-candidate cut are open, and none of the 14 release-candidate gates has run.

**Overall assessment:**
- The engineering foundation is strong and should be kept: data integrity, the API security model, update signing, the supply chain, testing discipline and the decision trail.
- No P0 was found. Three P1 items stand out:
  - **F-001:** the 1.0 path depends entirely on a crawler gate (100 stored/min) that has never been met. The only accepted figure is 12.3/min, and nothing is agreed if it misses. Round 1 had no valid day at the audit's evidence cut-off (r49); the runner reported afterwards that day 1's repeat 2 is valid and day 2 ends about 2026-12-12T16:20Z.
  - **F-002** (P1, surface: release management): security finding. Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5).
  - **F-003** (P1, surface: repository governance): security finding. Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5).
- Beyond those, the risks are about qualification and truthfulness, not code quality:
  - nothing is measured at 10M (F-005);
  - 830 PRs have landed since the last soak (F-004);
  - security reviews are queued behind the crawler gate (F-006);
  - backup/DR is CLI-only (F-007);
  - the UI invites users to turn on inactive features (F-008).

**Most important decisions** (owner; `REMEDIATION_ROADMAP.md` WP-0):
1. **Crawler gate:** agree a decision tree before round-1 repeat 2.
2. **F-002:** owner decision (held).
3. **F-003:** owner action (held).
4. **Notifications and backups:** decide their scope for 1.0.
5. **10M:** get a measurement before the cut.

**Release readiness:** assessed against the 1.0 gates. **Not ready.** That is expected at this stage, not a defect.

## 2. Scope and baseline
- **Baseline:** shallow clone (237 commits); the tree was clean. Rust is about 800k lines (about 361k production, 437k tests) in 27 crates; the web UI about 148k lines; 59 fuzz targets; packaging for Docker, Unraid and Windows; `infra/` for the cloud test fleet.
- **Authority used:** `CLAUDE.md` → `docs/owner-decisions.md` (to §2.103) → `docs/architecture.md` and `docs/decisions/*` (1,097 files) → contract docs → plans. Live plan state came from the status connector, read 2026-12-12T00:02Z.
- **Tools:** cargo 1.97.0 and node 22 on a 4-vCPU / 15 GB cloud container. Read-only `gh api` GETs; a shallow clone of advisory-db.
- **Not done:**
  - no web build, vitest or Playwright run (the npm install would have to go into the tree);
  - no clippy run;
  - no live crawl, soak, clean install or AWS calls;
  - no reads of private advisory detail or of runner-state briefs beyond `state.json`.
- **Baseline test limits:**
  - **Full-workspace run:** blocked by the session's disk allowance. Debug artifacts reached 59 GB and the linker died with SIGBUS. This is an environment limit, not a product failure.
  - **Core-crate run:** a smaller run on 10 core crates replaced it (§10).
  - **CI as evidence:** CI on `main` is used for the rest (E-073).

## 3. Current-state assessment
- **Topology** (§4 of the architecture; observed in `crates/lodestar/src/services.rs`): one process.
  - DHT crawler (`dht`, `utp`) → metadata fetch (`peer-wire`, BEP 9/10, MSE) → content filter (`filter`) → SQLite store (`store`, the source of truth, WAL, one writer) → Tantivy index (`search`) → axum API (`api`) → embedded SPA (`web`).
  - Optional parts: sources and plug-ins, companions (supervised third-party binaries), remote workers (`cluster`), the updater (`update`), integrations (Torznab, *arr, clients).
- **Trust boundaries:**
  - the untrusted DHT and peer network (parsers fuzzed and bounded);
  - LAN users of the web API (session guard, CSRF, setup token);
  - workers (join tokens);
  - companion binaries (checksum and signature checks);
  - update servers (minisign key chain).
- **Implemented and verified by tests:** the v0.5 core, v0.6 sources, companions (CMP-G passed), M5 UI and most of M6 packaging.
- **Partial:** workers (WK-12/13/16, G-chaos), M8 hardening (4 of 8 security reviews), Track Q/U fixes.
- **Planned for 1.1** (§2.93): the v0.7 tails and all of v0.8; the merged Nostr/Lemmy parsers ship switched off.
- **Blocked:** the crawler gate (owner at the box), the M6 manual installs (after the RC), the 10M bench (runner registration).
- **Documented vs observed:** the architecture body has drifted (F-014); current truth is in the decision files.

## 4. Audit coverage summary
**All 58 IDs have a disposition:**
- **Reviewed, findings recorded:** 42.
- **Reviewed, no material findings:** 11 (06, 08, 12, 20, 22, 25, 27, 33, 37, 39, 47).
- **Partially reviewed:** 5 (09, 14, 19, 38, 50).
- **Blocked:** 0.
- **Not applicable:** 0. Area 38 is limited to dev-time cloud cost; area 47 is limited because the code base is greenfield.

**Totals:** 42 + 11 + 5 = 58.

**Owners:** A 15, B 18, C 14, D 10, parent 1 (area 44).

**Audit coverage verdict: complete, with partial reviews disclosed.** This coverage ratio measures the audit, not product quality.


| ID | Area | Owner | Applicability | Maturity | Disposition | Evidence | Findings | Remaining verification |
|---|---|---|---|---|---|---|---|---|
| 01 | Product requirements and functionality | A | Applicable | Requirements thorough; most implemented | Reviewed, findings recorded | E-030;E-031 | F-007;F-008;F-009;F-022 | Owner first-run walkthrough not done (queue 26) |
| 02 | Feature necessity and scope optimization | A | Applicable | Wide scope; owner already moved v0.8 and v0.7 tails to 1.1 (§2.93) | Reviewed, findings recorded | E-002 | F-028 | No usage data pre-release |
| 03 | Competitive analysis and industry best practices | A | Applicable | bitmagnet comparator measured 316.65/min on host of record | Reviewed, findings recorded | E-010;E-011 | F-001;F-005 | Better-than-bitmagnet scorecard not yet run |
| 04 | Overall architecture, topology and design simplicity | B | Applicable | Built; v0.5.1 shipped | Reviewed, findings recorded | E-040;E-041 | F-010;F-014;F-027 | Runtime topology under load not observed |
| 05 | Technology stack and open-source reuse | B | Applicable | Built; 466 locked packages | Reviewed, findings recorded | E-042 | F-029 | None |
| 06 | Data architecture and integrity | B | Applicable | Built | Reviewed, no material findings | E-043 | — | Positive: forward-only snapshot migrations; v1/v2 dedup; watermarked index |
| 07 | Security and privacy | D | Applicable | Strong design; 4 of 8 M8 surface reviews done; 13 held fix slices open | Reviewed, findings recorded | E-050;E-051;E-012 | F-002;F-003;F-006;F-026 | Sampled, not a certification; held detail out of repo |
| 08 | Protocol, standards and ecosystem compatibility | B | Applicable | Built | Reviewed, no material findings | E-044 | — | No interop run against live clients |
| 09 | Algorithmic efficiency and computational complexity | B | Applicable | Built | Partially reviewed | E-045 | F-030 | No crawler profile at 100/min |
| 10 | Testing and quality assurance strategy | C | Applicable | Mature: 9,310 tests, 268 proptest blocks, 59 fuzz targets, 126 Playwright specs | Reviewed, findings recorded | E-060;E-001 | F-016;F-011 | Parent ran core-crate tests only (disk budget) |
| 11 | Human-centric UX/UI design | A | Applicable | Mature; two review rounds; DR-a blockers fixed | Reviewed, findings recorded | E-031 | F-008;F-025 | M8-DR second half pending |
| 12 | Accessibility and inclusive design | A | Applicable | axe in CI across widths and themes; keyboard e2e; reduced motion | Reviewed, no material findings | E-032 | — | Screen reader by emulation only (owner D7) |
| 13 | Feature interoperability and behavioral consistency | A | Applicable | Mostly consistent; several split settings | Reviewed, findings recorded | E-033 | F-008;F-022;F-023;F-024 | None |
| 14 | Business logic and functional accuracy | A | Applicable | Doc-example tests and golden corpora | Partially reviewed | E-034 | F-022;F-023 | Ranking/classify sampled only |
| 15 | Automation and intelligent defaults | A | Applicable | Safe defaults; CR-COMB will change crawler defaults | Reviewed, findings recorded | E-035 | F-009;F-024 | None |
| 16 | User control and error prevention | A | Applicable | Purge previews, Cancel-first dialogs, password on filter weakening | Reviewed, findings recorded | E-036 | F-007 | None |
| 17 | Internationalization and localization | A | Applicable (en + zh; RTL not in scope) | en/zh parity 4,829 keys; CJK bigrams; NFKC | Reviewed, findings recorded | E-037 | F-023;F-031 | zh text quality not judged |
| 18 | Performance, throughput and responsiveness | C | Applicable | 200k gates pass with headroom; crawl gate unmet | Reviewed, findings recorded | E-010;E-061 | F-001;F-005 | No 10M or 100/min measurement exists |
| 19 | Scalability and capacity planning | C | Applicable | Unmeasured above 100k | Partially reviewed | E-062 | F-005 | 10M import and search unmeasured |
| 20 | Resource management and scheduling | C | Applicable | Bounded queues throughout | Reviewed, no material findings | E-063 | — | Behaviour at 100/min crawl unobserved |
| 21 | Search, query and data-access optimization | B | Applicable | Built | Reviewed, findings recorded | E-041 | F-010;F-005 | 10M latency rows unmeasured |
| 22 | Data retrieval, processing and caching | C | Applicable | Generation-keyed bounded cache | Reviewed, no material findings | E-064 | — | None |
| 23 | Storage and resource lifecycle | C | Applicable | Retention and purge implemented | Reviewed, findings recorded | E-065 | F-018;F-019 | Snapshot sizes at 10M |
| 24 | Edge cases and failure modes | C | Applicable | Disk full, clock skew, power loss handled | Reviewed, findings recorded | E-066 | F-018 | Full-disk test of a live install not run |
| 25 | Fault tolerance, resilience and recovery | C | Applicable | Mature: retained failed batch, store-behind-index repair | Reviewed, no material findings | E-067 | — | None |
| 26 | Backup and disaster recovery | C | Applicable | CLI backup only; manual restore | Reviewed, findings recorded | E-068 | F-007 | No restore drill exists |
| 27 | Code quality and engineering standards | B | Applicable | unsafe_code forbid; near-zero prod unwrap | Reviewed, no material findings | E-046 | — | Clippy not run by parent |
| 28 | Maintainability and extensibility | B | Applicable | Built | Reviewed, findings recorded | E-047 | F-012;F-014;F-027 | None |
| 29 | Dependency and software supply-chain management | D | Applicable | 0 RustSec matches (advisory-db 2026-12-11); cargo-deny in ci-ok; actions SHA-pinned | Reviewed, findings recorded | E-052 | F-021 | npm advisories reasoned only, no audit run |
| 30 | Configuration and state management | B | Applicable | Clear precedence; validated settings | Reviewed, findings recorded | E-048 | F-029 | None |
| 31 | Development workflow and quality governance | D | Applicable | Mature process | Reviewed, findings recorded | E-053;E-012 | F-003;F-013;F-017 | Some repository settings couldn't be read from the audit session |
| 32 | Documentation and knowledge management | D | Applicable | User docs accurate on 12-claim sample; plan docs stale | Reviewed, findings recorded | E-054 | F-014 | None |
| 33 | Cross-platform compatibility and portability | D | Applicable | Linux/Windows/macOS in CI; arm64 built | Reviewed, no material findings | E-055 | — | arm64 runtime depth; Windows VPN bind proof open (PR 1409) |
| 34 | Deployment, installation and packaging | D | Applicable | Digest-pinned distroless image; compose binds 127.0.0.1 | Reviewed, findings recorded | E-056 | F-020 | Clean installs not executed |
| 35 | Observability, logging and diagnostics | C | Applicable | Mature logs and metrics; alert delivery unbuilt | Reviewed, findings recorded | E-069 | F-019;F-008 | None |
| 36 | Updates, migrations and backward compatibility | D | Applicable | Signed manifest and key chain; store refuses newer schema | Reviewed, findings recorded | E-057 | F-011;F-002 | No upgrade run from a real v0.5.1 folder |
| 37 | Operational management and supportability | D | Applicable | HEALTHCHECK, /healthz, /metrics, backup/reindex/vacuum CLI | Reviewed, no material findings | E-058 | — | None |
| 38 | Cost and operational efficiency | D | Partially applicable (dev-time cloud only; product is self-hosted) | Caps recorded (§2.85, §2.87); expiration guard | Partially reviewed | E-059 | — | Actual AWS spend not checked (no AWS calls made) |
| 39 | Legal, regulatory and licensing compliance | D | Applicable | AGPL-3.0-or-later; licence allowlist enforced | Reviewed, no material findings | E-070 | — | Not legal advice; jurisdictional review not done |
| 40 | Production readiness and release qualification | C | Applicable | 1.0 gates defined; 0 of 14 RC gates green | Reviewed, findings recorded | E-011;E-071 | F-001;F-004;F-005 | None |
| 41 | End-to-end integration and system consistency | C | Applicable | In-process DHT-to-search e2e; real UI-API nightly only | Reviewed, findings recorded | E-072 | F-004 | None |
| 42 | Architectural complexity and technical debt reassessment | B | Applicable | ~361k production lines; core engine ~109k | Reviewed, findings recorded | E-040 | F-012;F-028 | Scope value is owner-approved |
| 43 | Requirements reconciliation and traceability | A | Applicable | Excellent decision trail; stale plan text | Reviewed, findings recorded | E-038 | F-014 | None |
| 44 | Independent comprehensive final review | Parent | Applicable | Parent synthesis plus one reciprocal specialist round | Reviewed, findings recorded | E-000;E-090 | F-001;F-002;F-003 | Specialists share one model family; independence is procedural only |
| 45 | Implementation and architecture drift | B | Applicable | Built | Reviewed, findings recorded | E-049 | F-010;F-014 | None |
| 46 | Dead code and redundancy elimination | B | Applicable | Built | Reviewed, findings recorded | E-049 | F-028 | Release-binary symbol check not run |
| 47 | Legacy modernization | B | Limited (greenfield 2026, edition 2024) | Current dependencies | Reviewed, no material findings | E-042 | — | None |
| 48 | Historical defect and regression analysis | C | Applicable | 40 flake and 54 fix records; flakes root-caused | Reviewed, findings recorded | E-073 | F-017 | Shallow clone (237 commits) |
| 49 | Refactoring and consolidation opportunities | B | Applicable | Built | Reviewed, findings recorded | E-047 | F-012;F-027 | None |
| 50 | Feature utilization and effectiveness | A | Applicable (pre-release) | No telemetry by design | Partially reviewed | E-039 | F-025 | Production utilization unverified (E5) |
| 51 | Implementation completeness and gap analysis | A | Applicable | Tracked slices mostly done; 39 of 134 R-v1-cut deps open (connector, 2026-12-12) | Reviewed, findings recorded | E-002;E-011 | F-007;F-008;F-009 | Connector derives state from PR titles |
| 52 | Development sequencing and dependency analysis | B | Applicable | 1.0 path in progress | Reviewed, findings recorded | E-002;E-010 | F-001;F-005;F-006 | None |
| 53 | Architectural feasibility and proof of concept | B | Applicable | Crawler gate unproven | Reviewed, findings recorded | E-010 | F-001 | Round-1 outcome pending |
| 54 | Rework prevention and development efficiency | B | Applicable | — | Reviewed, findings recorded | E-047 | F-005;F-012;F-014 | None |
| 55 | Temporary implementation and workaround review | C | Applicable | Few tagged markers; inactive features labelled | Reviewed, findings recorded | E-074 | F-032;F-008 | None |
| 56 | Requirement-to-implementation alignment | A | Applicable | Inactive settings labelled honestly; some CTAs/help still claim behaviour | Reviewed, findings recorded | E-033 | F-008;F-009;F-024 | None |
| 57 | Premature optimization and abstraction | B | Applicable | — | Reviewed, findings recorded | E-049 | F-028 | None |
| 58 | Remaining development roadmap optimization | A | Applicable | Critical path = crawler gate then R-v1-cut then RC gates | Reviewed, findings recorded | E-002;E-011 | F-001 | Round-1 outcome unknown |


## 5. Consolidated findings
32 unique findings: P0 0 · P1 3 · P2 7 · P3 17 · P4 5. They were merged from 39 specialist findings plus one parent finding (F-003), 40 in all. The full fields for each are in `FINDINGS.csv`.

**Changed after the reciprocal review:**
  - F-012 rated P3, not P2: retiring switches before the 1.1 attribution study would destroy its on/off comparison.
  - F-028 corrected: `sources-irc` isn't linked into the release binary.
  - F-018 narrowed: the auto-updater already checks free space.
  - F-001 no longer recommends asking for cloud evidence: owner D2/D12 already settled it.

| ID | Sev | Type | Title | Audit IDs | Evidence | Effort | Disposition |
|---|---|---|---|---|---|---|---|
| F-001 | P1 | Blocker / decision required | 1.0 critical path rests on an unproven crawler gate with no valid run and no pre-agreed fallback | 53 (03;18;40;52;58) | E2;E3 | S | Decision required |
| F-002 | P1 | Security finding (held) | Held security finding; surface: release management | 07 | held | held | Decision required |
| F-003 | P1 | Security finding (held) | Held security finding; surface: repository governance | 31 | held | held | Fix now (owner) |
| F-004 | P2 | Validation gap | Qualification debt: ~830 PRs since the last soaked build; soak-screen never runs on main; real-backend Playwright runs nightly only and failed 6 of 20 nights | 40 (10;41;48) | E2 | S | Before release |
| F-005 | P2 | Validation gap | Architecture §3 / owner §1.6 budgets and the better-than-bitmagnet rows are unmeasured at 10M; bench-10m never ran (no runner); scorecard method undefined | 19 (03;18;21;40;52;54) | E2;E4 | M | Before release |
| F-006 | P2 | Blocker (sequencing) | Internet-facing security reviews (M8-SEC-1/2) and 13 held fix slices are serialized behind the crawler gate while build slots sit idle | 07 (40;52) | E2 | S | Before dependency |
| F-007 | P2 | Unexpected gap + validation gap | Backup/DR is CLI-only: no schedule, a dead-end 'Set a schedule' prompt, default target on the same volume, no restore drill or 1.0 gate; settings import has an API but no UI | 26 (16;37;41;01;51) | E2 | S (1-3); M (4) | Before release (1-3); decision required (4) |
| F-008 | P2 | Unexpected gap / misleading UI | UI invites users to enable features that do nothing (phone alerts, query logging) and 1.0 may ship a full notification-channel UI whose only working action is 'Send test' | 56 (01;11;13;35;55) | E2 | S | Before release |
| F-009 | P2 | Unexpected gap | Owner-set low-resource mode (§1.6.3) and off/smart/all file-index modes are unbuilt and unsliced, yet help text and the 10M gate assume them | 51 (01;15;56) | E2 | M | Decision required |
| F-010 | P2 | Design risk | All API reads share one SQLite connection behind a mutex (architecture §7 specifies a pool); slow Insights/compare/export reads block search | 21 (04;45) | E2 | S (measure); M (pool) | Before release (measure) |
| F-011 | P3 | Validation gap | No automated upgrade test from a data folder written by the v0.5.1 binary (per-step V13-V20 tests exist; no V12-to-current single pass) | 36 (10;25) | E2 | S | Before release |
| F-012 | P3 | Design risk / maintainability | 13 crawler experiment switches have no retirement plan; crates/dht/src/node/actor.rs (~4k lines) is owned by 27 slices, serializing crawler work | 28 (42;49;54) | E2 | M | Planned (1.1) |
| F-013 | P3 | Security finding (held) | Held security finding; surface: repository governance | 31 | held | held | Held |
| F-014 | P3 | Documentation defect | Plan and handoff docs are a month stale and contradict owner decisions (politeness §2.85, '3 open advisories', 'ship v0.5.2', ungated publish); architecture body drifted; truth spread across ~1,100 decision files | 43 (32;45;28;54) | E2 | S | Before release |
| F-015 | P3 | Validation gap / doc defect | search-latency and filter-budget jobs do not block merges, while a decision record (M8-PERF-3) implies they do | 10 (18) | E2 | XS | Before release |
| F-016 | P3 | Validation gap | Fuzzing to extend: corpora kept between runs and a longer nightly run for untrusted-input parsers | 10 (07;24) | E2 | S | Before release |
| F-017 | P3 | Process risk | main is red on ~26 of its last 100 runs, mostly upstream advisories/yanks (all since fixed) and unassigned macOS runners | 48 (31;10) | E2 | S | Defer / accept |
| F-018 | P3 | Edge-case gap | Pre-migration snapshots are full store copies with no free-space pre-check on Docker/Unraid/manual upgrades (auto-updater does check) and no count cap over 90 days | 23 (24;36) | E2 | S | Before release |
| F-019 | P3 | Defect (minor) | /stats.disk_free_bytes is hard-coded None so 'days until full' is always null, though working free-space code exists in the crate | 35 (23) | E2 | XS | Fix when convenient |
| F-020 | P3 | Design risk (packaging) | Unraid template TemplateURL tracks main while the image tag is :latest; template and image drift, and :latest will move v0.5.1 users to 1.0 with a one-way migration | 34 (36) | E2 | XS | Before release |
| F-021 | P3 | Supply-chain hardening | Release provenance to add: an SBOM, an image signature and provenance attestation, and one pinned Rust toolchain for CI, tarball, MSI and Docker | 29 (34;36) | E2 | S | Before release |
| F-022 | P3 | Defect | In Filters, 'GB' means GiB while help says 'Any search query' and search reads GB as 10^9 | 14 (13) | E2 | S | Fix when convenient |
| F-023 | P3 | Defect | Web sends tz: null, so time-of-day and day filters run in UTC while dates display in the user's zone | 14 (17;13) | E2 | XS | Fix when convenient |
| F-024 | P3 | Defect (latent) | Two uTP switches: Settings shows 'uTP (not active yet)' while the real switch is dht.utp; label will be wrong when CR-COMB enables uTP | 56 (13;15) | E2 | XS | Before dependency |
| F-025 | P3 | Validation gap | Nobody from the target audience has used the product yet (owner queue 26) | 50 (11) | E3 | S | Before release |
| F-026 | P3 | Security finding (held) | Held security finding; surface: network-policy (address classification and HTTP egress) | 07 | held | held | Held |
| F-027 | P3 | Design risk (coupling) | Public Store::connection() lets other crates run raw SQL on store tables (e.g. duplicated logic in api filters) | 28 (04;49) | E2 | M | Defer |
| F-028 | P4 | Optional enhancement | Dormant code ships switched off in 1.0: Nostr/Lemmy parsers in sources-feeds (sources-irc is not linked) | 46 (02;42;57) | E2 | XS | Optional |
| F-029 | P4 | Optional enhancement | Env-var list in config.rs incomplete; mixed dependency version pins | 30 (05) | E2 | XS | Optional |
| F-030 | P4 | Optimization (unmeasured) | RoutingTable::closest collects and fully sorts the table per call (known since 2026-11-16) | 09 (18) | E2 | XS | Optional |
| F-031 | P4 | Optional enhancement | Right-to-left torrent names not isolated in rows | 17 (11) | E2 | XS | Optional |
| F-032 | P4 | Temporary implementation | Some retirement markers name slices that have already merged | 55 (—) | E2 | XS | Optional |


### F-001 (P1, blocker, decision required): the 1.0 critical path rests on an unproven crawler gate
**Observed:**
- `R-v1-cut` depends on `G-v06-crawler` (100 stored/min over a 24 h mean, no hour below 70, p95 discovery-to-searchable ≤ 10 min).
- **Measured of record:** 12.3/min (CR-0, Linux) and 17.0/min (Windows rc.2).
- **Not of record:** cloud screens at 20–24/min. The 11-27 plan projects all-on at about 97/min gross and combo at about 66/min.
- bitmagnet does 316.65/min on the same host.
- Round 1 on `lodestar-host` has no valid day:
  - day 1 lost its logs and hit a stale harness bound;
  - repeat 1 was invalid after a home-network reset and a VPN server that stopped answering;
  - repeat 2 is the last allowed.
- The start needs the owner at the box (queue item 63, open since 2026-12-05).
- If both Balanced and the pre-authorized Aggressive fallback miss, only "the owner re-decides the number" applies.

**Impact:** every other 1.0 item can finish and still wait without limit.

**Root cause:**
- an about 8× gap with no measured proof;
- evidence of record depends on one residential venue that has failed twice for reasons outside the product;
- the fetch queue sits at its roughly 200k cap, which suggests the next bottleneck after lookup cost (E4).

**Update (runner, 2026-12-12T00:37Z):** day 1's repeat 2 was judged valid, and day 2 is running (it ends about 2026-12-12T16:20Z). The gate is still unproven, and the fallback decision is still needed.

**Remedy:** see WP-0.1. Owner D2/D12 already decided where the evidence comes from, so this does not reopen cloud evidence. Add a fail-closed pre-start checklist: network schedule, VPN probe, harness self-test.

**Evidence:** E-010, E-011, E-002 (E2/E3).

**Acceptance:** an owner answer is recorded, and a valid CR-SPEC-R1 day per arm is on record, or the R-v1-cut deps change with the reason recorded.

### F-002 (P1, surface: release management)
Security finding; owner decision required. Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5).

### F-003 (P1, surface: repository governance)
Security finding; owner action required. Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5).

### P2 findings (summary; full fields in CSV)
- **F-004:** 830 PRs have merged since the last soaked build.
  - soak-screen never runs on `main` and failed on every `release/v0.5.2*` push;
  - the real-backend Playwright suite runs nightly only and failed 6 of the last 20 nights.
- **F-005:** no §3 budget has been measured at its defined 10M scale.
  - bench-10m was cancelled twice for lack of a runner;
  - the import ladder stops at 100k;
  - the vs-bitmagnet scorecard has no method yet.
  - At 200k the margins are large: keyword p95 7.8 ms against a 30 ms budget, new-to-searchable 2.0 s against 5 s, 1,178 B a record against about 2.3 KB.
- **F-006:** the reviews of the internet-facing surfaces (M8-SEC-1/2) and 13 held-fix slices are queued behind the crawler gate while 4 slots sit idle.
- **F-007:** backup/DR:
  - the backup is a sound `VACUUM INTO`, but CLI only, with the default target inside the data folder;
  - the "Set a schedule" row is hard-coded and leads nowhere (`overview/logic.ts:263`, parent-verified);
  - there is no restore drill and no gate.
- **F-008:** the UI invites users to turn on inactive features (alerts, query logging), and 1.0 may ship a channel UI whose only working action is "Send test". Delivery is the known finding INTEG-01.
- **F-009:** the owner-set low-resource mode and file-index modes are unbuilt and in no slice.
- **F-010:** one read connection behind a mutex serves every API read, search included (`api/src/lib.rs:89`, `search.rs:891`; parent-verified), while architecture §7 specifies a pool. Measure before building a pool.

## 6. Detailed audit conclusions by area
Each area is summarized briefly; the full fields are in `AUDIT_COVERAGE.csv`.

**Product (01–03, 43, 50, 51, 56, 58):**
- Requirements are thorough and well traced; the scope cuts in §2.93 are sound.
- The gaps are owner-set features with no slice (F-007, F-009) and UI promises ahead of the code (F-008).
- The remaining roadmap reduces to F-001 plus about 39 open cut deps.

**UX and accessibility (11, 12, 13, 15, 16, 17):**
- These are strong: axe across widths and themes, keyboard e2e, Cancel-first dialogs, previews before purge, en/zh at parity.
- Small consistency defects: F-022, F-023, F-024, F-031.

**Architecture and data (04–06, 08, 09, 21, 27, 28, 30, 42, 45–47, 49, 52–54, 57):**
- **Size:** about 361k production lines. The core engine is about 109k; the rest is owner-approved scope.
- **Data integrity is a positive assurance:** forward-only migrations in one transaction with a snapshot, v1/v2 dedup, watermarked index, store-behind-index repair.
- Protocol handling and code quality showed no material findings (`unsafe_code = "forbid"`).
- **Debt:** read contention (F-010), switch retirement (F-012), coupling (F-027), drift (F-014), dormant code (F-028).
- No rewrite is warranted. Splitting `crates/lodestar` can wait until after 1.0.

**Performance and reliability (10, 18–20, 22–26, 35, 40, 41, 48, 55):**
- **Positives:** bounded queues and caches, disk-full retry, clock-skew and power-loss handling, `/healthz` reporting write failures, and a fixed-sleep ban that is actually followed.
- **Gaps:** scale evidence (F-005), qualification debt (F-004), DR (F-007), edge lifecycle (F-018, F-019), test depth (F-015, F-016), CI health (F-017).

**Security, delivery and governance (07, 29, 31–34, 36–39):**
- **Controls sampled and positive:**
  - the session guard fails closed on every API module, and the open routes are deliberate and token-guarded;
  - CSRF and same-origin checks, the CSP, and request logs that never record URIs;
  - signed updates with embedded keys that match `packaging/keys`;
  - no RustSec matches (advisory-db 2026-12-11; the plan's "3 open advisories" is resolved), cargo-deny in `ci-ok`, actions pinned by SHA, no committed secrets in `infra/`, licences on an AGPL-compatible allowlist.
- **Risks** are release and process: F-006, F-013, F-020, F-021, F-011.

**Area 44:** see §12.

## 7. Cross-domain synthesis
- **Common root cause:** most P1/P2 items trace to a **single serial critical path**. The crawler gate holds back:
  - the 1.0 cut, and with it every public release;
  - the security reviews (F-006);
  - the qualification evidence (F-004, F-005).

  Decoupling what doesn't need the crawler (WP-1) removes most of the schedule risk without touching any owner-set number.
- **Contradictions resolved:**
  - **Cloud evidence:** B and C recommended asking for it, but D2/D12 already decided it. The recommendation is dropped; WP-0.1 asks only for the fallback decision.
  - **RustSec:** D found none open, while C saw 11 red runs on `main`. Both are right: the advisories were transient and are now fixed (#1368, #1369, #1379).
  - **Switch retirement:** B rated it P2. Retiring before the 1.1 attribution study would break that study, so it is deferred and rated P3.
  - **Politeness:** `docs/handoff.md:106` and `build-plan.md:394` say guardrails are never relaxed; owner §2.85 explicitly allows relaxing them. The owner decision wins; this is a doc fix (F-014). The safety rules are unchanged: private hashes never reach get_peers, VPN leak protection stays, the content filters stay.
- **Unresolved, owner-owned:** WP-0.1 to 0.6.
- **Risks of the proposed changes:**
  - A read pool (F-010) adds SQLite contention on the WAL; measure first.
  - Decoupling R-v1-cut from the crawler means the RC could be cut before the crawler defaults are final. The plan's defaults-only transfer rule (§6.5) covers this.
- **Keep unchanged:** the list at the end of `REMEDIATION_ROADMAP.md`. No proposal here removes isolation, durability, validation or privacy protections to gain speed.

## 8. Prioritized remediation and development roadmap
See `REMEDIATION_ROADMAP.md`:
- **WP-0:** owner decisions, all XS/S.
- **WP-1:** independent work for the idle slots now.
- **WP-2:** before R-v1-cut.
- **WP-3:** 1.1 and backlog.

No dates are estimated.

## 9. Requirements and release gates
Statuses come from the connector at 2026-12-12T00:02Z (E-002, E-011).

| Gate | Status | Blocker / audit link |
|---|---|---|
| G-v05, G-m5, G-v051 | Passed | — |
| SRC-G, CMP-G | Passed | — |
| G-v06-crawler | **Open, failing** (12.3/min against 100) | F-001 |
| G-import (1M/10M; 50M moved to 1.0.x) | Open; only a synthetic 100k figure | F-005, owner host |
| G-chaos | Open | WK-12/13/16 |
| G-m6 | Open; waits on the owner's manual RC installs | after the RC |
| G-v07 (folded into G-v1-audits) | Open | — |
| G-v08 | Held (1.1) | §2.93 |
| G-filter-budget | Held (reported only; about 55 µs against 50 µs on 8573C) | F-015 |
| G-v1 and its 13 sub-gates (ci, relevance, 10m, crawler, windows, soak-linux, chaos, audits, security, design, ui, vs-bitmagnet) | All open; the RC isn't cut | F-001, F-004, F-005, F-006 |

**Requirements trace:**
- Owner §1.1–§1.10 and architecture §3/§10 are mostly implemented and traced through decision files.
- **Not implemented and in no slice:** low-resource mode and file-index modes (§1.6.3, F-009); scheduled backups and the backup health item (§10.10, F-007).
- **Implemented but inactive and advertised:** notifications and query logging (F-008).

**Present production readiness:** none is claimed.

## 10. Verification record
| Check | Command / source | Result |
|---|---|---|
| Format | `cargo fmt --all --check` | **Pass** (exit 0) |
| Full workspace tests | `cargo test --workspace --no-fail-fast -j 3` | **Blocked by the environment:** the disk allowance ran out (59 GB of debug artifacts) and the linker hit SIGBUS on `lodestar-api` test `provenance`. No results. Not a product failure |
| Core-crate tests | `cargo test --no-fail-fast -j 4 -p` 10 core crates, no debuginfo, no incremental | **Pass:** 111 test suites, 2,496 passed, 0 failed, 26 ignored (opt-in benchmarks and long property runs, which CI runs separately). Exit 0; 2026-12-12T00:20Z to 00:30Z; target folder 1.5 GB (E-001b) |
| Clippy, web check/vitest/build/size, Playwright | — | **Not run.** Budget, and an npm install would write into the tree. CI on `main` runs them |
| RustSec | advisory-db (2026-12-11) matched against both lockfiles | **0 matches** |
| CI history | last 100 `main` runs (GitHub REST) | 26 red: 11 transient advisories and yanks (all fixed), unassigned macOS runners, flakes |
| Governance | held | Supports F-003 and F-013. Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). |
| Parent spot-checks | the items marked "Parent-verified" in `EVIDENCE_INDEX.md` | All confirmed. One specialist path was imprecise and is corrected to `crates/lodestar/src/ops.rs:166` |

**Not verified anywhere:** a live crawl, a soak, a clean install, a 10M run, a screen reader on real hardware, actual AWS spend.

**Observations vs forecasts:** the 1M facets figure (about 150 ms) and the 97/min all-on figure are projections, not measurements.

## 11. Outstanding decisions and residual risks
| # | Question | Owner | Evidence needed | Cost of delay | Recommended |
|---|---|---|---|---|---|
| 1 | What happens if round 1 is invalid or below 100/min? | Owner | none beyond repeat 2 | 1.0 has no end date | Decide before repeat 2 |
| 2 | F-002 (held) | Owner | held | held | Decide now |
| 3 | F-003 (held) | Owner | held | held | Now |
| 4 | Notifications in 1.0 or hidden | Owner | — | a UI that does nothing at 1.0 | Before the cut |
| 5 | Scheduled backups and low-resource mode: 1.0 or 1.1 | Owner | — | owner requirements silently unmet | Before the cut |
| 6 | The 10M measurement venue | Owner | — | budget misses discovered after the cut | Now |
| 7 | F-013 (held) | Owner | held | held | When convenient |
| 8 | AF_NETLINK in the systemd unit (queue 65; already asked) | Owner | — | the VPN interface setting under systemd | Before 1.0 |

**Residual risks:**
- the crawler may simply not reach 100/min with this design (E4);
- the 10M budgets are unmeasured;
- 4 of the 8 security surfaces are not yet reviewed;
- real-world first-run usability is untested.

## 12. Final independent review and conclusion
**Process followed:**
- **Parent baseline:** revision, mode, authority and live plan state.
- **Four specialists, one wave, with no nested delegation:** A for product and UX, B for architecture and data, C for performance and quality, D for security and delivery.
- **One reciprocal round:** A reviewed B, B reviewed C, C reviewed D, D reviewed A.
- **Parent verification:** the P1 premises (F-001, F-002, F-003), the P2 F-007, F-008 and F-010 code claims, and five P3 claims.
- **Consolidation:** deduplicated from 40 to 32 findings.

**Independence limits:**
- All five agents are the same model family and shared one context packet, so independence is procedural, not epistemic.
- There was no second reciprocal round, because no unresolved critical or high contradiction remained.

**Coverage gaps:**
- the full test suite (environment);
- the web, clippy and e2e runs;
- runtime and scale behaviour;
- private held-finding detail.

**Remaining critical/high items:** F-001, F-002 and F-003, all of which need owner decisions. No P0.

**Unsupported or unnecessary recommendations removed:**
- reopening cloud evidence;
- retiring switches early;
- compiling out IRC, which isn't linked;
- generic best-practice items with no project evidence.

**Status:**
- **Audit:** complete with disclosed limits.
- **Project:** active development; the 1.0 RC is not cut.
- **Release:** not ready, as expected.
- **Remediation:** recommended only. None is authorized or implemented.

**Next action:** the owner answers WP-0.1 to 0.3, and the runner fills the idle slots with WP-1.

**Changes made:** no application, test, dependency, configuration or data change by the audit. This folder holds the report, the roadmap, the two registers and the evidence index; working material is not published.

**Held security findings in this report:** F-002, F-003, F-013, F-026. Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5).
