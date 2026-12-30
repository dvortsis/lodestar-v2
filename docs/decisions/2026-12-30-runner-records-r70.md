# Runner records r70 decisions

Covers the crawl test's result, the owner's two answers of 2026-12-30, and the search part of the 10M benchmark.

## The owner's answers
- **`docs/owner-decisions.md` §2.148:** the crawl test G-cr-qual-4 counts, although #1865 and #1872 came in after its commit.
- **§2.149:** the bitmagnet comparison's memory row goes by each system's own memory (`held`). `MEMORY_GATE` in `docs/soak/tools/vs_bitmagnet/cmp.py`, its test and the sheet follow. All memory in use (`pss`) is still told for both. No figure of the comparison existed when it changed.

## The crawler
- **G-cr-qual is done:** G-cr-qual-4 passed on 2026-12-30, with 126.5 new searchable torrents a minute over 24 hours and 114.5 in the slowest hour. The evidence is in `docs/soak/evidence/cr-qual/G-cr-qual-4/`.
- **CR-COMB (#1874)** made those settings 1.0's defaults the same day.

## Search at 10 million torrents
**The search part of the benchmark ran alone on `main` at `db62371c` on 2026-12-30, and every row that gates passed.** The three rows that missed on 2026-12-29 are met (X-search-headroom). p95; two figures are the search alone, then as `/search` runs it.

| What | 2026-12-29 (r68) | 2026-12-30 | Limit |
|---|---:|---:|---:|
| **Word and filter** | 32.5 / 31.3 ms | 19.2 / 19.5 ms | 30 ms |
| **Word and OR'd swarm filter** | 29.6 / 32.4 ms | 14.0 / 13.8 ms | 30 ms |
| **Broad file clause, cold** | 151.4 ms | 118.7 ms | 150 ms |
| Phrase | 29.1 / 29.2 ms | 20.8 / 23.2 ms | 30 ms |
| Word and file clause | 40.9 / 43.2 ms | 39.2 / 43.3 ms | 150 ms |
| Regex | 340 / 353 ms | 335 / 348 ms | 500 ms |
| Browse by seeders, cold | 48.1 / 47.6 ms | 48.7 / 48.4 ms | 75 ms |
| Recovery after no results, slowest class | 24.7 ms | 23.8 ms | 30 ms |
| Suggestions, slowest class | 8.6 ms | 8.7 ms | 15 ms |

- **New in this table:** one common word 19.8 / 8.3 ms and two words 19.6 / 12.8 ms (limit 30); filter counts, slowest class, 57.5 ms (limit 100); Insights, slowest view, 38.3 ms (limit 50); a new torrent is searchable within 2.3 s while 100 a second come in (limit 5 s).
- **Lodestar's own memory** was at most 390 MB in the steady part of this run (limit 1,000 MB, §2.146).
- **One row that gates is over the figure we want, not over its limit:** a word with a file clause, where 30 ms is wanted.
- **It's a rehearsal.** G-v1-10m itself runs on the release candidate, with the parts this run left out.

## testerbox
- **The bitmagnet comparison:** steps 1 to 3 of its sheet were posted on 2026-12-30T20:55Z. The copy stopped once, as the sheet foresees: the zip was made while its server ran. The runner allowed it (`UNCLEAN_OK=1`), because `serve` counts the torrents and files. The clean-up left an empty results folder, which would have stopped the second copy; `clean-all` removes it now. Step 4, its rehearsal, uses the tools with §2.149 in them.
- **Then the recovery run again,** with 1.0's crawler settings.
