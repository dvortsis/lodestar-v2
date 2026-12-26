# X-insights-speed decisions

Insights has 50 ms for its reads with a full year of history (architecture §3). The widest range missed it in `bench/`, and the next ones came close.

- **The cause was sorting, not reading.** One statement walked all hours and grouped the rows. SQLite can't tell that they already arrive in the primary key's order, so it sorted every row again. The cost follows the year of roll-ups, not the size of the library.
- **Each hour (or day) is asked for by itself, and the rows are added up in Rust** as they come. The plan tests now also say that nothing is sorted.
- **"Newly searchable" is read once for its two sums** (`rollup_sums_each`), where the overview read it twice.
- **Every figure stays the same.** The old SQL is kept in the tests as the measure: a made-up year with a fixed seed, with gaps, day boundaries, a restart, the open hour growing, and days before and after compaction. A sum past the end of an integer is still an error, as SQL's was. Very near that end, with counts below 0, the two can differ in whether they give the error, because they add in another order.
- **A read is still of one moment.** One statement was that by itself; now each call holds a read snapshot. Insights' pages already held one.
- **Stores with SQLite's `ANALYZE` data** aren't slower for it. Lodestar never makes any, but opens such a store. SQLite would prepare the statement again for every hour, so its parameters are written `?1 + 0`, and a test counts it.
- **No migration, no cache, nothing written differently.** A table of daily sums for the last 30 days, or a cache of closed days in the store, would be faster still. The runner decided against both for 1.0 (2026-12-26).
- **Memory:** rows are added up as they are read. SQLite's own working memory falls from about 0.7 MB to 9 KB on the widest page; the program's stays the same, 1.5 MB at most.
- **`bench/` keeps its copy of the reads.** They call the store's real functions, but the API's own are private, take a request's window and caches, and are spread over seven stage pages. The copy of the overview's daily part had drifted from the API and matches it again. It now also has the overview's two search figures, which it never read. So its figures include a few more rows than before.

## Measured
4 cores, 50,000 torrents with a full year of roll-ups, warm page cache, no cached answer. Old and new in turn with the same reads, 7 rounds of 50 each; the middle round's p95.

| Page and range | Before, ms | After, ms |
|---|---|---|
| Overview, 24 h | 4.1 | 3.0 |
| Overview, 7 days | 16.7 | 10.6 |
| Overview, 30 days | 34.0 | 21.3 |
| Overview, all | 46.4 | 32.1 |
| Stage pages, 24 h | 1.6 | 0.9 |
| Stage pages, 7 days | 8.8 | 5.5 |
| Stage pages, 30 days | 37.5 | 23.2 |
| Stage pages, all | 53.5 | 35.3 |

With other work on the machine both take longer, the new reads up to about 50 ms at the widest.

- **`bench/`'s own rows, after the review's fixes:** 30 to 31 ms for the overview's widest range and 23 ms for the stage pages', on the same machine. The made-up dataset has no searches in it, so the overview's two search figures cost only the look-ups there.
- **The gate's own figure comes from testerbox.** Over 40 ms there, it's looked at again (runner).
- **Writing beside it isn't slowed:** 1,500 writes of 200 counts, with both widest pages read again and again, took 0.52 and 0.46 s; before, 0.65 and 0.53 s.
