# Remediation roadmap (dependency-ordered)

**Baseline:** `21a5b2c9` (`main`, 2026-12-22T02:12Z).
**Status:** a proposal from the audit. The audit implemented none of it. The build runner accepted all but one item on 2026-12-22 and had started on work packages 1, 3 and 4 by 03:00Z; the "Runner" column records that. Anything marked "owner" needs the owner under `docs/owner-decisions.md` §2.19 and §2.26.
**Dates:** none are given. The plan's own estimates are withdrawn until the crawler path is redrawn.
**Effort scale:** XS, S, M, L, relative.

## Critical path

**As the plan files read at the baseline:**
```
R-sec-cut:  35 of 35 deps merged → (no slot, no brief, owner steps unmodelled)            ← F-103
R-v1-cut:   14 slices with no PR → cut → 14 RC gates → G-v1 → v1.0.0                      ← F-105, F-106
G-v1-crawler:  CR-R1 (ended unjudged) → CR-COMB → gate; the cut doesn't wait for CR-COMB  ← F-101
```

**As proposed, and as the owner agreed on 2026-12-22:**
```
green main + truthful ci-ok ─┬─► security release (owner sitting, 24 h soak) ─► published
                             │
records PR r63 ──────────────┤
                             ├─► held-fix chain ─┐
                             ├─► M8-DR, M8-CI, soak screen, chaos 2–4, perf 2, docs ─┤
                             └─► 24 h crawler run on the test machine ─► CR-COMB (defaults) ─┤
                                                                                              ▼
                                                rehearsals (10M bench, soak, bitmagnet, Windows) ─► R-v1-cut ─► 14 RC gates ─► v1.0.0
```

The crawler run is the longest pole and the only step with an unknown outcome. Everything else can run beside it.

---

## WP-0: Owner decisions

| # | Decision | Findings | Status | Acceptance |
|---|---|---|---|---|
| 0.1 | 1.0's crawler defaults are the faster set, measured once for 24 hours before the cut | F-101, F-102 | **Answered: yes** (owner, 2026-12-22, as the runner recorded it); the run goes on the physical test machine | §2.x entry in `docs/owner-decisions.md`; CR-COMB re-pointed |
| 0.2 | Does the 50M import gate 1.0? | F-112 | **Answered: no.** User-visible fixes still land first | G-v1's note and the dashboard gate corrected |
| 0.3 | Are Prowlarr and Jackett sources in 1.0? | F-113 | **Answered: yes.** State whether the torrent cache and identification come with them | The two consent-gate slices are dependencies of R-v1-cut |
| 0.4 | Bitmagnet scorecard: the three live-crawl rows | F-111 | **Answered:** published, not gating | D13 B's text and the run sheet updated |
| 0.5 | The owner's sitting for the security release: branch and tag, version, 24 h soak, draft advisories (items 20, 38, 54), items 64 and 71, the owner-only part of F-131 | F-103, F-131 | **Open.** Runner is preparing it | One owner-queue item; each step an `ext:` condition |
| 0.6 | Confirm or revisit §2.38 (no qualified legal review) for 1.0 | F-122 | **Open.** Not yet asked | A dated owner entry |
| 0.7 | Windows soak host named | F-116 | **Open** | An `ext:` condition with a host |

## WP-1: A truthful merge signal (start now; nothing depends on the owner)

| # | Work package | Findings | Prereq | Effort | Runner | Acceptance |
|---|---|---|---|---|---|---|
| 1.1 | `ci-ok` and `e2e-ok` accept only "success" and "skipped" per needed job; keep the replaced-heavy-job exception | F-107 | none | XS | Started 02:57Z as X-ci-ok-allowlist | A dry run with "success" and "abandoned" exits 1 |
| 1.2 | `timeout-minutes` on the `test` job | F-108 | none | XS | In 1.1's slice | No test job runs past the limit |
| 1.3 | Fix slices for the unfixed flakes; the pacer test first | F-108, F-129 | none | S each | X-flake-snapshot-clock in a slot | Three consecutive green `main` runs |
| 1.4 | Record the last fully green `main` commit on each runner wake; each cut takes a commit that has one | F-108 | 1.1 | XS | Accepted | `main_health` in `state.json` is current |
| 1.5 | Decide what macOS runs are for (pre-merge, nightly only, or dropped); it isn't a shipped platform | F-108 | none | XS | Accepted | A decisions file |

## WP-2: Records the plan can be read from

| # | Work package | Findings | Prereq | Effort | Runner | Acceptance |
|---|---|---|---|---|---|---|
| 2.1 | Records PR r63: every row of the report's section 5.4, the owner's decisions since §2.119, and the answers in WP-0 | F-115 | none | S | In preparation 03:00Z | `tools/status-connector` tests pass; no connector warning for an unknown slice |
| 2.2 | Conditions into the plan: seven green e2e nights, the three host conditions, X-aud-fuzz-corpus closed against #1534 | F-116 | none | XS | In r63 | Each is an `ext:` condition or a closed slice |
| 2.3 | Security review tables brought up to date | F-117 | none | S | In r63 | No merged fix reads "held"; every id names a slice |
| 2.4 | `state.json`: refresh the stale keys | F-115 | none | XS | Accepted | Keys dated within a day |
| 2.5 | `docs/architecture.md` §7 and §13; `docs/handoff.md`; `build-plan.md` §0 | F-124, F-115 | 2.1 | S | Accepted | Each dated within 7 days of R-v1-cut |

## WP-3: The security release

| # | Work package | Findings | Prereq | Effort | Runner | Acceptance |
|---|---|---|---|---|---|---|
| 3.1 | Check which open findings reach v0.5.1 (no record that this was done) | prior F-002 | none | S | Step 1 of the preparation | A private record; urgency set from it |
| 3.2 | Brief from the v0.5.2 cut's brief; a slot ahead of fill work | F-103 | 0.5 modelled | S | Next free slot | A brief on `runner-state`; a slot holds it |
| 3.3 | Record which later security slices join the release | F-103 | 2.1 | XS | Accepted | Entries in `slices.yaml` |
| 3.4 | `release.yml` runs the Unraid pin check with `--release` | F-118 | none | XS | Accepted | A tag with an unpinned template fails |
| 3.5 | Replace the notice at ship and keep it until 1.0; one-way migration and backup first in the notes; advisories published with the release | F-104 | 3.2 | S | Accepted | README and guide chapter 2 at the release commit |
| 3.6 | 24-hour soak, the owner's tag, publish | F-103 | 1.4, 3.2, 0.5 | owner | — | A published release |

## WP-4: Slots onto the cuts' dependencies

| # | Work package | Findings | Prereq | Effort | Runner | Acceptance |
|---|---|---|---|---|---|---|
| 4.1 | The held-fix chain, one slot until done: the four filter-core slices in sequence, then X-store02-pipe02-fix | F-105 | the held detail located | M | Accepted; locating the detail | Each merged before R-v1-cut |
| 4.2 | CLUSTER-06: verify against `main`, then build what is missing or take the evidence to the owner | F-105 | none | S | Accepted | Merged, or closed by the owner |
| 4.3 | M8-DR next (the only dependency that can add new ones) | F-106 | none | M | Accepted | Merged; follow-ups sliced |
| 4.4 | M8-CI and X-aud-soak-screen-main early, because they start clocks | F-106, F-110 | 1.1 | S each | Accepted | Soak screen green two weeks running |
| 4.5 | M8-CHAOS-2, -3, -4; M8-PERF-2; M8-DOC-3a then 3b | F-106, F-110 | none | M each | M8-CHAOS-2 started 02:39Z | Merged |
| 4.6 | `state_override` for X-sec-cr-cmp06; mark cut dependencies so the ready list sorts them first | F-106, F-115 | none | XS | In r63 | The wait list for R-v1-cut shows only real slices |

## WP-5: Crawler defaults

| # | Work package | Findings | Prereq | Effort | Runner | Acceptance |
|---|---|---|---|---|---|---|
| 5.1 | Plan record: the switch set, the evidence, which host's result judges the gate | F-101 | 0.1 | XS | In r63 | CR-R1 closed under §2.112; CR-COMB re-pointed; R-v1-cut lists CR-COMB |
| 5.2 | 24-hour solo run, all switches on at Balanced, on a `main` build with #1499 and #1511 | F-102 | 5.1; the test machine free | M (host time) | Accepted, on the test machine | Net mean ≥ 100 a minute; no hour < 70; backlog p50 ≤ 120 s; no-backlog p95 ≤ 600 s; memory slope bound ≤ 2.0 MiB/h |
| 5.3 | If 5.2 reads 85 to 100: Aggressive solo for 24 hours. Below 85 on both: §2.107's ship-or-hold choice to the owner | F-102 | 5.2 | M | — | A recorded outcome before the cut |
| 5.4 | CR-COMB: the defaults in `config.rs`, with a test that asserts them | F-101 | 5.2 passes | S | — | Merged before R-v1-cut |
| 5.5 | Publish round 1's per-arm rates as an informational line | F-102 | owner (holds the reports) | XS | Runner holds no figures | A line in the crawler record, marked not judged |

## WP-6: Rehearsals before the cut

| # | Work package | Findings | Prereq | Effort | Runner | Acceptance |
|---|---|---|---|---|---|---|
| 6.1 | One full Bench 10M dispatch on `main`; correct the dashboard's "met" | F-109 | the test machine free | S | Accepted | A run with `size-report` and `search-bench` executed |
| 6.2 | Use 5.2 as the Linux soak rehearsal; write the release-candidate run sheets from it | F-110 | 5.2 | S | Accepted | Run sheets for G-v1-soak-linux and G-v1-crawler |
| 6.3 | Bitmagnet rehearsal per the run sheet; add a CPU-steal guard | F-111 | 0.4 | M | Accepted | One rehearsal filed |
| 6.4 | The owner dry-runs the Windows runbook on a `main` build | F-110 | 0.7 | owner | — | A note of what broke |
| 6.5 | Backup under ingest and a damaged-copy case in the restore drill | F-130 | none | S | Accepted | Two tests green |

## WP-7: Product fixes in the 1.0 cut

| # | Work package | Findings | Prereq | Effort | Runner | Acceptance |
|---|---|---|---|---|---|---|
| 7.1 | Search notice for the recheck: above results, on the empty state, in the four confirm flows, in the guide | F-114 | none | S | Accepted | A vitest and an e2e pin the notice |
| 7.2 | The two consent-gate slices; chapter 8 and the companions screen match what turns on | F-113 | 0.3 | M | Start as slots free | A Prowlarr source can be enabled end to end |
| 7.3 | arm64 smoke leg on a hosted arm runner | F-119 | none | S | Accepted | A green arm64 smoke in the nightly release run |
| 7.4 | Nightly `npm audit` for `web/`, or Dependabot alerts on | F-120 | none | XS | Accepted | A nightly result |
| 7.5 | Help links follow the running version's tag | F-121 | none | S | Accepted | Links built from the version |
| 7.6 | The 32 zh strings in Sources; a test that flags identical values | F-126 | none | S | Accepted | 0 identical values outside an allow list |
| 7.7 | Notification failures on the channel row; the two notification KPIs | F-125 | none | S | Accepted | A failed fixture delivery shows in `/insights` |
| 7.8 | A counter for search 503 refusals; a test of `/metrics` against `docs/metrics.md` | F-128 | none | S | Accepted | Both in CI |
| 7.9 | `discovered:` day boundary: correct the reference now; behaviour is the runner's call | F-127 | none | XS | Accepted | Reference and code agree |
| 7.10 | Copy: the timeout advice, the size echo, "Stremio" | F-133 | none | XS | No response yet | vitest pins the wording |

## WP-8: After the cut, or 1.0.x

| # | Work package | Findings | Disposition |
|---|---|---|---|
| 8.1 | Fold the filter's re-judge state into one owner (one slice) | F-123 | Late 1.0 or 1.0.x |
| 8.2 | The 50M import and what it finds | F-112 | 1.0.x (owner, 2026-12-22) |
| 8.3 | Record the deferral of the three ranking features | F-134 | A decisions file |
| 8.4 | Branch and stale pull-request clean-up | F-135 | Owner, when convenient |
| 8.5 | `[sources]` in `deny.toml`; `check sources` in CI | F-136 | Backlog |
| 8.6 | A low-disk health condition | F-137 | Backlog |
| 8.7 | F-131, F-132 | Held | The runner has the detail and accepted both |

## Leave alone

Checked and sound; no work proposed: migrations and snapshots, the reindex log's guards, the private-infohash rule, parser limits and the fuzz portfolio, bounded queues and search load-shedding, configuration handling, the Legal Notice fact tests, the import pilots' method, the bitmagnet run sheet's design, release provenance.

## Already deferred to 1.1 by the owner; no change proposed

The low-resource mode, scheduled backups, the off and all file-index modes, the unstarted v0.7 tails and v0.8.

## Prior-audit findings still open

F-010 has a slice (X-aud-read-pool) and F-025 has one (X-coldstart-walk). F-012 is 1.1 work. F-026 to F-032 have no slice; this audit proposes none for 1.0. F-003 is owner-only and goes into the sitting in WP-0.5.
