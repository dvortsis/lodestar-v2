# The release candidate's tests on testerbox

testerbox runs these for 1.0's release candidate, one after another. This page has the order, the numbers and what's cleaned up. Each test has its own sheet.

| | Test | Starts when | Takes about | Afterwards |
|---|---|---|---|---|
| 1 | [The 24-hour run](crawl.md): the Linux test and the crawl, measured again | the candidate's images are public, and G-cr-qual has passed | 26 h | the run's library and passwords go; the VPN container stays |
| 2 | The comparison with bitmagnet (its sheet comes in the next pull request) | 1 is reported and cleaned up | 1 day | to come |
| 3 | The 10M benchmark and the search-quality run (as above) | 2 is reported | 1 day, an estimate | to come |

- **Together** about 3 days, and one more in reserve for a run that has to be repeated.
- **Nothing runs beside a test.** Each of them measures time or memory on the same 4 cores, 15 GB and one SATA disk. Pulling an image and reading results fit in between.
- **The bench loop stays paused until 3.** A push to a release line queues a 10M benchmark by itself; the runner cancels one from an older commit.
- **A second candidate** repeats the tests its changes affect. The runner decides which.

## What the 24-hour run has to show

| Number | Limit | Gate | Source |
|---|---|---|---|
| New searchable torrents, 24 h mean | at least 100 a minute | G-v1-crawler | `docs/owner-decisions.md` §2.115; build-plan §0.6 |
| New searchable torrents, every hour | at least 70 a minute | G-v1-crawler | the same |
| Discovery to searchable, without a backlog | 95 % within 600 s | G-v1-crawler | `docs/owner-decisions.md` §2.115 |
| Discovery to searchable, in a backlog | half within 120 s | G-v1-crawler | the same |
| Anonymous memory, slope over hours 12 to 24 | upper 95 % bound at most 2.0 MiB/h | G-v1-soak-linux | `docs/decisions/2026-10-30-CR-0-acceptance.md` |
| One process for the whole 24 hours, and a clean stop | both | G-v1-soak-linux | the same |
| Peak anonymous memory | reported, no limit | G-v1-soak-linux | the same |
| Architecture §17's smoke query | hits, each naming the files that matched | G-v1-soak-linux | architecture §17 |

`docs/soak/tools/cr_qual/verdict.py` judges all but the last, by the rules fixed for G-cr-qual (`docs/decisions/2026-12-22-X-cr-qual-sheet.md`).

## Before the candidate exists

- **G-cr-qual,** and CR-COMB, which makes the settings it qualified the defaults.
- **The dry run of [the 24-hour run](crawl.md)** (its steps 1 to 3) with a build of `main` that has CR-COMB. It needs no VPN and takes about 5 minutes.
- **The comparison's and the benchmark's own preparation** (the next pull request).
