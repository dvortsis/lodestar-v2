# G-import-50M: results of entry 3 (2026-12-22)

The second full run of the 50M import on testerbox, at `main` 696fc2af, search schema 9. It doesn't gate 1.0 (`docs/owner-decisions.md` §2.123). The lines are the owner's 10M lines, applied unchanged to about 46.8 million torrents on a SATA disk.

**It stopped before the end:** the run ended after 39.2 h at its planned stop time, during the restore. The imports, the idle, cold and load phases and the backup finished; the restore and the removal have no result.

## Import
| Measure | Result | Line |
|---|---|---|
| Stored and searchable | 46,756,786 torrents | |
| End to end | 121,725 s | |
| Stored a second | 384.1 | 2,000 |
| Records read a second | 715.1 | |
| Leg C | 660.7/s; the index caught up in 19,101 s, beside a 5.05 h re-check of stored torrents | |
| Leg A | 624.0/s; the index caught up in 39,829 s | |
| Leg B | 2,644.6/s; the index caught up in 103 s | |

## Size and memory
| Measure | Result | Line |
|---|---|---|
| All data, a torrent | 2,011.5 B | about 2,300 B |
| Torrent index, a torrent | 638.0 B | 560 B |
| File index, a torrent | 628.1 B | 800 B |
| SQLite, a torrent | 721.4 B | 976 B |
| Data folder | 87.6 GiB | |
| Backup | 30.72 GiB in 981 s | |
| Memory, idle (without what was in swap) | 165 MB | |
| Memory, peak under search load | 2,054 MB cold, 1,926 MB warm | |
| Memory, peak while the index catches up | 2,961 MB | |

## Search
p95 in milliseconds, cold then warm. No search failed, but each phase ran only 23 to 50 searches.

| Search | 1 client | 4 clients |
|---|---|---|
| Keyword | 327.8 / 228.4 | 704.5 / 319.8 |
| Field | 907.1 / 1,110.2 | 656.7 / 616.9 |
| File | 1,584.5 / 647.5 | 2,386.1 / 771.1 |

- **Cold start:** 24.6 s. A file search sent at once got a 503 (`search_timeout`, 10 s); searches worked after 9.3 s.
- **After a restore:** search wasn't complete 3.2 h after the server started. At the rates above, a library this size needs about 8 to 11 h.

## What follows
- **The torrent index is over its line.** X-index-bytes (schema 10) makes it smaller; testerbox measures it again on this data.
- **X-restore-search-time:** the app and the guide say how long search takes to come back after a restore. It also finds why the indexer retries once to three times at a start.
- **The run's stop time** left too little for the restore and the removal; the next run gets more.
- **Leftover index files:** 5.7 GB stayed in four old segment files after the server stopped. A stop during a merge leaves them, and the next start removes them.
