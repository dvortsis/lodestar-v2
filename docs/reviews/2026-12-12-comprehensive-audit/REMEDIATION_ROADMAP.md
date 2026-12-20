# Remediation roadmap (dependency-ordered)

**Baseline:** `963f4fa` (2026-12-12).
**Status:** this is a proposal. Nothing here is authorized or implemented. Every item labelled "owner" needs the owner's decision under `docs/owner-decisions.md` §2.19 and §2.26.
**Dates:** none are given; there is no evidence to base them on.
**Effort scale:** XS/S/M/L, relative.

## Critical path (as approved, today)
```
owner at box (queue 63) → round-1 repeat 2 → [valid ≥100/min?] → G-v06-crawler → R-v1-cut → owner tags rc → 14 RC gates → G-v1 → v1.0.0
                                       └─ no / invalid → undefined (owner "re-decides the number")   ← F-001
```
Everything below is ordered so that work which doesn't depend on the crawler runs now, and work that does depend on it can't stall without anyone deciding.

---

## WP-0: Owner decisions (do first; each is S or XS)
| # | Decision | Findings | Why now | Acceptance |
|---|---|---|---|---|
| 0.1 | Decision tree for round 1 before repeat 2. If repeat 2 is invalid: which venue comes next. If it is valid but below 100/min: (a) ship 1.0 at the measured rate and move 100/min to 1.1 with parity, (b) hold 1.0 for round 2, or (c) ship Aggressive (already authorized, §2.86 O2). Also say whether R-v1-cut may proceed on its other deps. **Not** a request to reopen cloud evidence (D2/D12 settled it) | F-001 | The only unbounded item on the 1.0 path | Answer recorded in `owner-decisions.md`; `R-v1-cut` deps updated or kept with a stated reason |
| 0.2 | F-002 (held) | F-002 | Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). | Owner decision recorded |
| 0.3 | F-003 (held) | F-003 | Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). | Owner action recorded |
| 0.4 | Is notification delivery (X-notify-dispatch) a 1.0 dep, or is the channel UI hidden in 1.0? | F-008 | Avoids shipping a UI that does nothing | Recorded decision; slice deps updated |
| 0.5 | Scheduled backups and low-resource/file-index modes: 1.0 or 1.1? | F-007, F-009 | Owner-set requirements with no slice | Slices added or deferral recorded |
| 0.6 | Register the 10M bench runner (queue 52) **or** approve one non-gating cloud 10M probe within the $295 cap | F-005 | The only way to learn budget misses before the cut | Runner registered or probe approved |
| 0.7 | F-013 (held) | F-013 | Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). | Owner action recorded |

## WP-1: Independent of the crawler; start now in idle slots (4 free, 8 ready per the connector)
| # | Work package | Findings | Prereq | Effort | Acceptance |
|---|---|---|---|---|---|
| 1.1 | Fill idle slots with the open X-sec held-fix slices; run **M8-SEC-2** (API/auth) on current `main`, with a delta review at the RC; fix the fuzz-target count in M8-SEC-1's title | F-006 | none | M (review), S each (fixes) | M8-SEC-2 merged before G-v06-crawler; no X-sec slice unstarted while a slot is idle |
| 1.2 | Weekly soak-screen on `main`; triage nightly real-backend e2e failures | F-004 | none | S | soak-screen green 2 consecutive weeks; real-backend e2e green 7 consecutive nights |
| 1.3 | Upgrade test from a data folder written by v0.5.1 | F-011 | none | S | CI opens a v0.5.1 fixture, migrates, reindexes and serves a known torrent |
| 1.4 | Backup truthfulness and a restore drill: Overview row text, a backup→restore→reindex→search test, a guide recommending off-volume backups | F-007 (1–3) | none | S | Drill test green; no dead-end call to action |
| 1.5 | Remove or relabel inactive calls to action (alerts, query logging, uTP row bound to `dht.utp`, the Appearance help claim) | F-008, F-024, F-009 (help text) | 0.4 for alerts | S | vitest pins the wording; Settings uTP state equals `dht.utp` |
| 1.6 | Read-connection contention: measure first | F-010 | none | S (measure); M (pool if needed) | search p95 unchanged under a concurrent cold Insights read or export |
| 1.7 | Persisted fuzz corpora and a longer nightly fuzz on untrusted-input parsers (feeds M8-SEC-1) | F-016 | none | S | Nightly job with a kept corpus |
| 1.8 | Make `ci-ok` and the M8-PERF-3 record agree (add search-latency and filter-budget, or correct the text) | F-015 | none | XS | One consistent statement |
| 1.9 | Refresh `docs/handoff.md` and `build-plan.md` §0 against §2.85–§2.103 (politeness, advisories, v0.5.2, publish gate) | F-014 | none | S | Both dated within 7 days of R-v1-cut and consistent |
| 1.10 | Small fixes: `disk_free_bytes` (F-019), snapshot free-space check outside the updater plus a count cap (F-018), `tz` sent from the client (F-023), GB parsing in Filters (F-022) | F-018, F-019, F-022, F-023 | none | XS–S each | Each finding's acceptance in `FINDINGS.csv` |

## WP-2: Before R-v1-cut (some depend on WP-0)
| # | Work package | Findings | Prereq | Effort | Acceptance |
|---|---|---|---|---|---|
| 2.1 | 10M probe or bench-10m run, plus the vs-bitmagnet run sheet | F-005 | 0.6 | M | A JSON report for every §3 row at 10M before the cut; run sheet merged |
| 2.2 | Release provenance: pinned toolchain, SBOM, provenance attestation | F-021 | none | S | Release assets include the SBOM and attestation |
| 2.3 | Pin the Unraid TemplateURL per release; release notes describe the one-way 0.5.1→1.0 migration and a back-up step | F-020 | none | XS | The template resolves to the same release |
| 2.4 | Owner walkthrough, first run to copied magnet (queue 26), before M8-DR | F-025 | none | S | Notes triaged |
| 2.5 | Scheduled backups and low-resource mode, if 0.5 chose 1.0 | F-007 (4), F-009 | 0.5 | M each | Built and in G-v1-10m and G-v1-design |

## WP-3: After 1.0 / 1.1 (planned, not blocking)
| # | Work package | Findings | Note |
|---|---|---|---|
| 3.1 | Retire losing crawler switches and split `dht/src/node/actor.rs` | F-012 | Only **after** the 1.1 attribution study (§2.86 O1) |
| 3.2 | F-026 (held) | F-026 | Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). |
| 3.3 | Make `Store::connection()` crate-private behind store methods | F-027 | Incremental |
| 3.4 | Optional items: compile Nostr/Lemmy out of release builds; env-var list from the schema; `closest` via `select_nth_unstable` if a profile shows it hot; `<bdi>`; sweep stale markers | F-028–F-032 | Backlog |
| 3.5 | Track the `main` red-rate; a scheduled advisory job | F-017 | Accept for now |

## Leave unchanged (positive assurances)
- **Storage and data integrity:** forward-only, single-transaction migrations with a snapshot; batched v1/v2 dedup; index watermarks in Tantivy commits; store-behind-index repair.
- **Write path:** disk-full and busy retry holding one failed batch.
- **API security:** session guard that fails closed, CSRF and same-origin checks, CSP, request logs without URIs.
- **Updates:** signed update manifest with embedded keys that match `packaging/keys`.
- **Supply chain:** cargo-deny in `ci-ok` with no ignores; actions pinned by SHA; the licence allowlist.
- **Containers:** distroless digest-pinned image; compose bound to 127.0.0.1 by default.
- **Testing:** axe and keyboard coverage; doc-example tests; the release-parser golden corpus.
- **Process:** the fixed-sleep ban is followed and flakes are root-caused.
