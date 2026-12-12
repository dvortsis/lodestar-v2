# Runner records r50

The runner session's records from 2026-12-09 to 2026-12-12, after r49 (#1385). Building is the Duet builder's (`docs/owner-decisions.md` §2.106); the calls below are the runner's, under §2.19 and §2.26, unless they name the owner. Duet records its own slices' decisions in their PRs.

## The 2026-12-12 audit of `main`
**The owner decided:** "Pass the report to the agent runner to update the project plan." (2026-12-12, relayed by the audit session). The audit read `main` at 963f4fa8 against a 58-area framework. It found 32 items: 3 P1, 7 P2, 17 P3 and 5 P4, with no new P0 and no new blocking or important code-level security flaw. The runner treats it as review input, not as owner decisions. It checked these claims against `main` before placing them:
- `disk_free_bytes` is hard-coded `None`;
- search sends `tz: null`;
- the fuzz directory holds 58 targets;
- Insights' `top_queries` is always `None`;
- the Settings Overview's backup row leads to General;
- `ci-ok` doesn't need the search-latency or filter-budget jobs;
- only the main ruleset exists.

### Placed as slices (`runner/slices.yaml`, placement `X-aud-*`)
| Finding | Slice | Before R-v1-cut |
|---|---|---|
| F-004 | X-aud-soak-screen-main, X-aud-e2e-nightly | yes |
| F-011 | X-aud-upgrade-v051 | yes |
| F-007 (items 1 to 3) | X-aud-backup-truthful, X-aud-restore-drill | yes |
| F-008, F-024, F-009 (help text) | X-aud-inactive-cta | yes |
| F-023 | X-aud-search-tz | yes |
| F-022 | X-aud-filters-gb | yes |
| F-021 | X-aud-release-provenance | yes |
| F-020 | X-aud-unraid-pin | yes |
| F-005 (run sheet) | X-aud-bitmagnet-runsheet | before G-v1-vs-bitmagnet |
| F-010 | X-aud-read-pool | fill work |
| F-016 | X-aud-fuzz-corpus | fill work, before M8-SEC-1 if it can |
| F-019 | X-aud-disk-free | fill work |
| F-018 | X-aud-snapshot-space | fill work |

The slices named "yes" are new dependencies of R-v1-cut. They fix wrong results, upgrade safety or release hygiene that a 1.0 user would meet, and none needs the crawler. The rest is fill work: what hasn't merged by the cut moves to 1.1, like Track U. **Flagged to the owner (§2.19)**, with two costs:
- X-aud-e2e-nightly's seven green nights add at least a week before the cut once its fixes land;
- X-aud-inactive-cta's alerts part follows item 68, and hides the alerts step if there's no answer by the cut.

Corrections from the review of this PR:
- X-aud-filters-gb keeps stored rules in `Units::Stored` (X-units-typed, §10.12), so existing content-safety rules keep their match set; only what the user types reads like the search bar.
- X-aud-search-tz sends the UTC offset in minutes, the API's form.
- X-aud-unraid-pin addresses the `:latest` image tag, not only `TemplateURL`, and leaves the 1.0 notes to M8-DOC-4.
- X-aud-backup-truthful records its row as a §10 deviation pending item 69.
- Slices that share files say "one at a time with" each other.
- X-logscrub-11 is also a dependency of G-v1-security.

### Plan changes
- **M8-SEC-2 no longer waits on WK-G (F-006).** It reviews current `main`. The workers API stays in M8-SEC-6, which still waits on WK-G, and the Workers screen is in G-v1-security's delta review to the RC. **Flagged (§2.19).**
- **M8-SEC-1's title** reads 58 fuzz targets, not 27.
- **`docs/build-plan.md` §0.0 and `docs/handoff.md` (F-014).** A dated current-state block is added, and the stale lines are marked as superseded:
  - politeness is second to throughput (§2.85), and the safety rules are unchanged;
  - v0.5.2 is not released, and the next public release is 1.0 (§2.93);
  - no RustSec advisory was open on 2026-12-11;
  - the image publish is gated.
  The architecture body drift the audit lists (§3 against §19, §8's watermark location, the librqbit item) is left to M8-DOC-2.
- **The dashboard's notes** drop the 2026-12-06 pause and say who builds and where round 1 stands.

### To the owner queue
- Item 66: round 1's decision tree (F-001).
- Item 67: what to do for v0.5.1 users until 1.0 (F-002). The runner checks privately whether any fixed finding affects v0.5.1 and tells the owner directly.
- Item 68: notifications in 1.0 (F-008).
- Item 69: scheduled backups, the low-resource mode and the file-index modes, 1.0 or 1.1 (F-007, F-009).
- Item 70: the 10M measurement (F-005).
- Item 71: rulesets (F-013).
- Item 20 is reworded (F-003); the runner gives the owner the list directly.

### The owner's answers (2026-12-12, `docs/owner-decisions.md` §2.107)
The owner took the runner's recommendation on items 66 to 71. Items 66 to 70 leave the queue; item 71 and item 20 stay, because only the owner's account can do them. What changed:
- **R-v1-cut** drops G-v06-crawler, and so do M8-SEC-1 and M8-DOC-3a, which reached the cut through it. **G-v1-crawler** depends on CR-COMB in place of G-v06-crawler, keeps G-v06-crawler's thresholds and still has to pass on the release candidate; CR-COMB reaches `release/v1.0` before it runs, and promotes the better arm if none qualifies.
- **A security notice** goes into `README.md` and chapter 2 of the guide (revision 3.22). It names no finding, and it tells readers to keep the web page on the home network and use a VPN from outside.
- **R-sec-cut** (new gate, placement `ws-m8-release`): one security release for v0.5.1 users, cut from `main` once every held fix for a blocking finding (with its follow-ups) and X-aud-upgrade-v051 have merged. The list goes by severity, merged or not, so it says nothing about which findings touch v0.5.1. For this release the owner's bar refines §2.98's "no open held findings": important held fixes still open at the cut ship in 1.0 (runner's reading). It carries P-v052-cut's checks (manifest, upgrade smoke, rollback check) plus a 24 h Linux soak on lodestar-host when it's free. The version is chosen at the cut under §2.98; `release/v0.5.2` stays frozen. The notice comes off when it ships.
- **Alerts** (X-notify-dispatch, X-aud-inactive-cta): delivered in 1.0 only if X-notify-dispatch merges before the cut; otherwise hidden until 1.1.
- **To 1.1:** the low-resource mode, scheduled backups and the file-index modes. G-v1-10m's title and M8-PERF-1's notes drop the low-resource figures for 1.0.
- **Item 52** (the benchmark runner) is the route to the 10M numbers; no cloud 10M run.
- **Item 20:** the owner deletes the runner's branch list first, then sends the runner's follow-up request, then opens the advisories.

### Corrected or not placed
- **F-001's status:** round 1 has a valid day 1 (below), and day 2 is running. The audit's evidence ended at r49.
- **F-001's pre-start checklist** is mostly in place already: the run sheet's `check-start` (distinct exits, spacing, disk budget, leak tests before, fresh folders, exits checked after the leak tests) and the backup and mover pause before the start. The lessons in "Round 1" below add the rest.
- **F-006's "no X-sec slice unstarted while a slot is idle"** is not a rule the runner can set. Filling slots is the Duet builder's (§2.106), and the owner set when slices open. The runner passed the ordering (held fixes first) to the builder as a recommendation.
- **F-015 (`ci-ok` against the M8-PERF-3 record)** is the builder's call, because adding a job to `ci-ok` changes every PR's merge path. The runner's recommendation: add search-latency now (30 of 30 green), and filter-budget after two green weeks since X-filter-budget-undecided (#1400).
- **F-017 (a scheduled advisory job):** the nightly run already checks advisories and caught B-33 on 2026-12-11. It stays backlog.
- **WP-3 (F-012, F-026, F-027) and F-028 to F-032** stay backlog for 1.1 planning. No slices yet; F-012 waits for the 1.1 attribution study (§2.86 O1).
- **Keep unchanged:** the audit's list of strengths stands as is.

## Round 1 (queue item 63)
- **r1-a1/day1-repeat2 is day 1.**
  - The watch ran from 2026-12-09T18:40:05Z to 2026-12-10T19:44:30Z. All three collectors completed their baseline window.
  - The leak tests after the run passed for every arm (2026-12-11T00:54Z to 01:03Z), and the schedules were restored at 01:04Z.
  - §7: the B and A segments are valid. C, the diagnostic arm, read invalid on `fresh_store_at_start`.
  - Assembly: 9,027 samples, with no hour under 98 %. The only tunnel events were start, drill, attempt, restored and stop.
  - The copy-off's 12,818 files matched on read-back.
- **The runner's ruling on C:** a tool artefact that gates no candidate. `gate-round` checks the fresh-store evidence for candidates only. The check measured its one-interval limit from the first scrape that reached the server, not from the process start. C's first scrape came 5 s in, before its server answered, and the next one, a minute later, already read torrents. The tools stay the same for day 2 so the two days compare. X-round1-fresh-store fixes this after the round.
- **Day 2 started at 2026-12-11T15:13:34Z** with the exits swapped. Every check was OK. It ends about 2026-12-12T16:20Z.
- **Run-sheet lessons**, for the next run sheet:
  - after an arm's VPN file is repaired, retest before the drill;
  - the after-tests leave gluetun running, so the exit swap stops it first.

## Main's health (blocker register on `runner-state`)
| Id | Cause | Fixed by |
|---|---|---|
| B-30 | GitHub's macOS runner capacity | capacity came back |
| B-31 | ecdsa 0.17.0 yanked | #1393 |
| B-32 | the macOS flake in `dht::tests::forward_passes_the_pools_reason_to_the_node` | #1394 |
| B-33 | RUSTSEC-2026-0665 in lettre (the file transport isn't built) | #1395, which pins 0.11.26 |
| B-34 | macOS runner capacity again, on #1406's merge | main ran every macOS shard on 1bc84053 |

The unsafe-code guard read "ok" on every check.

## Held detail and its slices
- **LOGSCRUB-10** is fixed by #1392 (X-logscrub-cut).
- **LOGSCRUB-11** (important, log redaction) is new from that slice's reviews. Its fix is the held slice X-logscrub-11. The runner gives the session the detail by message, and no file on any branch holds it.

## Calls on the builder's slices
**Flagged to the owner (§2.19):**
- **#1388:** the Cards list leaves alone any key that a tile's own control already handled, not just ArrowDown from "More".
- **#1391:** BitTorrent's caps also recount when an eviction page would empty the tier. A source's over-cap check counts items seen again, while Usenet's counts new items only.

**§2.26:** keep `RECOUNT_EVERY` at 65,536 for BitTorrent. Its recount costs about 75 ms of memory work and 92 ms against the file per 65,536 ids, three to four times Usenet's per id.

**Follow-ups:**
- X-cards-more-arrowdown-e2e (new);
- X-capacity-collect-allowlist also keeps `dht_peer_capacity_rejections_by_ask_total` (#1390).
