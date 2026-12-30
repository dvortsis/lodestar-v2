# X-bench-nrt-rounds decisions

**The search benchmark now says what a slow round of "new torrent → searchable" was waiting for.** On 2026-12-30 that row failed once in CI: one round of ten took 9.28 s, where 5 s is allowed. In the 39 runs before it, since 2026-12-28, no round took over 2.35 s. The code under test was the same as on `main`, and the log couldn't say whether the machine had paused or the indexer had.

- **Each round is printed:** the time to store the torrent, the time until it's searchable, and how long tasks on the machine waited for the disk and for the processor meanwhile. Linux counts those waits itself (`/proc/pressure`), so reading them adds no load. Where the system has no such file, the line leaves them out.
- **The indexer's errors are printed,** with the last one. It retries after an error, so a failed commit would look like a slow round.
- **No limit changes.** The row still fails when its slowest round takes over 5 s.
- **How to read it:** a slow round with a disk wait of about the same length was the machine's. One with errors is a fault of ours. One with neither is ours until shown otherwise.
