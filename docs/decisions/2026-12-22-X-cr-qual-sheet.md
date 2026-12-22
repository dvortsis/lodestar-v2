# X-cr-qual-sheet decisions

The rules that turn G-cr-qual's 24 h run into PASS, FAIL or NO VERDICT, fixed before the run (`docs/owner-decisions.md` §2.123 item 1, §2.115). The runner ruled on the step-0 table on 2026-12-22. Every rule here that refines an owner decision is flagged to the owner under §2.19.

The slice lands in two parts:
- **Part 1 (this file's first version):** the verdict tool, `docs/soak/tools/cr_qual/verdict.py`, and its tests, `docs/soak/tools/test_cr_qual.py`.
- **Part 2:** the run's script (`qual.sh`), its watch (`watch.py`), the change list (`crawl_changes.py`) and the sheet, `docs/operations/crawler-qual/README.md`.

## What is judged
- **The settings are round 1's candidate set:** 11 of the 12 crawler switches on, `route_backoff` off, `safe_restart` on, at Balanced (CR-SPEC-round1 §2). The program isn't round 1's: with coordinated admission on, `main` now serves first lookups newest first (X-latency-searchable).
- **The figures are the analyzer's.** The net rates, §2.115's latency split and the memory fit over hours 12 to 24 come from `analyze_cr.py`, unchanged. The limits are read from it, and a test pins them to the owner's numbers.
- **The declaration entry is built in code.** The analyzer's declaration schema needs round 1's 8 vCPUs, comparator and registry digest. testerbox has none of these, so the tool builds the one arm entry and checks the image by its id.

## The order of judgement
1. Lodestar itself failed: FAIL.
2. The run is invalid: NO VERDICT. Its figures are shown as "not judged".
3. A measured line is missed: FAIL.
4. A line couldn't be measured: NO VERDICT.
5. Otherwise: PASS.

**Step 1 is only for the candidate.** A crash under another image or commit, other settings, a rehearsal or an unusable run record is NO VERDICT, because it says nothing about the build under test. This refines the order the runner approved.

Values are compared unrounded. A near miss is shown rounded away from passing, so 99.999 reads 99.99.

## The lines

| Line | Met when | Otherwise |
|---|---|---|
| Mean | at least 100 a minute, net of the analyzer's carry-in bound | missed |
| Every hour | at least 70 a minute, each of the 24 | missed. No hour is excused |
| p50 in a backlog | at least half within 120 s | missed |
| p95 without a backlog | at least 95 % within 600 s | missed |
| Memory slope | the upper 95 % bound is at most 2.0 MiB/h | missed, labelled "straddles" when the interval holds 2.0, "clearly over" when it lies above |

- **Too few latency samples:** under 100 samples (dropped ones included), a latency line is "not exercised". It doesn't block a PASS, but the verdict's first line names it ("PASS, p95 line not exercised"). Both lines under 100 is NO VERDICT. The analyzer's own gate still counts a thin regime (X-cr-latency-regimes); this run doesn't.
- **Not measured:** latency coverage under 98 %, a collection without the split, a refused or incomplete memory fit, or a missing hour.

## What makes the run invalid
- **A gap:** a failed reading, over 180 s between readings, a late hour boundary, a lost collector. Runs are never stitched.
- **The VPN:**
  - Nothing received for 30 s or less on the same interface is a pause: recorded, not a gap. That's the owner's R2 (§2.103), which was given for round 1.
  - A longer silence, more than three pauses in one hour, a reconnect, a VPN container that restarts or turns unhealthy, or a changed exit is a stop.
  - The exit is read at every hour, as a salted hash. An exit that is the machine's own connection is a security finding.
- **The leak tests:**
  - The first must pass, or nothing crawls.
  - A leak check that fails in the second is a security finding, whatever the figures or a retest say.
  - When only the second test's VPN handshake failed, one retest on the same file counts if it passes in full.
  - A test that couldn't do its work (a missing tool, a tunnel that never became healthy) is NO VERDICT, but not a security finding. A failed check the tool doesn't know is read as a leak check, and so is `tunnel_recovers`, which also fails when traffic comes back by another address.
  - The verdict's first line says when a leak test found a leak or didn't run in full, so silence is never read as "no leak".
  - CI compares the tool's list with `leak-test.sh` only when `docs/soak/tools/` changes. A new name still reads as a leak, so that fails safe.
- **The machine:** a restart, Docker restarting, or the disk running short.
- **The build:** another image or commit, a switch or preset not in effect, or a data folder that wasn't empty.
- **Contradictory or unreadable records.** A watch record that says nothing stopped the run, yet doesn't say the VPN and the machine were healthy, is unusable. Evidence of a shape the tool doesn't expect is NO VERDICT too, never a crash of the tool.
- **The analyzer's fresh-store check can fail on a fresh store,** when the first torrents land before the first reading. If the script saw the folder empty before the start, that alone doesn't void the run, and the report notes it. A first count that came too late to check is noted the same way.

## Lodestar's own failures
- **A crash, a restart, a hang, a broken design bound, or over 1 GiB held for five readings is a FAIL** when the VPN and the machine are both known to have been healthy.
- **If either was unhealthy,** the run is invalid instead. A VPN pause over the limit or a changed exit in the evidence counts as unhealthy, whatever the watch recorded.
- **A symptom isn't a cause.** A failed reading, a gap or a lost collector is also what a crash looks like from the watch. When the collector shows Lodestar failed, that decides, not the symptom. After a stop on purpose (by hand, or by the time limit), only an exit code of Lodestar's own does: taking the stack down can look like a hang, so a hang is unclear, unless the watch had already recorded it before the stop.
- **An unclear cause is NO VERDICT until the runner diagnoses it** (`--diagnosed`). Unclear means the VPN's or the machine's state is unknown, the process was stopped or killed from outside (exit codes 0, 137 and 143), its container was restarted or removed (it never restarts by itself), it was killed for memory while holding at most 1 GiB, or the 1 GiB was read from the collector's fallback, which counts page cache. A diagnosis never overrides clear evidence.

## The run's two records
- **`qual.json`** (from the run script): the run entry's id (`G-cr-qual-<n>`), the preset, the commit, the image id, the commit of the tools, the Legal Notice version accepted, and whether the data folder was empty.
- **`watch.json`** (from the watch): the first thing that stopped the run, whether the VPN and the machine were healthy then, whether Lodestar had already hung, and every VPN pause. It's written whole and then renamed.
- **Both carry a format number,** and the tool refuses one it doesn't know. A missing or broken record is NO VERDICT, never "healthy".

## Recorded, never judged
CPU and disk load. testerbox is a physical machine, so no steal limit applies (§2.123), and a miss under load is still a miss.

## What follows

| Result | Next |
|---|---|
| PASS | CR-COMB promotes that preset |
| Balanced misses the mean (at any value under 100) or an hour, and memory is met | Aggressive is recommended. The runner posts it only once the owner has agreed |
| Balanced misses memory, whatever else it misses | the runner chooses between a longer run and a fix. A memory miss never starts an Aggressive run |
| Balanced misses only latency, or Lodestar failed | a fix, then a fresh qualification |
| Aggressive fails | the owner chooses, with both presets' figures |
| NO VERDICT | a new entry and a new VPN login. Nothing is retried by itself |

**What this adds to §2.123,** whose text runs Aggressive at a mean of 85 to 100: it's also recommended under 85 and for an hour under 70. "Both under 85" needs Aggressive's figure. The runner ruled both on 2026-12-22.

The third row also covers a run that misses both the mean and memory, which step 0's table didn't name.

## What may leave the machine
- **An allowlist, not a scrubber.** Every text in the report comes from a fixed list in the tool, or is one of the analyzer's own check names. The commit, the image id and the window's two times must match their exact form. A report that holds any other text, or a number of a billion or more, isn't written: the tool prints how many places it found, never the text.
- **Exit codes:** 0 PASS, 3 FAIL, 4 NO VERDICT, 5 withheld. 1 and 2 are the tool's own errors, never a verdict.

## How the run works (part 2)
- **One script, two commands.** `qual.sh --check` is the dry run, before the owner's login: the same image and settings on a scratch folder, on a Docker network with no way out. `qual.sh` is the whole run. `--end` does the second leak test and the verdict alone, for a run that was cut off.
- **The fleet's stack, leak test and guard are used as they are.** The script refuses files that differ from its own clone's, and a clone with any local change.
- **Every crawler setting is explicit,** from `verdict.py`'s one list, and no `LODESTAR_` variable of the calling shell reaches Lodestar.
- **The Legal Notice** is accepted only at the version the run entry names, as `start-block.sh` does. Any other version stops the run.
- **What ends first.** On a VPN or machine stop, Lodestar stops at once, then the collector. On a symptom or a stop on purpose, the collector ends first, so taking the stack down can't look like a hang. On Lodestar's own failure, the collector gets up to 4 minutes to record it.
- **The watch reads the VPN and the machine before Lodestar,** so the cause is what gets recorded.
  - A pause is a crawl's worth of bytes going out (at least 1,000 in 2 s) with none coming back. It's recorded from 10 s. What WireGuard and gluetun send by themselves is far less, so a Lodestar that hangs isn't read as a pause.
  - gluetun rebuilds `wg0` when it reconnects, so a reconnect shows as byte counts going down.
  - After a failed reading, it asks Lodestar for up to 3 minutes. An answer makes it a missed reading, and 2 minutes without one makes it a hang.
- **Lodestar counts as stopped only when Docker says so.** If Docker doesn't answer, the script tries to stop and then kill it for 2.5 minutes. If it still can't tell, it says `fail lodestar_stopped`, stops gluetun if it can, keeps the guard on, and gives no verdict.
- **A cut-off second leak test is run again by `--end`,** with its log kept, unless a check in it had already failed.
- **No tunnel watcher.** A lost VPN key ends the run (runner, 2026-12-22): the owner chose not to keep a login on the machine.
- **Automatic updates are off during the run,** because one could restart Docker. The sheet brings them back.
- **`crawl_changes.py` is a tripwire.** Its path list is wider than step 0's: it adds the parsers, the filters and the image's build files. The runner judges each change it lists.
- **Tested on stand-ins, never on a live network.** The tests replace Docker, the firewall and the VPN. The dry run on testerbox is the first time the script meets a real Docker, and it tries every reader the watch uses except the tunnel's. The leak test, the guard and the tunnel's counters first meet the real ones in the run itself.
