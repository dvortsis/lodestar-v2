# Runner records r67 decisions

Covers the owner's three decisions of 2026-12-28 (`docs/owner-decisions.md` §2.143 to §2.145), the runner's rulings since r66 and the order of work up to the 1.0 cut.

## Owner decisions recorded
- **§2.143:** Claude Duet is the runner since 2026-12-28T05:19Z, with at most six build sessions. `limits.phase_total` goes from 8 to 6.
- **§2.144:** tests may run at any hour. §2.109 had already cancelled the night hours; the four older entries that still name them now say so.
- **§2.145:** fail early. The first use is X-qual-fail-early.

`CLAUDE.md`, `runner/README.md`, `docs/handoff.md` and `docs/build-plan.md` §0.0 now name the runner and the number of slots as they are.

## Runner calls, open to the owner's veto
- **The 36-hour qualification run** (X-cr-balanced-rate-36h, #1846):
  - The checks for a pause, the preset and the switches cover hours 24 to 36 too.
  - Fewer than 70 torrents a minute over those hours means that memory wasn't measured, so there's no verdict. That rule never softens a memory miss.
  - The sheets of the qualification and the recovery run keep the VPN connection.
- **`serve` gives freed memory back after 100 ms on Linux** (X-serve-memory-return, #1848). 10 ms made storing 9 % slower, over the 5 % the runner allows; 100 ms costs 2.8 %. Workers stay at 10 ms.
- **`fetch_pending_peers` shows how many peer addresses the waiting keys hold** (X-fetch-peers-gauge, #1850). Those addresses may be why memory rose slowly in the last run. That isn't shown yet: the next run reads this metric.
- **UI-0 doesn't copy the design kit again** where the skill `app-design-kit` (#1849, merged by the owner) has the same files.

## Plan changes
- **The 10M bench is running on testerbox as a rehearsal** (from 2026-12-28T03:17Z). The library was built in 2 h 45 min, and the search tests have run since 06:13Z.
- **G-cr-qual's next run waits for that bench and for X-qual-fail-early.**
- **X-sec-PURGE-H9 is merged** (#1851; important, store file; detail held). M8-DOC-3a-3 is open as #1852.
- **The green nights started again.** The nightly browser run was red on 2026-12-24 and 2026-12-26, both times in the all-themes job. So 2026-12-27 is the first of seven, the seventh is 2027-01-02 at the earliest, and the cut can't come before it.
- **Owner queue item 62 blocks the cut,** because R-v1-cut depends on X-sec-S5-08-09. The item now says so.

## Slices since r66
#1846 (X-cr-balanced-rate-36h), #1847 (runner records r66), #1848 (X-serve-memory-return), #1849 (skills), #1850 (X-fetch-peers-gauge), #1851 (X-sec-PURGE-H9) and #1853 (X-run-sheet-guard).
