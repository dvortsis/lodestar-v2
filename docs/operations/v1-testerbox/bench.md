# The 10M benchmark

**What it decides:** G-v1-10m. `.github/workflows/bench-10m.yml` builds a made-up library of 10 million torrents and measures every size and speed figure of architecture §3 on it. The machine's setup is in [the benchmark runner's page](../bench-runner.md).

**What testerbox does:** only one thing, let the job in. GitHub starts it, and the job checks and reports by itself.

## How long it takes

No full run has finished yet: so far there was one short check, and the weekly runs were cancelled or failed. These are estimates from runs at 100,000 and 400,000 torrents on a machine like testerbox (4 cores, 15 GB):

| Part | About |
|---|---|
| Building the tools, and the short check | 15 min |
| Building the library and both indexes | 3 to 5 h. It grew a little faster than the library: 1.0 ms a torrent at 100,000, 1.14 ms at 400,000 |
| Sizes | seconds |
| Speeds, twice: as shipped and in low-resource mode | 10 to 20 min each |
| The library's checksum | a few minutes |
| Four workers' ingest and grants | 2 min |
| **In all** | **4 to 6 h; under 1½ h when the library can be used again** |

**Disk:** about 25 GiB for the library, and as much again while its indexes are built (an estimate). The job prints the free space but doesn't check it: have 60 GiB free.

## Before the candidate exists: one full run on `main`

1. **The runner** starts `Bench 10M` by hand on `main`, with `smoke_only` off.
2. **testerbox's session,** when nothing else runs there: `rm /etc/lodestar-bench/paused`. The loop takes the job.
3. When the job has ended, pause it again: `touch /etc/lodestar-bench/paused`.
4. **The runner** reads the summary, and commits the line `Dataset digest line: …` as `bench/datasets/10m.digest` on `main` and the release line. Later runs then use the library again instead of building it, as long as the store's format and the generator stay the same.

It shows how long it really takes, and whether a figure is over its limit while there's time to fix it.

## With the candidate

1. **A push to the release line queues the job by itself.** The runner cancels one from an older commit, and starts one by hand if GitHub has dropped it (a job waits at most 24 hours).
2. **testerbox's session,** once the comparison is reported: `rm /etc/lodestar-bench/paused`.
3. When the job has ended: report that it ended and the free space. The loop stays on from here: the release's tests on testerbox are done.

## Reading it (the runner)

- **`pass`** or **`incomplete`** in the summary's four full rows of the library, and **`pass`** in `ingest.json`'s. `incomplete` lists rows that can't be measured yet; the runner checks that none of them is a §3 figure.
- **`fail`** names the rows. A row bound by the disk's speed on this SATA disk goes to the runner before it counts (`docs/decisions/2026-12-16-runner-records-r61.md`). Any other miss goes to the owner.
- **The two rows for low-resource mode don't gate 1.0** (`docs/owner-decisions.md` §2.107, item 69).
- **`ingest.json` is the main Lodestar with four workers** (M8-PERF-2): at least 1,000 torrents a second, a grant's p95 under 50 ms, and at most 3 KB a torrent on the wire. It starts from 20,000 torrents, not from the 10 million. Its ingest rate is bound by the disk as well.
- **The worker's memory** is under "Worker memory" in the summary.

## Search quality

It needs no run of its own. CI checks the two committed sets on the candidate's commit, and they decide G-v1-relevance. The figures on real torrents come from [the comparison](bitmagnet.md) (its step `known`) and are reported only.
