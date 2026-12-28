# Runner records r66 decisions

Covers the owner's decisions of 2026-12-24 to 2026-12-27 (`docs/owner-decisions.md` §2.131 to §2.142), the two security releases, the security register, the plan for the 1.0 cut and the slice history since r65 (#1668 to #1845).

## Owner decisions recorded
- **§2.131:** releases 0.6.0 and 0.6.1 are published.
- **§2.132:** one more long crawl, for the import recovery rate.
- **§2.133:** crawls on testerbox need no asking, and the VPN connection stays up.
- **§2.134:** the remaining 1.0 tests run on testerbox.
- **§2.135:** the About page links to Ko-fi in a new tab.
- **§2.136:** failures are analysed routinely.
- **§2.137:** the runner scales down by itself.
- **§2.138:** Prowlarr, when Lodestar runs it, always asks for a login.
- **§2.139:** eight recommendations for 1.0.
- **§2.140:** the Account sources' sentence about private results. The "After" text in §2.49 is the approved one now.
- **§2.141:** a purge also forgets that a torrent's two hashes belong together.
- **§2.142:** the new design, from the owner's kit, right after 1.0.

## Security
- **The register** (`docs/gates/v1/security/early-check.md`) has the new states and six new rows, SD-25 to SD-30. Detail is held (`docs/security/v1/README.md` §5). SD-25 is graded important, so it got a slice, X-sec-SD-25.
- **Every blocking and important id was compared with main again** on 2026-12-27. FILTER-17, PIPE-02, STORE-02, PURGE-H4 and SD-25 have been fixed on main since. CLUSTER-06's three points that count are fixed under other ids; the fourth is documented.
- **S6-05** and the PURGE findings whose fixes merged in #1574 and #1579 go from `held` to `fixed on main, held`. **New: PURGE-H9** (important, store file; detail held). Its slice, X-sec-PURGE-H9, is on R-v1-cut and G-v1-security, and it's the last important one that is open.
- **X-sec-SD-06, -11, -25, -26, -27 and -28** are on R-v1-cut and G-v1-security.

## Runner calls, open to the owner's veto
- **Web size limits** (§2.26). Each rise is in its own pull request's decisions file. Limits now leave at least 100 B above what CI measures (X-ci-steady), so a few bytes on `main` don't fail someone else's pull request. The app's first load may take 80,780 B, against §10.1's 100 KB.
- **Imported torrents get an eighth of the crawl's lookups** while new ones wait (X-verify-feed-share).
- **A worker's send queue is 4 MiB** instead of 8. No difference in speed was measured.
- **X-worker-peak-room closed without code.** A whole worker with its DHT takes 137 to 147 MB ordinarily and 231 MB at its highest, 25 below the 256 MB line.
- **The Linux service allows programs to run only from the companions' folder and Lodestar's own `bin` folder** (X-cmp-first-start-b). That also lifts an administrator's own `noexec` for those two folders. 1.0 needs the new service file, and the guide says how to replace it.
- **Pause also stops asking trackers** (X-pause-trackers), and About's list of connections names them.
- **Pages are centred, with two widths,** and Search has no Help link (X-va-page-frame). This reverses X-page-frame's left alignment.
- **Below 1024 px a compact Pause stays in view** on Insights. This refines §10.9.
- **Riverstone light's field border** goes from `#8796A2` to `#82909C`, for 3:1 contrast. This refines §10.18. A switch that is on has a filled track.
- **Workers' download and upload limits** leave the screen until they're built.
- **The comparison with bitmagnet:** the paired crawl runs after the release. It's published and gates nothing. The search quality measured on real data is reported and isn't a gate.
- **One 24-hour run of the release candidate** serves G-v1-crawler and G-v1-soak-linux. All of testerbox's tests take about 2 to 2½ days, with one more in reserve.
- **`main` carries the next planned release's number:** 1.0.0 now, 1.1.0 from the day `release/v1.0` is cut.
- **A release that changes the data's format or rebuilds the index** can't be graded as a fix (X-release-level).
- **A status reading that takes over 3 s ends G-cr-qual's run.** Kept on purpose.
- **gluetun 3.41.3** is checked in CI. The companions' pins are checked again at the release candidate.
- **CI:** the browser tests run as three jobs, and the slowest Windows tests take less time.

## The visual audit
- **For 1.1:** VA-008 (partly done), VA-009, VA-010, VA-011, every open V3 and V4 point, the choices about page widths (VA-036, VA-074) and the empty states' alignment, and the points that M8-DR lists for later.
- **VO-09 is answered** (§2.139). VA-121 is open.
- **M8-DR is done** (#1819). Its report is in `docs/review/v1/README.md`, and its findings for 1.0 are fixed.

## The 0.6.1 release run
It took 8 h 14 min, and about 7 h 50 min of that was waiting for approvals. For the next release, the third and fourth approval are given in one sitting of about 25 min.

## Plan changes
- **R-v1-cut** now lists the slices that were built for 1.0 since r65. Slices don't edit the gates' lines; the runner does (`CLAUDE.md`).
- **X-claim-origin-shown, X-source-says-listener and X-cr-balanced-rate** are on R-v1-cut.
- **M8-DOC-3b is cut into parts:** -1, -2, -3 (which took -4 in) and -5, the version text for 1.0. M8-DOC-3b-5 lands on the release line before the candidate and on `main` after the release, so G-v1 waits for it, not the cut.
- **New: M8-PERF-2b,** the ingest benchmark's gate in `bench-10m.yml`. It's on R-v1-cut and G-v1-10m.
- **G-v1-ci** also runs `macos-nightly.yml`.
- **G-cr-qual's first run gave no verdict:** its watch took Lodestar's own start for a restart, and is fixed (X-cr-qual-watch-start).
- **G-cr-qual's second run failed** (2026-12-26T18:09Z to 2026-12-27T19:12Z): a mean of 82.03 a minute against 100, and a memory slope of 1.55 MiB an hour whose upper bound, 2.0005, is just over 2.0.
  - **The cause:** Balanced's own limit. Every hour asked exactly 200 questions a second, and a third of them looked for more finds, of which there were far too many.
  - **What follows** (runner, §2.26): Balanced asks up to 250 a second with 128 lookup slots, and sampling takes at most 15 % while the lookups are busy (X-cr-balanced-rate, #1843). This replaces the 2026-12-22 sheet's next step, Aggressive alone. The expected mean is 105 to 125 a minute.
  - **The next run takes 36 hours.** Its sheet and tools change with X-cr-balanced-rate-36h, which G-cr-qual now waits for. The rate and everything else are judged on the first 24, the memory on hours 12 to 36. No limit moves.
  - **Memory:** `serve` gives freed memory back to the system sooner (X-serve-memory-return, not merged yet). G-cr-qual and the cut wait for it.
- **The import recovery run** ended on 2026-12-26 after 23.8 h, with the crawler settings of today. 38 imported torrents got their details in it. It's repeated with 1.0's settings before the candidate.
- **The new design is on the plan for 1.1:** UI-0 to UI-13, about 25 pull requests, from the day of the cut. The plan, the kit and the first look's findings are on `runner/ui-new-design`; nothing of it is on `main` before the cut.
- **Gates v1's long run** passed in full for the first time, on `0b31917b`.
- **Closed:** X-flake-sources-tab (part of X-pill-focus), X-flake-settings-find-scroll, X-kbd-tabto-waits, X-worker-evicted-keys (not needed), X-aud-soak-screen-main (record only), X-cluster06-fix (fixed under other ids).
- **Merged ids without an entry in `runner/slices.yaml`:** the merge history is their record, as r64 decided. An entry is added only where a gate needs it.

## After 1.0
- **Workers:** a drain that survives a restart, bandwidth limits, and leases that end when a purge removes their source.
- **Imports and claims:** failed imports wait longer before the next try, and X-claims-rejudge-readers.
- **Screens:** X-focus-nowhere, X-chart-axes-large-text, X-notify-failure-reason, and the wizard's qBittorrent part loaded later.
- **Installing:** opening one folder for the Linux service, the installer's worker page asking for the VPN adapter, and Repair looking for the administrator's account.
- **Memory:** X-memory-large-library, with narrower columns. The columns take 24 B a torrent, not 20; architecture §16 and `docs/operations.md` are corrected.
- **Checks:** a weekly look at the companions' pins, the chaos harness's flush setting, a stricter picture comparison, and a guard in our Tantivy copy's range search.

## What the checks taught
- **A merge of `main` without a conflict can still not build.** It happened twice on 2026-12-27. The steward skill now asks for the type checks right after each merge, before any long test.
- **Other loopback addresses exist on Linux only,** so tests that connect from one say so (X-macos-local-login-tests).

## Flakes to watch
- `landlock_keeps_the_companion_out_of_lodestars_data`
- `chaos_exactly_once.rs`'s limit of 40 s
- `joins_restarts_and_never_shows_the_token`
- `only_the_childs_own_listener_counts`

## Slices since r65
Held findings are named by id only.
- **Releases:** #1644 (0.6.0), #1718 (0.6.1), #1706 (X-release-publish-grant), #1711 (X-release-publish-job), #1709 (X-release-download-retry), #1753 (X-release-publish-needs), #1759 (X-upgrade-smoke-main), #1794 (X-upgrade-smoke-forms), #1766 (X-release-ready), #1770 (X-release-verify), #1774 (X-release-sheet), #1777 (X-release-level).
- **Held fixes:** #1671 (X-sec-SD-11), #1675 (X-sec-SD-02), #1673 (X-sec-SD-01), #1680 (X-sec-SD-01-b), #1681 (X-sec-SD-23), #1682 (X-sec-SD-06), #1683 and #1692 (X-sec-S6-05), #1698 (X-sec-SD-03), #1701 (X-sec-SD-24), #1703 (X-sec-SD-14), #1705 (X-sec-SD-12), #1708 (X-sec-SD-04), #1722 (X-sec-SD-26), #1740 (X-sec-SD-22), #1741 (X-sec-SD-18-20), #1746 (X-sec-SD-28), #1763 (X-sec-SD-21), #1767 (X-sec-SD-27), #1826 (X-sec-SD-13), #1832 (X-sec-SD-15), #1837 (X-sec-SD-25), #1839 (X-filter17-fix), #1842 (X-store02-pipe02-fix), #1845 (X-sec-PURGE-H4), #1679 (X-filter04-08-fix), #1687, #1700 and #1712 (X-filter19-fix).
- **Store, filter and search:** #1633 (X-index-bytes), #1672 (X-lease-epoch-durable), #1699 (X-filter-perf-1223), #1717 (X-stop-checkpoint), #1732 (X-claims-index), #1734 (X-filter-budget-rederive), #1747 (X-range-docset-overflow), #1787 (X-insights-speed).
- **Crawler and workers:** #1702 (X-worker-cutoff-pause), #1715 (X-recovery-sheet-2), #1748 (X-workers-say-so), #1755 and #1783 (X-funnel-crash-reconcile), #1780 (X-worker-memory-return), #1789 (X-sampler-table-compact), #1792 (X-verify-feed-share), #1796 (X-verify-opened-first), #1798 (X-open-means-open), #1803 (X-worker-prepare-panic), #1808 (X-pause-trackers), #1813 (X-idle-not-stalled), #1823 (X-cr-qual-watch-start), #1831 (X-healthz-sources), #1843 (X-cr-balanced-rate).
- **Companions and sources:** #1693 (X-cmp-pins-key), #1735 (X-cmp-pins), #1738 (X-cmp-home-guard), #1751, #1817 and #1821 (X-cmp-real-smoke), #1768 (X-cmp-add-watch), #1788 and #1802 (X-cmp-first-start), #1797 (X-cmp-service-folder), #1809 (X-cmp-update-folder), #1816 (X-cmp-temp-folder), #1824 (X-prowlarr-login-always), #1828 (X-consent-gate-lift-account), #1838 (X-source-says-listener).
- **Updates and setup:** #1668 (X-login-stdin), #1670 (X-data-folder-owner), #1719 (X-setup-texts), #1754 (X-update-notice-guide), #1761 (X-update-notice-linux), #1793 (X-update-failure-words), #1800 (X-update-outcomes), #1829 (X-setup-vpn-first).
- **Screens:** #1664 and #1697 (X-va-results-list), #1678 (X-search-retry-focus), #1685 (X-list-held-notice), #1691 (X-va-legal-summary), #1704 (X-va-dialogs), #1721 (X-va-table-end), #1724 (X-search-style-retry), #1726 (X-toast-over-dialog), #1727 and #1729 (X-auth-ended-session), #1728 (X-search-recheck-line), #1733 (X-files-tab-matched), #1736 and #1827 (X-va-insights-phone), #1737 and #1745 (X-va-settings), #1744 (X-va-theme-gates), #1749, #1762 and #1771 (X-va-page-frame), #1750 (X-va-switch-on), #1752 (X-va-wizard-stepper), #1764 (X-va-small-marks), #1772 (X-va-search-bar-open), #1773 (X-about-support), #1776 (X-search-route-room), #1778 (X-discover-restart-note), #1785 (X-safari-press), #1786 (X-va-large-text), #1799 and #1807 (X-part-missing), #1804 (X-pill-focus), #1805 (X-search-box-large-text), #1815 (X-dr-must-a), #1818 (X-dr-small-a), #1819 (M8-DR), #1820 (X-dr-small-b), #1825 (X-row-actions-room), #1844 (X-claim-origin-shown).
- **Guide:** #1710 (X-va-legal-summary-guide), #1730 and #1731 (M8-DOC-3a-1, -2), #1742, #1775 and #1806 (M8-DOC-3b-1 to -3), #1760 (X-settings-doc-check), #1790 (X-guide-backup-twice), #1810 (X-guide-linux-service), #1822 (X-guide-shots-refresh), #1833 (X-rollback-guide).
- **Gates and tooling:** #1674 (M8-CHAOS-3), #1689 (M8-CHAOS-4), #1694 (M8-PERF-2), #1695 (M8-CI), #1690 (X-fuzz-finds-private), #1743 (X-guard-mcp-tools), #1757 (X-ci-e2e-shards), #1769 (X-ci-windows-lib), #1781 and #1841 (X-vs-bitmagnet-testerbox), #1834 (M8-PERF-2b), #1795 (X-vs-bitmagnet-inputs), #1814 (X-ci-steady), #1830 (X-gates-keep-cause), #1758, #1765 and #1840 (skills), #1688 (the Updates screen's size limit), #1677 (runner records r65).
- **Tests only:** #1669, #1684, #1686, #1696, #1707, #1714, #1720, #1723, #1725, #1739, #1756, #1779 (X-flake-companion-start, with a fix in the app), #1782, #1784, #1791, #1801, #1812, #1836 (X-macos-local-login-tests).
