# Runner records r65 decisions

Covers the owner's decisions of 2026-12-22 that had no entry yet (`docs/owner-decisions.md` §2.125 to §2.129), the early security check, the visual audit's plan changes and the slice history since r64 (#1628 to #1667).

## Owner decisions recorded
- **§2.125:** release 0.6.0's 24-hour test runs on testerbox.
- **§2.126:** the Legal Notice step shows a summary, and its wording is approved.
- **§2.127:** eight build sessions. `limits.phase_total` is 8.
- **§2.128:** the early security check.
- **§2.129:** the runner takes care of what it can.

## Security
- **The register is `docs/gates/v1/security/early-check.md`:** 24 findings by id, severity and surface. Detail is held (`docs/security/v1/README.md` §5).
- **The slices** are in `runner/slices.yaml`. All but the repository tooling's (X-sec-SD-18-20) are on R-v1-cut and G-v1-security. X-sec-SD-06 and X-sec-SD-11 bring their own entries in their pull requests; the next records pull request puts them on both gates, and X-va-results-list on R-v1-cut and G-v1-design.
- **X-sec-S6-01-09 is replaced** by X-sec-S6-01, X-sec-S6-05 (in two parts) and X-sec-S6-07. S6-04, S6-06 and S6-09 were already fixed on `main` (#1507, #1505 and #1503). S6-26 is new and fixed (#1667).
- **S5-05 to S5-07 and S5-09** go from `held` to `fixed on main, held` (#1333 and #1362). S5-08 stays `held`: its fix is on `main`, but no record shows the owner's settings step and the follow-up (records r48) as done.
- **FILTER-17 and FILTER-19** (both important; surface: the child-safety core) are new: X-filter17-fix, and X-filter19-fix with X-filter19-fix-b. All are on both gates.
- **Release 0.6.1** comes after 0.6.0 with more security fixes, so there will be more than the one security release §2.107 planned. The next records pull request records that decision, once 0.6.0 is out.
- **X-worker-cutoff-pause is new and on R-v1-cut.** A worker that is cut off stops dialling before its share goes to others. It is a politeness fix found by reading, not a held finding.

## The visual audit
- **The report is in [`docs/reviews/2026-12-22-comprehensive-audit/`](../reviews/2026-12-22-comprehensive-audit/VISUAL_AUDIT.md)** with its findings and scripts, unchanged: 125 findings, 3 of them blocking. It is a review record, not a plan.
- **Placed:** X-va-results-list (VP-1, all three blocking findings; #1664 carries its entry), X-va-dialogs (VP-2), X-va-page-frame (VP-3), X-va-theme-gates (VP-4) and X-va-insights-phone (VP-5). VP-6 to VP-10 are fill work.
- **VA-004:** §10.4 wins over `2026-10-31-S-search-4`. Builder and Natural phrasing are always visible.
- **Declined:** VO-19, and VA-083's part about the red "Turn off" buttons on Filters & Safety. They stay red.
- **For 1.1:** match highlighting and an inline file list (VO-02), and Discover's other sections (VO-21). Tokyo Night light's body text is a contrast fix.
- **On R-v1-cut:** X-va-results-list (added by the next records pull request, once #1664 is on `main`), X-va-dialogs, X-va-insights-phone and X-va-legal-summary. The others are fill work.
- **M8-DR** checks what changed since this audit instead of every screen again.

## Runner calls, open to the owner's veto
- **Web size limits** (§2.26). Each goes to its measured size; the first load of the app doesn't change.
  - Blocklists' first view 30,720 B, sign-in's event names 1,728 B, Insights' overview 51,136 B.
  - Search results 48,192 B, its key commands 3,754 B, Discover 36,689 B and an alert's page 37,111 B: the results list scrolls with the page and cuts no row.
  - The companions settings' parts 35.47 KB and their login and failure messages 3.2 KB.
- **Schema 10 also lists files marked hidden** (BEP 47) in the file index, so a file search finds them. This changes §8's line. X-index-bytes carries it.
- **The size of a torrent in the index:** if it is still over 560 B on testerbox after schema 10, the figure goes to the owner with the options. It doesn't gate 1.0.
- **CI (X-ci-trim):** macOS isn't a platform Lodestar ships for, so its tests run nightly and outside `ci-ok`. A push to `main` runs the heavy jobs only when something they test changed.
- **No paid GitHub plan for now** (§2.129).
- **For the 1.0 release candidate's checks:** a real install adds the three suggested blocklists. None may be held, and none may show unreadable lines.

## Plan changes
- **New small slices** are in `runner/slices.yaml` with "runner records r65" in their notes.
- **X-release-publish-needs is on R-v1-cut:** a final tag publishes only after every package and upgrade job.
- **X-funnel-crash-reconcile** also takes two leases left behind by a crash or a clean stop.
- **Closed:** X-filter12-fix-web (part of X-filter16-fix, #1649) and X-flake-pacer-clock (part of X-flake-timing-3, #1650).
- **50M import, entry 3:** the results are in `docs/operations/imports/pilots/50m/RESULTS.md`.
- **Merged ids without an entry in `runner/slices.yaml`:** the merge history is their record, as r64 decided. An entry is added only where a dependency needs it: X-sec-S6-01, X-sec-S6-07 and X-sec-SD-09.

## Flakes to watch
- `rebuild::tests::a_log_growing_at_the_finish_is_left_to_the_bounded_swap` hit its 60 s limit once on Windows (#1647's run).
- `the_companion_runs_with_its_rlimits`, and the companions' web tests under load.
- The chunk-load page tests, on CI's browser version.

## Slices since r64
Held findings are named by id only.
- **Release 0.6.0:** #1641, #1645, #1646 (R-sec-cut), #1651 (X-release-060-grant, §2.124), #1639 (X-release-paths).
- **CI and tests:** #1636 (X-ci-ok-allowlist), #1648, #1652 and #1653 (X-ci-trim), #1637 (X-flake-snapshot-clock), #1650 (X-flake-timing-3), #1656 (X-flake-connections-secret), #1661 (X-flake-web-waits), #1659 (X-filter-budget-cpus).
- **Search:** #1628 (X-files-si-floors), #1642 (X-regex-tie-order), #1640 (X-bench-open-vocab).
- **Cluster chaos:** #1647 (M8-CHAOS-2), #1657 (M8-CHAOS-2b).
- **Crawler qualification:** #1654 (X-cr-qual-sheet), #1655 (X-cr-qual-collect).
- **Import:** #1666 (X-importer-route).
- **Held fixes:** #1649 (X-filter16-fix), #1658 (X-filter06-07-09-fix), #1663 (X-filter12-fix-c), #1660 (X-sec-S6-07), #1662 (X-sec-S6-01), #1667 (X-sec-S6-26), #1665 (X-sec-SD-09).
