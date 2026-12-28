# Runner records r67 decisions

Covers the owner's three decisions of 2026-12-28 (`docs/owner-decisions.md` §2.143 to §2.145), the runner's rulings since r66 and the order of work up to the 1.0 cut.

## Owner decisions recorded
- **§2.143:** Claude Duet is the runner since 2026-12-28T05:19Z, with at most six build sessions. `limits.phase_total` goes from 8 to 6.
- **§2.144:** tests may run at any hour. §2.109 had already cancelled the night hours; the four older entries that still name them now say so.
- **§2.145:** fail early. The first use is X-qual-fail-early (#1855).

`CLAUDE.md`, `runner/README.md`, `docs/handoff.md` and `docs/build-plan.md` §0.0 now name the runner and the number of slots as they are.

## Runner calls, open to the owner's veto
- **The 36-hour qualification run** (X-cr-balanced-rate-36h, #1846):
  - The checks for a pause, the preset and the switches cover hours 24 to 36 too.
  - Fewer than 70 torrents a minute over those hours means that memory wasn't measured, so there's no verdict. That rule never softens a memory miss.
  - The sheets of the qualification and the recovery run keep the VPN connection.
- **`serve` gives freed memory back after 100 ms on Linux** (X-serve-memory-return, #1848). 10 ms made storing 9 % slower, over the 5 % the runner allows; 100 ms costs 2.8 %. Workers stay at 10 ms.
- **`fetch_pending_peers` shows how many peer addresses the waiting keys hold** (X-fetch-peers-gauge, #1850). Those addresses may be why memory rose slowly in the last run. That isn't shown yet: the next run reads this metric.
- **A crawl test shows its hourly rates while it runs** (X-qual-fail-early, #1855). For G-cr-qual's runs and the release candidate's crawl run, this replaces CR-SPEC 6.11's "the collector shows no rates while a window is open". A rule fixed beforehand ends a run that can't pass any more, and nobody ends a run by hand because of the rates. The owner was told on 2026-12-28.
- **UI-0 doesn't copy the design kit again** where the skill `app-design-kit` (#1849, merged by the owner) has the same files.

## Plan changes
- **The full 10M benchmark on `main` failed.** It ran on testerbox as a rehearsal for G-v1-10m, from 2026-12-28T03:17Z to 07:14Z, at commit `b3232931`. The size limits passed, and so did the workers' memory and ingest. These rows missed their limit, as shipped:

  | What | Measured | Limit |
  |---|---:|---:|
  | Regex, p95 | 1,286 ms | 500 ms |
  | Word and file clause, p95 | 82 ms | 30 ms |
  | Phrase, p95 | 71 ms | 30 ms |
  | Word and filter, p95 | 38 ms | 30 ms |
  | Word and OR'd swarm filter, p95 | 32 ms | 30 ms |
  | Browse sorted by seeders and by trackers, cold, p95 | 56 and 55 ms | 50 ms |
  | Recovery after no results, 4 of 17 classes, p95 | 21 to 26 ms | 20 ms |
  | Broad file clause, warm, p95 | 36 ms | 30 ms |
  | Suggestions, 4 of 7 classes, p95 | 15.1 to 31 ms | 15 ms |
  | Steady-state memory, highest | 1,647 MB | 1,000 MB |

  - Of that memory, at most 458 MB was the process's own (RssAnon).
  - Low-resource mode missed limits too. That doesn't gate 1.0 (`docs/owner-decisions.md` §2.107, item 69).
  - **The cause isn't known yet.** A diagnosis runs. The fixes become slices of their own that the runner adds.
  - **What it means for 1.0:** G-v1-10m stays open and is measured on the release candidate. The rehearsal isn't a gate, but the cut waits until each known miss is fixed, or decided by the owner.
  - **The library is kept:** its digest line is in `bench/datasets/10m.digest`, so later runs use it again while the store's format and the generator stay the same.
- **G-cr-qual's next run** now has X-qual-fail-early among its dependencies, merged as #1855. Its dry run stopped on 2026-12-28T08:17Z at a check of the tools, before any crawl. The repair is X-qual-dry-run.
- **X-sec-PURGE-H9 is merged** (#1851; important, store file; detail held), and so is M8-DOC-3a-3 (#1852).
- **The green nights started again.** The nightly browser run was red on 2026-12-24 and 2026-12-26, both times in the all-themes job. So 2026-12-27 is the first of seven, the seventh is 2027-01-02 at the earliest, and the cut can't come before it.
- **Owner queue item 62 holds the cut because of S5-08** (important, operator). Its slices are merged: X-sec-S5-05-07 as #1333 and X-sec-S5-08-09 as #1362. What's left is the owner's settings step and, after it, a small follow-up in the operator's code (runner records r48 and r65). No record shows either as done, and the cut needs every important finding fixed. The item now says so.

## Slices since r66
#1846 (X-cr-balanced-rate-36h), #1847 (runner records r66), #1848 (X-serve-memory-return), #1849 (skills), #1850 (X-fetch-peers-gauge), #1851 (X-sec-PURGE-H9), #1852 (M8-DOC-3a-3), #1853 (X-run-sheet-guard) and #1855 (X-qual-fail-early).
