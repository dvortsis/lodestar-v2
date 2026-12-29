# Runner records r69 decisions

Covers the runner's role, the search slices after the second 10M benchmark, and what a dry run of the bitmagnet comparison's sheet found.

## The runner
- **`docs/owner-decisions.md` §2.147:** Agent Runner is the runner again since 2026-12-29T15:52Z. Claude Duet's session finishes #1868, #1869, #1870 and CR-COMB; each slot changes hands when its slice merges.
- The lines that name the runner are changed in `CLAUDE.md`, `runner/README.md`, `docs/handoff.md`, `docs/build-plan.md` §0.0 and `runner/dashboard.yaml`. `limits.phase_total` stays 6.

- **The Unraid install of the candidate is the owner's** (the runner's call of 2026-12-29, in place of its own earlier one under §2.113, item 47): no session of the present runner can reach that server. The steps come with X-cut-ready (#1868).
- **Owner queue item 80 is new:** whether the VPN rule for test crawls (§2.85) also holds for the owner's own installations of the candidate. Until it's answered, nothing on those pages lets a crawl start without the runner's word.

## Search at 10 million torrents
- **X-search-headroom (#1865) is merged.** Its second reviewer measured it again after the rule on scores, on an equal 10M clone, `69618c90` against the change, three alternating runs a side, p95 direct:

  | Class | Before | After | Projected on testerbox |
  |---|---:|---:|---:|
  | Word and filter | 21.5 ms | 14.5 ms | 22 ms |
  | Word and OR'd swarm filter | 23.3 ms | 10.0 ms | 13 ms |
  | Word and swarm filter | 19.0 ms | 9.6 ms | 12 ms |
  | Phrase | 24.5 ms | 16.8 ms | 20 ms |
  | Broad file clause, cold | 107.3 ms | 83.8 ms | 118 ms |
  | One common word, without a lease | 5.6 ms | 8.1 ms | 22 to 29 ms |

  As `/search` runs them, the first four are within 1.1 ms of these figures and one common word is level. This replaces "Not repeated since" in that slice's file.
- **X-search-plain-scan (#1866) is closed without a merge.** It scanned words by whole segments again, because pieces gained nothing on that clone, whose large segments are all alike. Its reviewer showed that real libraries differ: with one segment much larger than the rest (5 million torrents, 3.2 million of them in one), word and filter takes 34 ms at p95 in pieces and 64 ms whole. So the pieces stay.

## The bitmagnet comparison
- **X-cmp-ready (#1867) is merged,** from a dry run with stand-ins. Two faults could have cost the candidate's day: nothing paused the bench loop after the crawl test took its pause away, and PostgreSQL's autovacuum could make Lodestar's importer refuse.
- **The sheet now says what to do after a restart** (`docs/operations/v1-testerbox/bitmagnet.md`), and no longer that step 5 can't pass 15 h.

## Dependencies
- **R-v1-cut** gets X-search-headroom, **CR-COMB** gets X-worker-switches, and **G-v1-vs-bitmagnet** gets X-cmp-ready.
