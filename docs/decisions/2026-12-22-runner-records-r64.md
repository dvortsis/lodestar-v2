# Runner records r64 decisions

Covers the owner's answer on the add-ons (`docs/owner-decisions.md` §2.123, item 3), the 2026-12-22 audit's report and its corrections to the records, and the slice history since r62 (#1521 to #1634). r63 took the plan changes.

## Owner decision recorded
- **The torrent cache and the add-ons that are built but not connected wait for 1.1** (owner, 2026-12-22, about 03:20Z). First "Add some to 1.0", then, asked which: "I changed my mind. Let's save them for 1.1". This closes owner queue item 73.
  - **Held for 1.1:** X-consent-gate-lift-external, and a new slice, **X-plugins-connect**, which registers the other plug-ins, each behind its consent class.
  - **The count is 20 manifests in 19 modules, not 19 manifests:** Nyaa's module also holds Sukebei. Read from `crates/sources-plugins/src/` against `crates/lodestar/src/services.rs`, which registers the DHT and three of the 23 manifests. The slice's notes name them.
  - **StashDB and ThePornDB** are on hold in their own code until the owner's terms check of each service, so X-plugins-connect's step 0 keeps them apart.
  - **AnimeTosho isn't one of them.** The runner dropped it on 2026-11-04, and had told the owner otherwise.

## The audit's report
- **It is in [`docs/reviews/2026-12-22-comprehensive-audit/`](../reviews/2026-12-22-comprehensive-audit/FINAL_AUDIT_REPORT.md),** from the audit's branch, with these changes by the runner: the exact cloud spend, CI run numbers, and wording about held findings beyond id, severity, surface and status are taken out. It holds the report, the findings (F-101 to F-137), the 58-area coverage, the evidence index and the roadmap. Like [the first audit's](../reviews/2026-12-12-comprehensive-audit/FINAL_AUDIT_REPORT.md), it is a review record, not a plan.
- **Accepted:** every finding but the part of F-105 below. r63 has the plan changes.
  - **F-102 with one change:** the 24 h run goes on testerbox, a physical machine, so its step 1 (the CPU steal screen) isn't needed.
  - **F-131 and F-132 (both P3, held)** are named by id, severity and surface only.
  - **F-114, F-118 to F-121, F-123 to F-130, F-133, F-134, F-136 and F-137** become small slices or docs, behind the cuts' dependencies. X-release-paths has F-118, and X-flake-pacer-clock part of F-129.
- **Declined:** asking the owner whether the security release waits for the six important held fixes (part of F-105). §2.107 already says it doesn't.

## The audit's corrections to the records
- **F-115, merged ids with no `runner/slices.yaml` entry:** the recount is 69 since #1519, and about 310 since the repository began.
  - **The merge history is their record.** The list below names the 69.
  - **One entry is added,** because a dependency needs it: X-sec-PURGE-H1-H5 (#1574). It fixes a blocking held finding, and R-sec-cut takes every one of those.
- **F-115, G-import-50M reads as done** because #1545, which added only its run sheet, carries the gate's id.
  - **Neither `state_override` nor a title rule can undo that:** the connector applies an override only to a slice it doesn't already count as merged.
  - **What shows it right now:** the gate's row has its own status, and the roadmap step an override. The slice itself still counts as merged.
  - **What the connector needs:** an override that wins over a merged PR, or a list of PRs that carry an id without finishing it.
- **F-115, the rest:** owner queue item 51 is removed (its branch is gone). The roadmap's `tag`, `unhold`, `v06` and `i50` steps, four phases, and `docs/build-plan.md` §0.0, §0.1 and §0.9 say what is true on 2026-12-22. `docs/handoff.md` has the current slot count and required checks.
- **F-116:**
  - **`ext:e2e-green-nights`** is new, on R-v1-cut: seven green nights in a row. The first was 2026-12-21.
  - **X-aud-fuzz-corpus is closed.** #1534 delivered it: ten minutes a target every night, with corpora only `main`'s scheduled run can save.
  - **Owner queue items 75 to 77 are new:** the Windows test machine, the Linux test machine, and the release branch with its first candidate tag. Items 78 and 79 carry the two open questions below.
  - **`ext:import-host` waits on the runner, not the owner:** the runner posts each run to testerbox.
- **F-117:** 95 rows in the eight tables of `docs/security/v1/` go from `held` to `fixed on main, held`, the README's own wording. Each fix is a merged PR that names the finding, or, for S8-33, a merged record that says it is closed on `main`.
  - **Twelve rows stay `held`:** S5-05 to S5-09, S6-01, S6-04 to S6-07, S6-09 and S8-42.
  - **Two new slices, both on R-v1-cut and G-v1-security,** for important held findings that no slice named: X-sec-S6-01-09 (S6-01, S6-04 to S6-07 and S6-09), which fixes each one or shows the merged fix, and X-sec-PURGE-H4 (PURGE-H4). Detail is held.
- **From r63's reviewers:**
  - G-v1-crawler's note drops the second round on the better arm (§2.123).
  - The bitmagnet gate's target names memory under search load.
  - The owner's note no longer asks for `web-ok` and `e2e-ok`: both are required.
- **Already fixed by r63:** CR-R1, X-sec-cr-cmp06, the crawler steps, the note cut off at `#811`, the missing owner decisions, and the four required checks in `runner/README.md`.
- **A superseded sentence:** `2026-12-21-X-aud-release-provenance.md` says the runner confirms the wider permission rule and flags it to the owner. The owner confirmed it on 2026-12-21 ("Allow it"): `package-attest` may hold `id-token: write` and `attestations: write`, beside `publish`.

## Slices since r62, by topic
Held findings are named by id only. Their detail is held until a release with the fix is published (`docs/security/v1/README.md` §5).

### Import, rebuild and the 50M gate
- **#1521 G-import-10M:** R3c's results; the gate passes.
- **#1525, #1528, #1532, #1538 G-rebuild-10M:** the run sheet and its revisions r2, r3 and r4.
- **#1541 G-rebuild-10M:** the results; it passes on correctness and resilience.
- **#1537 X-rebuild-swap-mem:** the rebuild's swap catches up in bounded memory.
- **#1540 X-delete-weight-lite:** a lighter delete target for the search index.
- **#1544 X-rebuild-scale:** the swap's catch-up stops at the head it found.
- **#1552 X-rebuild-scale-mem:** where the rebuild's memory goes; measurement only.
- **#1558 X-rebuild-scale-cpu:** a merge cap, and a rebuild leaves cores to search.
- **#1545 G-import-50M:** the run sheet only.
- **#1546 X-import-merge-reindex:** new sources and public flips reach the index.
- **#1548 X-docs-magnetico-ro:** a read-only Magnetico import option in the docs.
- **#1550 X-reindex-log-prune:** the reindex log is pruned behind its readers.
- **#1556 X-index-watermark-guard:** an index the log was pruned past is resynced at start.
- **#1559 X-crfix-store-import:** verified metadata upgrades imports; dead import jobs read as interrupted.
- **#1561 X-importer-proxy-login:** the Bitmagnet importer signs in to its SOCKS5 proxy.
- **#1562 X-reindex-dedupe:** the catch-up skips entries it has covered.
- **#1563 X-import-verify-refetch:** imported, unverified torrents get their verified metadata.
- **#1586 X-import-recovery-sheet:** the run sheet for one recovery-rate run on testerbox.
- **#1617 X-pilot50m-cold-503:** the 50M driver records a cold 503 and carries on.
- **#1618 X-indexer-start-retry:** the indexer starts without store errors.
- **#1619 X-cold-search-503:** the first search on a cold 47M index answers.
- **#1621 X-import-throughput:** the import's write leg uses more than one core.
- **#1627 X-warm-log-events:** the index warm-up logs what it read and why it stopped.
- **#1630 X-rejudge-prefetch-count:** an early prefetch reader isn't counted back in.
- **#1631 X-drain-slowdown:** the drain after an import is as fast as before.
- **#1634 X-pilot-diag:** the drivers survive a prelude error, and sample CPU and progress in the drain.

### Search
- **#1557 X-search-tokenizer-prefix:** the tokenizer picks its path from the whole text.
- **#1581 X-sig-variants-index:** each payload signature variant is indexed (search schema 9).
- **#1605 X-search-gate-followups:** facets and suggestions share the search slots.

### Content filter
- **#1560, #1564 X-pack-switch-prompt and -b:** filter changes act on stored torrents at once, and search serves what has been judged.
- **#1566, #1569, #1573, #1578 X-pack-switch-scan to -d:** a pack switched on scans the library instead of judging it all again.
- **#1585 X-pack-scan-followups:** scan generation repair, and tests against older versions.
- **#1567 X-sig-change-aside:** a signature change puts its stored matches aside at once.
- **#1568 X-rejudge-parallel:** the core re-judge runs on reader threads.
- **#1584, #1595 X-filter-clock-aside and -b:** time-driven changes and relative dates follow the clock.
- **#1587, #1601 X-pair-keys and -b:** hybrid pair records in a keyed format (store V26), and snapshots keep only the ones they need.
- **#1611 X-pair-key-folder:** a pair key opens through a linked folder; `main` is green on macOS again.
- **#1610 X-aud-filters-gb:** the Filters editor reads sizes as search does.

### Notifications and Insights
- **#1565, #1572, #1580 X-notify-dispatch, -b and -c:** alerts, update news, signed webhooks, health notifications and the digest are sent.
- **#1592 X-notify-docs:** the guide for them, and what TZ sets.
- **#1583 X-core-gate-progress-ui:** Insights shows the core re-judge's progress.
- **#1588 X-core-gate-stalled-severity:** a stuck re-judge shows as an error.
- **#1591, #1594 X-digest-core-gate-line and X-core-gate-stuck-copy:** the digest and Insights word it correctly.
- **#1598, #1600 X-ui-copy-joins and X-secret-set-refresh:** copy joined per language; a generated signing secret shows as set at once.
- **#1596, #1599 X-windows-tz and X-tz-image-check:** Windows and the image use the right time zone.

### Workers and chaos
- **#1571 M8-CHAOS-1:** the chaos harness, with two findings.
- **#1575 X-cluster-funnel-commit:** a commit whose lease expired meanwhile is counted once.
- **#1577, #1589 X-cluster-reconcile-keys and -b:** leases return to their holders after a restart, and a reconnecting worker learns which ended.
- **#1582 X-worker-id-rollback:** worker ids stay unique across a restore.
- **#1620 X-serve-orphan-child:** a serve child stops when its supervisor dies, on every Unix.

### Security and content-safety fixes (ids only)
- **#1522 X-sec-S2-11-tests:** S2-11's tests.
- **#1523 X-sec-S1-25:** S1-25.
- **#1529, #1543, #1549 X-sec-S1-46, -b and -b-2:** S1-46 and its follow-up.
- **#1533 X-sec-S1-47:** S1-47.
- **#1530 X-sec-S3-06:** S3-06, S3-07, S3-21.
- **#1536 X-sec-S3-20:** S3-20.
- **#1539 X-sec-S4-lists-api:** S4-01 to S4-04, S4-08, S4-11.
- **#1555 X-sec-S4-07-10-12-13:** S4-07, S4-10, S4-12, S4-13.
- **#1597 X-sec-S4-09-c:** S4-09, part 3.
- **#1606 X-sec-S4-05-06-14:** S4-05, S4-06, S4-14.
- **#1524 X-sec-S6-18b:** S6-18's second part.
- **#1535 X-sec-S6-10:** S6-10, S6-13, S6-14.
- **#1553 X-store-blob-checks:** S6-25.
- **#1551 X-companion-sandbox-start:** the companion's sandbox level at each start, after S6-16.
- **#1527 X-sec-S8-33-38:** S8-34 to S8-36, S8-38.
- **#1612 X-sec-S8-37:** S8-37.
- **#1593 X-sec-S8-39:** S8-39.
- **#1570, #1576 M8-PURGE and -b:** the purge and isolation audit.
- **#1574 X-sec-PURGE-H1-H5:** PURGE-H1, -H2, -H3, -H5.
- **#1579 X-sec-PURGE-H6-H9:** PURGE-H6 to -H9.
- **#1526 X-sec-cr-release:** INFRA-01 to INFRA-04.
- **#1531 X-crfix-api-keys:** APISEC-01, APIFEAT-05.
- **#1547 X-sec-cr-filter-ui:** APIFEAT-02, WEBFEAT-02.

### Audit slices, release and CI
- **#1534 X-crfix-ci-tests:** TEST-04 to TEST-06 and INFRA-08; the nightly fuzz run and one pinned compiler.
- **#1542 X-crfix-main-red:** legacy zstd frames refused, and the macOS FIFO tests fixed.
- **#1554 X-fuzz-remote-blob-cap:** one fuzz target's cap fits its allocation limit.
- **#1603 X-ci-main-concurrency:** main runs drop superseded heavy jobs; drift checks run on every merge.
- **#1604 X-aud-inactive-cta:** the UI stops inviting users to turn on features that do nothing yet.
- **#1607 X-aud-restore-drill:** a backup, restore, reindex and search test.
- **#1622 X-aud-unraid-pin:** an Unraid install stays on its release.
- **#1623 X-aud-bitmagnet-runsheet:** the bitmagnet comparison's run sheet.
- **#1624 X-aud-backup-truthful:** the backups row and guide say what exists.
- **#1625 X-aud-release-provenance:** a pinned toolchain, an SBOM and an attestation for releases.
- **#1626 X-aud-e2e-nightly:** the nightly browser suite's failures explained and fixed.
- **#1632 X-sbom-version:** release SBOMs name the release version.
- **#1613, #1614, #1629 X-macos-tests-b-hang, X-test-race-followups and X-flake-scan-clock:** test hangs, races and clock flakes fixed.
- **#1609 X-e2e-settings-baseline:** the Settings screenshot matches again.
- **#1602 X-setup-facts-regen:** the setup facts regenerated.
- **#1590, #1608 X-dra-companions-nav and X-dra-search-home:** DR-a-22 and DR-a-12, two polish findings of the design review.
- **#1615 X-duet-merges:** Duet's merge permission, which ended on 2026-12-22 (§2.121).
- **#1616 X-audit-report:** the first audit's report.

## G-import-50M so far
- **The first full run (2026-12-20) didn't pass.** It stored 46,756,786 torrents, all searchable, and merged rows' sources were found 50 of 50 for each leg.
  - **Over their lines:** 403.9 stored a second end to end (line 2,000); 658.6 B a torrent for the torrent index (line 560); and the first cold file search answered 503.
  - **Within them:** the file index, SQLite and idle memory.
  - **The larger index is content, not leftovers:** step 0 of X-index-bytes found no backlog of deleted documents to clear.
- **The second full run started on 2026-12-21** at `696fc2af`. It waited only for the driver's cold-step fix, not the throughput fix (owner, 2026-12-20: the fastest path).

## §2.26 calls (performance and UX; the runner's)
- **Log event names, filters:** 1,984 B to 2,304 B (#1595).
- **Log event names, search:** 2,956 B to 3,178 B (#1627).
- **A suggestion waits at most 250 ms for a search slot** (#1605).

## §2.19 flags (refinements of owner decisions; the runner flags them to the owner)
- **#1603:** a superseded main run drops its pending heavy jobs, and `ci-ok` alone gets `actions: read`.
- **#1608:** where the Search home's health line sits, and what that costs on a phone.
- **#1610:** `GET /filters` lists older KB to TB rows in their written-out binary form.
- **The second 50M run's keep rule is wider:** its store is also kept if the driver stops at its time limit with all three legs in.
- **X-ci-ok-allowlist (#1636, in review):** a superseded main run whose job never got a machine still passes, since a newer run covers it. Once it merges, nightlies go red when macOS machines are short.

## Follow-ups
- **Decide what macOS runs are for** (F-108): it isn't a shipped platform.
- **X-release-paths** also gives `sbom_version.py` one error line for input that isn't an object or nests too deeply.
- **Watch, seen once each:** a Settings route test in the web e2e suite, and a DHT read-only test on Windows that ran out of sockets.
- **`docs/architecture.md` §10.12** is out of date on the rule editor.
- **The size budgets #1534 left to a records PR** (the detail drawer and Insights, in `docs/architecture.md` §10.1 and `runner/standards.md`) aren't changed here.

## Open questions
- **F-122, for the owner** (owner queue item 78): does §2.38 (no qualified legal review) still hold for 1.0?
- **F-135, for the owner** (owner queue item 79): turn on automatic deletion of merged branches, and decide #632, #920 and #1231.
- **G-v1-crawler's host:** §2.85 D2 names lodestar-host, but round 1's setup there was torn down (§2.112), and the qualifying run is on testerbox. It stays open until G-cr-qual's result.
