# X-ci-ok-allowlist decisions

`ci-ok`, the required check, passed on two pushes to main (2f5683a5 and 830f91e5) although a `test` shard had failed (audit 2026-12-22, F-107). This refines `2026-12-20-X-ci-main-concurrency.md` ("`ci-ok` on main") and loosens nothing in it.

## The cause
- **The check looked for bad words.** Both steps failed only on `failure` or `cancelled`.
- **GitHub answered another word.** In both runs one shard had failed, and `needs.test.result` read `abandoned`. Both `ci-ok` logs show it. Neither step knew the word, so the check passed.
- **What `abandoned` means.** The brief took it for a failed shard beside replaced ones. The jobs' annotations say otherwise: in every such run looked at, GitHub had found no runner for at least one macOS shard ("The job was not acquired by Runner of type hosted even after multiple attempts"). Where shards were only replaced, the need read `cancelled`. The word hides a failure in another shard.
- **It wasn't only those two.** The new check was replayed over the recorded jobs of recent CI runs. Thirteen more runs whose `ci-ok` passed would fail now: seven pushes to main and six nightlies, from 2026-12-09 to 2026-12-21.
  - In twelve of them the need read `abandoned`. At least one shard never started; in some, another had failed or been cancelled after it started.
  - In one (3aa4bc85) the need read `cancelled` although a shard had failed. The old exception for replaced jobs looked only at cancelled jobs, so it let the failure through. Reading every job's conclusion closes that.

## The check now
- **An allow-list.** A need passes only as `success` or `skipped`. Any other word fails, including one nobody has seen.
- **It also reads the jobs' own conclusions, on every event.** A job of a need that ended as anything but `success` or `skipped` fails the check, whatever the need's summary says. It reads every page and compares the count with the API's total.
- **The replaced-heavy-job exception stays, on pushes to main only.** It covers a need that reads `cancelled` or `abandoned` when all of these hold:
  - the need is one of the heavy jobs;
  - each of its jobs ended `success`, `skipped`, or `cancelled` without ever starting, and at least one ended that last way (before, one anywhere in the run was enough);
  - no job of the run was cancelled after it started;
  - a newer main push run exists.
- **What can't be read fails.** The API is asked up to six times, 10 seconds apart, because a listing can trail a job that has just ended. After that the check fails.
- **A job that never got a runner is excused the same way,** as the brief asks: the newer run tests a superset. The API's job list doesn't tell it from a replaced one.
  - On the newest main run it fails, with a message of its own: `ci-ok: a heavy job never got a runner, and no newer main run covers it`. The runner's sweep doesn't re-run on that one, so a shortage of macOS runners shows as red.
  - **Off main it always fails,** the nightly included. Six nightlies in the sample would have been red.
- **The message the runner's sweep re-runs on** is unchanged, and now only follows a need that read `cancelled`.
- **`filter-budget` still doesn't block.** It's a heavy job outside `ci-ok`'s needs (F-015), and this slice doesn't change that.

## Inline, not a script from a checkout
- **The logic stays in `ci.yml`,** and `.github/scripts/test_ci_ok.py` extracts it and runs it.
- **Why not a script from the base commit:** it needs a checkout in the required check, and a pull request that adds or renames a job would be checked against the old list of names. The pull request that adds the script would also have no base copy to run.
- **What inline doesn't change:** a pull request runs its own workflow files, so one that edits `ci-ok` runs its own version, as before. Review covers that.
- **`NAMES` maps each job to the name the API shows.** A test holds it to the workflow, and the check fails on a job it doesn't know. A new or renamed job in `ci.yml` needs its line there.

## The other aggregate checks
- **`e2e-ok`:** its `fixture` test was a list of bad words and is now an allow-list. Its other needs already had to be exactly `success` or `skipped`.
- **`web-ok`:** already exact, so it's unchanged. Tests now cover both.

## Time limits (F-108)
Hung macOS shards ran until GitHub's six-hour limit. Each limit below is at least twice the slowest normal green run in a sample from 2026-12-12 to 2026-12-22:

| Job | Slowest green run | Limit |
|---|---|---|
| `test`, Windows | 57.2 min | 120 min |
| `test`, macOS | 37.7 min | 80 min |
| `test`, Linux | 28.1 min | 60 min |
| `lint` | 9.3 min | 30 min |
| `importer` | 8.9 min | 30 min |
| `log-bench` | 13.1 min | 30 min |
| `mmap-retention` | 12.9 min | 30 min |
| `relevance` | 5.8 min | 20 min |
| `filter-budget` | 4.5 min | 20 min |
| `soak-collector-windows` | 0.8 min | 10 min |

- **One Linux outlier is left out:** a `lib` shard on 2026-12-15 passed after 90.8 minutes. The next slowest was 28.1, so 60 minutes would have stopped that one run.
- **A job that hits its limit fails `ci-ok`:** it ends `cancelled` after it started, which the exception never covers.
- `ci-ok` itself stops after 15 minutes.
