# Runner records r71 decisions

Covers the tests before the 1.0 cut that ran from 2026-12-30 to 2027-01-01. All of them ran on `main` or its nightly image. None is a gate: the gates run on the release candidate.

## The comparison with bitmagnet, rehearsed
12.4 million real torrents in both, a build of `81e2b5cb`. Memory is each system's own (§2.149).

| What | Lodestar | bitmagnet |
|---|---:|---:|
| Search, p95, 1 client | 12.8 ms | 255 ms |
| Search, p95, 4 clients | 26.2 ms | 487 ms |
| Own memory at the peak, under search load | 428 MiB | 537 MiB |
| Disk | 11.1 GB | 30.7 GB |
| 200 known torrents found first (no limit) | 117 | 114 |

bitmagnet's data was last run by a development build, so its tables read step 21, not 20. Steps 1 to 20 are those of its release, and step 21 only adds sign-in tables. The comparison stands.

## The update from 0.6.1
- **Measured with the same 12.4 million torrents,** most without file lists: the page after 27 seconds, the filters' recheck done after 11.5 minutes, the new index in use after 35 minutes. The store's copy took 4.84 GB and the new index 5.27 GB. The index folder was 11.29 GB at its peak.
- **`reindex_bytes` stays 11,743,500,000** (v1-gates.md's question 1). There is one number for every library, and it has to fit 10 million torrents with file lists. On Linux, Docker and Unraid, an installation with less room is refused inside the app and can still update by hand; the release notes say so.
- **An update inside the app, and the way back,** tried with 0.6.1's own update code on the library it wrote (six torrents, debug builds, a test key), on Linux outside a container: both work, and so does `rollback --update --yes` while Lodestar is stopped. Plain `lodestar rollback` followed by the old image starts 1.0 again, so the release notes and the guide send those users to **Roll back** in the app. A real signed download, a container and Windows weren't tried.

## The other tests
- **The 24-hour run's dry run** passed, with every line as its sheet says.
- **The first cold walk** passed: a session that knew nothing installed the nightly from the guide alone in about 20 minutes and copied a magnet link. No fault in Lodestar was found. Nine points about the guide go into M8-DOC-3b-5's text. One other came from the walk's own setup, so the brief now explains it.
- **`gates-v1.yml` by hand** on `df7cafa7`: chaos, relevance and all eight parts of the fuzzing are green.
- **The 10,000-row list** on `5487add4`, eight runs at each width: a median of 60.0 frames a second at 1366 and 390 px; 0.03 % and 0.07 % of the frames came late.
- **Six green E2E nights** in a row. The seventh is due on 2027-01-02.

## Order
- **The recovery run moves behind the candidate's tests.** It needs 311 to 336 GiB of free disk space, and testerbox has about 300 while the comparison's data is there. It gates nothing.
- **All sessions stopped from 2026-12-30T22:02Z to 2027-01-01T00:00Z** at the account's weekly usage limit. Nothing was lost.

## After 1.0
- `stats.stored_torrents` only adds while Lodestar runs, so torrents that the filters hold back during a run stay in that count until the next start.
- The update inside the app from the last release, and its way back, become a CI test with the released program.
- On a Linux service updated by hand, `sudo lodestar rollback` fails, and changes the data folder's owner first. The guide says not to run it.
- `docs/soak/tools/linux/collect.py` without `--round 2` still assumes the old number of lookups at once.
