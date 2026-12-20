# Evidence index

**Revision:** `963f4fa86db8b133c2f93832b4f96805e6e371dd` (`main`, 2026-12-11T21:35Z)
**Audit date:** 2026-12-12 (UTC)
**Environment:** cloud container, Linux, 4 vCPU, 15 GB RAM, cargo 1.97.0, node 22.23.5. The clone is shallow (237 commits).
**Rules for this index:** it holds no secrets, and no detail of a held security finding. Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). Paths are relative to the repository root. `path:line` refers to the revision above.

The audit's specialist working reports are not published. Their findings are merged into `FINDINGS.csv`.

| ID | Class | Source | What it shows | Result / limitation |
|---|---|---|---|---|
| E-000 | E2 | `git status`, `git rev-parse HEAD`, `git log` | Baseline revision. The tree was clean at the start; the only change since is the untracked `audit-report/` | Shallow history |
| E-001 | E1 | `cargo fmt --all --check` (repo root) | Formatting baseline | exit 0 |
| E-001a | E1 / blocked | `cargo test --workspace --no-fail-fast -j 3`, target outside the repository | Full baseline test run | **Blocked by the environment, not by the product.** The run used 59 GB of debug artifacts, filled the session's disk, and the linker died with SIGBUS while linking `lodestar-api` test `provenance`. No test results. The build folder was deleted |
| E-001b | E1 | `cargo test --no-fail-fast -j 4` on the 10 core crates (bencode, metainfo, dht, peer-wire, utp, store, search, filter, release-parser, classify), with `CARGO_INCREMENTAL=0` and `CARGO_PROFILE_{DEV,TEST}_DEBUG=0` | Core-crate baseline | Pass: 111 suites, 2,496 passed, 0 failed, 26 ignored (exit 0, 2026-12-12T00:20Z–00:30Z) |
| E-002 | E3 | Status connector (`plan_meta`, `plan_gates`, `plan_owner`, `plan_crawler`, read 2026-12-12T00:02Z); `runner/slices.yaml`; `runner/dashboard.yaml` | Gate status; the owner queue; 4 slots free with 8 slices ready; 39 of 134 R-v1-cut deps open | The connector derives state from PR titles. Some older pages of closed PRs were unavailable |
| E-010 | E3 | `docs/decisions/2026-12-09-runner-records-r49.md` "Round 1"; `docs/build-plan.md` §0.5; `docs/plan/2026-11-27-revised-path-to-100.md` | Round 1 has no valid day: repeat 1 was invalid and repeat 2 is the last allowed. The rate of record is 12.3/min against a 100/min gate | Raw round data not read |
| E-011 | E3 | `plan_gates`, `plan_crawler` | bitmagnet 316.65/min on lodestar-host (cr-ab-comp-2). None of the 14 gates run on the RC is green | — |
| E-012 | — | held | Supports F-002 and F-003. Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). | — |
| E-013 | — | held | Supports F-002. Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). | — |
| E-014 | — | held | Supports F-003. Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). | — |
| E-030 | E2 | `docs/architecture.md` §10.10.6, §10.10.8; owner §1.6.3 | Backup schedule, settings-import UI and low-resource mode are unbuilt and in no slice | — |
| E-031 | E3 | `docs/review/v1/early/findings.md`; `docs/review/2026-11-13-ui-ux/` | Prior UI reviews and their fix status | — |
| E-032 | E2 | `web/e2e/*keyboard*`; axe CI runs; `locale.svelte.ts:42` | Accessibility coverage | Screen reader checked by emulation only |
| E-033 | E2 | `crates/api/src/insights/stages.rs:1060` (`top_queries: None`); the Start here alerts call to action; the uTP settings row | Calls to action for features that are not active | Parent-verified (top_queries) |
| E-034 | E2 | `crates/search/tests/doc_examples.rs`; `crates/release-parser/tests/golden.rs:14`; Filters editor unit parsing (F-022) | Business-logic tests; GB vs GiB | — |
| E-035 | E2 | `crates/lodestar/src/config.rs:288`; owner §2.39, §2.87 | Defaults | — |
| E-036 | E2 | `crates/api/src/ops.rs:856-857`; `crates/api/src/workers.rs:339-340`; `crates/api/src/filters.rs:8-11` | Purge previews, confirmations, password on filter weakening | — |
| E-037 | E2 | `web/src/lib/features/search/results/results.svelte.ts:100`, `facets/facets.svelte.ts:69`, `live/live.svelte.ts:90,130` (`tz: null`); `crates/search` tokenizer | Time-zone handling; i18n | Parent-verified (`tz: null`) |
| E-038 | E2 | `docs/handoff.md:106`; `docs/build-plan.md:58`, `:394`, §0.1 dated 2026-11-12 | Stale plan text against §2.85 and §2.93 | Parent-verified (`handoff.md:106`) |
| E-039 | E3 | Owner queue item 26 | No session with the target audience yet | — |
| E-040 | E2 | Line counts by crate, production vs test (`find crates -name '*.rs'`, split on `#[cfg(test)]` and `tests/`) | About 361k production lines; core engine about 109k | — |
| E-041 | E2 | `crates/api/src/lib.rs:89`; `crates/api/src/search.rs:891`; `crates/lodestar/src/services.rs:665`; `docs/architecture.md:182` | Single read connection behind a mutex | Parent-verified |
| E-042 | E2 | `Cargo.toml`, `Cargo.lock` (466 packages, 22 crates at more than one version) | Stack and reuse | `cargo metadata --offline` failed (`bumpalo` not cached) |
| E-043 | E2 | `crates/store/src/schema.rs:13-35,1225-1450`; `crates/store/src/lib.rs:914-1060,2214-2245`; `crates/search/src/index.rs:1-10` | Data integrity design | — |
| E-044 | E2 | `crates/bencode/src/decode.rs:19-93,286`; `crates/metainfo/src/info.rs:377,525-555`; `crates/dht/src/krpc.rs:231,411` | Protocol handling | No live interop test run |
| E-045 | E2 | `crates/dht/src/routing.rs:427-434` | `closest` sorts the whole table | — |
| E-046 | E2 | Workspace lints (`unsafe_code = "forbid"`); unwrap and TODO counts | Code quality | Clippy not run |
| E-047 | E2 | `crates/dht/src/node/actor.rs` size; slice ownership counts; `crates/api/src/filters.rs:3796-3812` | Hotspot and coupling | — |
| E-048 | E2 | `crates/lodestar/src/config.rs:21-133,405-431,955-1125`; `settings/mod.rs` | Configuration precedence | — |
| E-049 | E2 | `docs/architecture.md:39,182,268,1937`; `crates/sources-feeds/src/{nostr,lemmy}.rs`; `sources-irc` has no dependents | Drift and dormant code | — |
| E-050 | E2 | `docs/security/v1/` (reviews 4, 5, 7, 8 only); `runner/slices.yaml:1353` (M8-SEC-1 says "27 targets"; `fuzz/fuzz_targets` has 59) | Security review progress | Confirmed in the reciprocal review |
| E-051 | E2 | API router `crates/api/src/lib.rs:112-152`; `auth/http.rs:103-160`; CSRF and `same_origin_json`; `settings.rs:370-382,864-904` | Authentication and CSRF controls | Sampled |
| E-052 | E1/E2 | advisory-db (shallow clone, 2026-12-11) matched against `Cargo.lock` (438 registry crates) and `fuzz/Cargo.lock` with `python3 -I`; `deny.toml`; `ci.yml:849-865,1079-1082`; `rust-toolchain.toml` | No RustSec matches; cargo-deny gates `ci-ok`; toolchain pinning per F-021 | npm not audited by tool |
| E-053 | — | held | Supports F-013. Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). | — |
| E-054 | E2 | About 12 user-doc claims sampled against code (CLI subcommands `cli/mod.rs:74-155`, environment variables, updates off by default) | Accuracy of the user docs | Sample only |
| E-055 | E2 | `ci.yml:183-195`; `deny.toml:14-19`; release targets | Platforms | — |
| E-056 | E2 | Dockerfile (digest-pinned, distroless, `--locked`); `docker-compose.yml` (127.0.0.1); `packaging/unraid/lodestar.xml:4` (`:latest`, TemplateURL on `main`) | Packaging | No clean install executed |
| E-057 | E2 | `crates/update/src/keys.rs:15-19` (the same keys as `packaging/keys`); per-step store migration tests V13–V20 | Update authenticity; migrations | No v0.5.1-written fixture |
| E-058 | E2 | Docker `HEALTHCHECK`; `http.rs:84-86` (`/healthz`, `/metrics`); `docs/operations.md` | Supportability | — |
| E-059 | E2/E3 | `infra/aws/expiration-guard/deployed/index.py:19-65`; `owner-decisions.md:820,850-852` | Cost controls | No AWS calls made |
| E-060 | E2 | Test inventory (9,310 tests; 268 `proptest!`; 59 fuzz targets, 43 seeded; 126 Playwright specs); `ci.yml` fuzz job (see F-016) | QA portfolio | — |
| E-061 | E2/E3 | Nightly search-latency log; `dashboard.yaml:2479-2499`; two bench-10m runs (cancelled after 24 h, no runner) | Performance evidence at 200k; nothing at 10M | — |
| E-062 | E2 | `docs/operations/imports/pilots/smoke/results/magnetico-100k-run1.json`; `crates/search` facet tests `facets/tests.rs:807-811` | Scale tested to 100k only | The facet figure at 1M is a projection |
| E-063 | E2 | `pool.rs:267`; `worker/runtime.rs:283-286,349-351` | Bounded queues | — |
| E-064 | E2 | `crates/search/src/cache.rs:12-45,71-84` | Cache bounds | — |
| E-065 | E2 | `crates/store` `snapshots.rs:1-64`; `schema.rs:1427-1496`; `crates/update/src/engine.rs:1537-1563` | Snapshot lifecycle; the updater's free-space check | — |
| E-066 | E2 | `writer.rs:643-661`; `main.rs:658-713` | Failure handling | — |
| E-067 | E2 | `writer.rs:1801-1822`; `crates/search/tests/store_behind.rs` | Recovery | — |
| E-068 | E2 | `crates/lodestar/src/cli/backup.rs:1-80,255-280`; `tests/cli.rs:120-168`; `web/src/lib/features/settings/overview/logic.ts:263` | Backup and DR gaps | Parent-verified (the Overview row is hard-coded) |
| E-069 | E2 | `crates/lodestar/src/ops.rs:166`; `crates/api/src/insights/stages.rs:731`; `system/info.rs:259-270` | `disk_free_bytes` is always None | Parent-verified |
| E-070 | E2 | `LICENSE`; `Cargo.toml:11`; `web/licenses/allow.json`; `web/licenses/rust.json` | Licences | Not legal advice |
| E-071 | E2 | soak-screen runs (failed on all 6 `release/v0.5.2*` pushes; never runs on `main`); count of PRs since rc.4 | Qualification debt | — |
| E-072 | E2 | `crates/crawler-sim/tests/e2e_search.rs:1-23`; `e2e.yml:265-300,520-640` (real backend, nightly; 6 of the last 20 failed) | Integration coverage | — |
| E-073 | E2 | `main` CI, the last 100 runs (26 red: 11 RustSec and yanks, all fixed by #1368, #1369 and #1379; macOS runners never assigned); `docs/decisions/*flake*` | Regression history | — |
| E-074 | E2 | Markers: 5 tagged TODOs; 105 non-test `allow(dead_code)`; stale retirement markers | Temporary implementations | — |
| E-075 | E2 | `ci.yml:1079-1082` (the `ci-ok` needs list leaves out search-latency and filter-budget); `docs/decisions/2026-11-28-M8-PERF-3.md` | Non-blocking performance gates | Parent-verified (`ci-ok` list) |
| E-090 | — | Reciprocal review round (each specialist reviewed another's report) | Corrections: F-012 to P3; F-028 (IRC not linked); F-018 narrowed; cloud evidence already decided (D2/D12); the 45 W cap is lifted | — |
