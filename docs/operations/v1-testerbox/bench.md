# The 10M benchmark

**What it decides:** G-v1-10m. `.github/workflows/bench-10m.yml` builds a made-up library of 10 million torrents and measures every size and speed figure of architecture §3 on it. The machine's setup is in [the benchmark runner's page](../bench-runner.md).

**What testerbox does:** only one thing, let the job in. GitHub starts it, and the job checks and reports by itself.

## How long it takes

The first full run, on `main` on 2026-12-28 (03:17Z to 07:14Z), took this long on testerbox:

| Part | Took |
|---|---|
| Building the tools, and the short check | 10 min |
| Building the library and both indexes, and the sizes | 2 h 45 min |
| Speeds, twice: as shipped and in low-resource mode | 44 min for both |
| The library's checksum | 5 min |
| A worker's memory | 11 min |
| Four workers' ingest and grants | 2 min |
| **In all** | **3 h 57 min; by these figures under 1½ h when the library can be used again** |

**Repeating only the search part** takes under an hour: about 35 minutes by the figures of that run (building the tools 5, the checksum 5, the speeds as shipped 24), and a few minutes more since its regex searches count in full.

**A new index format** keeps the library and builds its two indexes again: about an hour more than a run that uses the library as it is.

**Disk:** about 25 GiB for the library, and as much again while its indexes are built (an estimate). The job prints the free space but doesn't check it: have 60 GiB free.

## Before the candidate exists: one full run on `main`

1. **The runner** starts `Bench 10M` by hand on `main`, with `smoke_only` off.
2. **testerbox's session,** when nothing else runs there: `rm /etc/lodestar-bench/paused`. The loop takes the job.
3. When the job has ended, pause it again: `touch /etc/lodestar-bench/paused`.
4. **The runner** reads the summary. When it says **Commit this line as `bench/datasets/10m.digest`**, commit exactly that line, on `main` and on the release line. Later runs then use the library again instead of building it, as long as the store's format and the generator stay the same.
   - **It asks for this after three kinds of run:** the library was built, it was built again, or only its indexes were (a new index format). The summary says which.
   - **Commit it before the next full run.** Otherwise that run finds a library that doesn't match and builds it again.
   - **`main` and the release line need the same index format to share the library.** If they differ, each one's run builds the indexes again and changes the line.

It shows how long it really takes, and whether a figure is over its limit while there's time to fix it.

**Done on 2026-12-28: it failed** on search speed and memory; the sizes passed (`docs/decisions/2026-12-28-runner-records-r67.md`). Each miss is fixed, or decided by the owner, before the candidate is cut. The library's line is in `bench/datasets/10m.digest`.

## Repeating only the search part

For a fix that changes search and nothing else. It measures the search figures as shipped, not low-resource mode, on the library the last full run left.

1. **The runner** starts `Bench 10M` by hand with **Run only the search speeds** (`search_only`) ticked, and the smoke box off.
2. **testerbox's session** lets the job in and pauses the loop afterwards, as for a full run.
3. **The runner** reads the summary: one row, `search.json`.

- **It stops, and builds and deletes nothing, when the library isn't the committed one** or its index has another format. Start a full run then.
- **It doesn't replace the full run on the candidate.** G-v1-10m needs every report.

## With the candidate

1. **A push to the release line queues the job by itself.** The runner cancels one from an older commit, and starts one by hand if GitHub has dropped it (a job waits at most 24 hours).
2. **testerbox's session,** once the comparison is reported: `rm /etc/lodestar-bench/paused`.
3. When the job has ended: report that it ended and the free space. The loop stays on from here: the release's tests on testerbox are done.

## Reading it (the runner)

- **`pass`** or **`incomplete`** in the summary's four full rows of the library, and **`pass`** in `ingest.json`'s. `incomplete` lists rows that can't be measured yet; the runner checks that none of them is a §3 figure.
- **`fail`** names the rows. A row bound by the disk's speed on this SATA disk goes to the runner before it counts (`docs/decisions/2026-12-16-runner-records-r61.md`). Any other miss goes to the owner.
- **Each limit says whose it is.** In the job's log each search row reads `p95 ≤ 30 ms (§3)` or `(runner)`; in `search.json` it's `limit_from`.
  - **`§3`** is a figure of architecture §3.
  - **`runner`** is a guard against regressions, for a row §3 has no figure for: swarm sorts that miss the cache (75 ms) and the recovery pass after no results (30 ms).
  - **`wanted`** is a tighter figure to compare with. It never fails a run.
- **Queries cut short** have their own list in the summary. The server stops a regex after 2 seconds and shows part of the answer. Such a query counts as at least 2 seconds, so more than 5 % of them fail the row. Fewer can pass it: read the list.
- **The two rows for low-resource mode don't gate 1.0** (`docs/owner-decisions.md` §2.107, item 69).
- **`ingest.json` is the main Lodestar with four workers** (M8-PERF-2): at least 1,000 torrents a second, a grant's p95 under 50 ms, and at most 3 KB a torrent on the wire. It starts from 20,000 torrents, not from the 10 million. Its ingest rate is bound by the disk as well.
- **The worker's memory** is under "Worker memory" in the summary.

## The memory rows

The summary's table "Memory while searching" shows what the benchmark's process holds after a warm-up, while it searches and stores four torrents a second for a minute. **Median** and **Highest** are two readings; each column is one moment, so its parts add up.

| Row | What it is | Can the system take it back? |
|---|---|---|
| **All of it** (`VmRSS`) | Every page of the process that's in memory: the next three together. **The 1,000 MB limit is held to its highest reading** | |
| **Its own memory** (`RssAnon`) | What Lodestar itself allocated | No. This is what it needs |
| **Shared memory** (`RssShmem`) | Memory shared between processes | No |
| **Mapped files** (`RssFile`) | Parts of the store and the indexes that were read and are still in memory | Yes, at once, when another program needs it. Searches then read the disk again |

- **The mapped files are listed by file:** the store, the torrent index, the file index, and the rest (the program itself, its libraries and the title list).
- **They grow with the machine's free memory, not with what Lodestar needs.** On 2026-12-28 the highest reading was 1,647 MB, and at most 458 MB of it was the process's own.
- **Which of these figures the limit is meant for is the owner's to decide.** Until then it stays on all of it.
- **`rss.steady.anon`** in the report is the highest own memory of any reading, so it can be a little above the table's.

## Search quality

It needs no run of its own. CI checks the two committed sets on the candidate's commit, and they decide G-v1-relevance. The figures on real torrents come from [the comparison](bitmagnet.md) (its step `known`) and are reported only.
