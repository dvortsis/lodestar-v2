# The release candidate's tests on testerbox

testerbox runs these for 1.0's release candidate, one after another. This page has the order, the numbers and what's cleaned up. Each test has its own sheet.

| | Test | Starts when | Takes about | Afterwards |
|---|---|---|---|---|
| 1 | [The 24-hour run](crawl.md): the Linux test and the crawl, measured again | the candidate's images are public, and G-cr-qual has passed | 26 h; less if it's too slow, because it then ends early | the run's library and passwords go; the VPN container stays |
| 2 | [The cold walk](../v1-gates.md#x-coldstart-walk): a first installation from the guide alone | 1 is reported and cleaned up, or earlier if testerbox is free | 1 to 2 h (an estimate) | the walk's container and data go; the VPN container stays |
| 3 | [The comparison with bitmagnet](bitmagnet.md), and the search-quality figures | 2 is reported and cleaned up | 3 to 15 h on the day; the preparation, about a day, is done before the candidate exists | both systems, the copy and the query lists go, once the runner has the results |
| 4 | [The 10M benchmark](bench.md) | 3 is reported | under 1½ h with the kept library, else 4 to 6 h | the dataset stays for the weekly run |

- **Together** about 1½ to 2 days (32 to 49 hours), and one more in reserve for a run that has to be repeated. Only the 26 h of a candidate that passes are certain; the rehearsals give the rest.
- **Nothing runs beside a test.** Each of them measures time or memory on the same 4 cores, 15 GB and one SATA disk. Pulling an image and reading results fit in between.
- **The bench loop stays paused until 4.** Before 1, testerbox's session pauses it by hand: `install -m 600 /dev/null /etc/lodestar-bench/paused`. The sheets of 1 and 3 pause it themselves if that was forgotten, but they also take their own pause away at the end, and a waiting benchmark would start between them. A push to a release line queues a 10M benchmark by itself. The runner cancels one from an older commit, and GitHub drops one that has waited 24 hours: the runner then starts 4 by hand, on the candidate.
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

`docs/soak/tools/cr_qual/verdict.py` judges all but the last, by the rules fixed for G-cr-qual (`docs/decisions/2026-12-22-X-cr-qual-sheet.md`). A run whose rate can't pass any more ends early, with a FAIL (`docs/decisions/2026-12-28-X-qual-fail-early.md`).

## What the comparison has to show

Lodestar has to beat bitmagnet in each. The rules for reading them are [in its sheet](bitmagnet.md#how-the-runner-reads-it).

| Number | Lodestar's value is | Gate | Source |
|---|---|---|---|
| Search, p95 with 1 client and with 4 | lower | G-v1-vs-bitmagnet | `docs/owner-decisions.md` §2.85 D13 B; plan `2026-11-26-fastest-1.0-proposal.md` §4.8 |
| Peak memory under search load, each system's own memory only | lower | G-v1-vs-bitmagnet | `docs/owner-decisions.md` §2.123, §2.149 |
| Bytes on disk for each torrent | lower | G-v1-vs-bitmagnet | §4.8, as above |
| 200 known torrents found first, in the first 5, in the first 10 | reported, no limit | G-v1-relevance | runner, 2026-12-25 |

G-v1-relevance's limits are on the two committed sets, which CI checks on the candidate's commit.

## What the 10M benchmark has to show

`bench-10m.yml` checks every size and speed figure of architecture §3 by itself; its summary says `pass`, `incomplete` or `fail`. [Its sheet](bench.md) says how to read it. The gate is G-v1-10m.

## Before the candidate exists

- **G-cr-qual,** and CR-COMB, which makes the settings it qualified the defaults.
- **The dry run of [the 24-hour run](crawl.md)** (its steps 1 to 3) with a build of `main` that has CR-COMB. It needs no VPN and takes about 5 minutes.
- **The comparison's steps 1 to 4:** the copy, bitmagnet's side, the queries, and a rehearsal with a build of `main`.
- **One full 10M benchmark on `main`,** [its sheet's first part](bench.md).
