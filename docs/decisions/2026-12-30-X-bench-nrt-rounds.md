# X-bench-nrt-rounds decisions

**The search benchmark now says what a slow round of "new torrent → searchable" was waiting for.** On 2026-12-30 that row failed once in CI: one round of ten took 9.28 s, where 5 s is allowed. In the 39 runs before it, since 2026-12-28, no round took over 2.35 s. The code under test was the same as on `main`, and the log couldn't say what the round had waited for.

- **Each round is printed:** the time to store the torrent, the time until it's searchable, how long tasks waited for the disk and for the processor meanwhile, and any errors the indexer counted. The indexer retries after an error, so a failed commit would look like a slow round. Linux counts the waits itself (`/proc/pressure`), so reading them adds no load. Where the system has no such file, they're left out.
- **They're printed when the run ends early too:** when a torrent is never indexed, or the stop fails.
- **No limit changes.** The row still fails when its slowest round takes over 5 s.
- **How to read a slow round:**
  - With errors, start at the last error, which is printed. A full or failing disk shows here too.
  - With a long disk or processor wait, something on the machine was held up. It can be our own writing as much as the machine: compare with the other rounds and with earlier runs.
  - With neither, look at our code first. A virtual machine paused from outside also looks like this.
