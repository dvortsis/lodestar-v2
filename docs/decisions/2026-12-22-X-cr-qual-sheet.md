# X-cr-qual-sheet decisions

The rules that turn G-cr-qual's 24 h run into PASS, FAIL or NO VERDICT, fixed before the run (`docs/owner-decisions.md` §2.123 item 1, §2.115). The runner ruled on the step-0 table on 2026-12-22. Every rule here that refines an owner decision is flagged to the owner under §2.19.

The slice lands as one pull request in two parts, each reviewed on its own:
- **Part 1:** the verdict tool, `docs/soak/tools/cr_qual/verdict.py`, and its tests, `docs/soak/tools/test_cr_qual.py`.
- **Part 2:** the run's script (`qual.sh`), its watch (`watch.py`), the change list (`crawl_changes.py`) and the sheet, `docs/operations/crawler-qual/README.md`.

## What is judged
- **The settings are round 1's candidate set:** 11 of the 12 crawler switches on, `route_backoff` off, `safe_restart` on, at Balanced (CR-SPEC-round1 §2). The program isn't round 1's: with coordinated admission on, `main` now serves first lookups newest first (X-latency-searchable).
- **The figures are the analyzer's.** The net rates, §2.115's latency split and the memory fit over hours 12 to 24 come from `analyze_cr.py`, unchanged. The limits are read from it, and a test pins them to the owner's numbers.
- **The declaration entry is built in code.** The analyzer's declaration schema needs round 1's 8 vCPUs, comparator and registry digest. testerbox has none of these, so the tool builds the one arm entry and checks the image by its id.

**Since 2026-12-27 a qualification run lasts 36 hours,** and its memory line is read over hours 12 to 36 (`2026-12-27-X-cr-balanced-rate-36h.md`). Everything else here stands.

## The order of judgement
1. Lodestar itself failed: FAIL.
2. The run is invalid: NO VERDICT. Its figures are shown as "not judged".
3. A measured line is missed: FAIL.
4. A line couldn't be measured: NO VERDICT.
5. Otherwise: PASS.

**Step 1 is only for the candidate.** A crash under another image or commit, other settings, a rehearsal, or records that are unusable or of different runs is NO VERDICT, because it says nothing about the build under test. So is a crash before the evidence shows the preset, the switches and `safe_restart` in effect. This refines the order the runner approved.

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
- **Not measured:** a memory reading of zero, latency coverage under 98 %, a collection without the split, a refused or incomplete memory fit, or a missing hour.

## What makes the run invalid
- **A gap:** a failed reading, over 180 s between readings, a late hour boundary, a lost collector. Runs are never stitched.
- **The VPN:**
  - Nothing received for 30 s or less on the same interface is a pause: recorded, not a gap. That's the owner's R2 (§2.103), which was given for round 1.
  - A longer silence, more than three pauses in one hour, a reconnect, a VPN container that restarts or turns unhealthy, or a changed exit is a stop.
  - One gluetun container has to be the network parent, and running, in every row the collector wrote, whatever the watch says.
  - The exit is read at every hour, as a salted hash. An exit that is the machine's own connection is a security finding.
- **Records of different runs.** The entry's id, the process, the times, the number of readings and the leak logs' hashes have to agree.
- **The leak tests:**
  - A pass is more than the last line: no traffic captured leaving the container and none counted leaving the host, in both phases, with their counts there and zero, and nothing skipped.
  - The first must pass, or nothing crawls.
  - A leak check that fails in the second is a security finding, whatever the figures or a retest say.
  - When only the second test's VPN handshake failed, one retest on the same file counts if it passes in full.
  - A test that couldn't do its work (a missing tool, a tunnel that never became healthy) is NO VERDICT, but not a security finding. A failed check the tool doesn't know is read as a leak check, and so is `tunnel_recovers`, which also fails when traffic comes back by another address.
  - The verdict's first line says when a leak test found a leak or didn't run in full, and when traffic left by the machine's own connection, so silence is never read as "no leak".
  - CI compares the tool's list with `leak-test.sh` only when `docs/soak/tools/` changes. A new name still reads as a leak, so that fails safe.
- **The machine:** a restart, Docker restarting, or the disk running short.
- **The build:** another image or commit, a switch or preset not in effect, or a data folder that wasn't empty.
- **Contradictory or unreadable records.** A watch record that says nothing stopped the run, yet doesn't say the VPN and the machine were healthy, is unusable. Evidence of a shape the tool doesn't expect is NO VERDICT too, never a crash of the tool.
- **The analyzer's fresh-store check can fail on a fresh store,** when the first torrents land before the first reading. If the script saw the folder empty before the start, that alone doesn't void the run, and the report notes it, also when the first count came too late for the check.
- **The first count of torrents has to come, and be at most 1,000,** however late it is. A big old library takes longest to count, so a missing or late count is no excuse.

## Lodestar's own failures
- **A crash, a restart, a hang, a broken design bound, or over 1 GiB held for five readings is a FAIL** when the VPN and the machine are both known to have been healthy.
- **If either was unhealthy,** the run is invalid instead. A VPN pause over the limit or a changed exit in the evidence counts as unhealthy, whatever the watch recorded.
- **A symptom isn't a cause.** A failed reading, a gap or a lost collector is also what a crash looks like from the watch. When the collector shows Lodestar failed, that decides, not the symptom. After a stop on purpose (by hand, or by the time limit), only an exit code of Lodestar's own does: taking the stack down can look like a hang, so a hang is unclear, unless the watch had already recorded it before the stop.
- **The exit code is read whatever stopped the run.** Any code but 0, 75, 137, 143 and 255 is Lodestar's own, even after a complete window. Docker gives 255 to a container that was running when Docker or the machine died, so it's unclear. 75 is its word for a network that was taken away, so the VPN container went: always an outside cause. No code, or two that differ, after a complete window is NO VERDICT.
- **The watch's word alone is no clear cause,** except for a hang, which it tested for 3 minutes. And no word of the watch outweighs a complete window, unless Lodestar's own exit code or a memory kill backs it. An outage someone noted in the last 10 minutes, or after the machine restarted, leaves the cause open too.
- **Killed after a complete window** (137) isn't a FAIL. The verdict's first line says "didn't stop in time, was killed", and the runner looks at it before the result counts.
- **A failure beside a VPN or machine cause** is still named in the report, with the cause "outside".
- **A crash and a leak** together are a FAIL, with the leak on the first line.
- **An unclear cause is NO VERDICT until the runner diagnoses it** (`--diagnosed`). Unclear means the VPN's or the machine's state is unknown, the process was stopped or killed from outside (exit codes 0, 137, 143 and 255), its container was restarted or removed (it never restarts by itself), it was killed for memory while holding at most 1 GiB, or the 1 GiB was read from the collector's fallback, which counts page cache. A diagnosis never overrides clear evidence.

## The run's three records
- **`qual.json`** (from the run script): the run entry's id (`G-cr-qual-<n>`), the preset, the commit, the image id, the commit of the tools, the Legal Notice version accepted, whether the data folder was empty, and when it was written.
- **`watch.json`** (from the watch): the entry's id, when it watched from and to, the first thing that stopped the run, whether the VPN and the machine were healthy then, whether Lodestar had already hung, and every VPN pause. It's written whole and then renamed.
- **`end.json`** (from the run script, after the last leak test): the entry's id, which process it was (the container and its start), when it stopped, its exit code, whether it was killed for memory, and the SHA-256 of each leak-test log.
- **Each carries a format number,** and the tool refuses one it doesn't know. A missing or broken record is NO VERDICT, never "healthy".

## Recorded, never judged
CPU and disk load. testerbox is a physical machine, so no steal limit applies (§2.123), and a miss under load is still a miss.

## What follows

| Result | Next |
|---|---|
| PASS | CR-COMB promotes that preset |
| Balanced misses only the mean (at any value under 100), an hour, or both; memory is met, and each latency line is met or not exercised | Aggressive is recommended. The runner posts it only once the owner has agreed |
| The same, but memory or a latency line wasn't measured | the runner decides |
| Balanced misses memory, whatever else it misses | the runner chooses between a longer run and a fix. A memory miss never starts an Aggressive run |
| Balanced misses latency but not memory, whatever else it misses, or Lodestar failed | a fix, then a fresh qualification |
| Aggressive fails | the owner chooses, with both presets' figures |
| NO VERDICT | a new entry and a new VPN login. Nothing is retried by itself |

**What this adds to §2.123,** whose text runs Aggressive at a mean of 85 to 100: it's also recommended under 85 and for an hour under 70. "Both under 85" needs Aggressive's figure. The runner ruled both on 2026-12-22.

The memory row also covers a run that misses both the mean and memory, which step 0's table didn't name.

## What may leave the machine
- **An allowlist, not a scrubber.** Every text in the report comes from a fixed list in the tool, or is one of the analyzer's own check names. The commit, the image id and the window's two times must match their exact form. A report that holds any other text, or a number of a billion or more, isn't written: the tool prints how many places it found, never the text.
- **Exit codes:** 0 PASS, 3 FAIL, 4 NO VERDICT, 5 withheld. 1 and 2 are the tool's own errors, never a verdict.

## How the run works (part 2)
- **One script, two commands.** `qual.sh --check` is the dry run, before the owner's login: the same image and settings on a scratch folder, on a Docker network with no way out. `qual.sh` is the whole run. `--end` does the second leak test and the verdict alone, for a run that was cut off.
- **The dry run comes a day ahead** (runner, 2026-12-22), with the real image and no login. Its result goes to the runner before the owner is asked for the login.
- **The fleet's stack, leak test and guard are used as they are.** The script refuses files that differ from its own clone's, and a clone with any local change.
- **Every crawler setting is explicit,** from `verdict.py`'s one list, and no `LODESTAR_` variable of the calling shell reaches Lodestar.
- **The Legal Notice** is accepted only at the version the run entry names, as `start-block.sh` does. Any other version stops the run.
- **A start that would void the run ends it at once.** The first reading has to come in time, with the clock synchronised, gluetun as the network parent and no setting the collector doesn't know.
- **What ends first.** On a VPN or machine stop, Lodestar stops at once, then the collector. On a symptom or a stop on purpose, the collector ends first, so taking the stack down can't look like a hang. On Lodestar's own failure, the collector gets up to 4 minutes to record it.
- **The watch reads the VPN and the machine before Lodestar,** so the cause is what gets recorded.
  - A pause is a crawl's worth of bytes going out (at least 1,000 in 2 s) with none coming back. It's recorded from 10 s, and it lasts until something comes back, so sending that stops and starts can't split it. What WireGuard and gluetun send by themselves is far less, so a Lodestar that hangs isn't read as a pause.
  - gluetun rebuilds `wg0` when it reconnects, so a reconnect shows as byte counts going down.
  - After a failed reading, it asks Lodestar for up to 3 minutes. An answer makes it a missed reading, and 2 minutes without one makes it a hang.
- **Lodestar counts as stopped only when Docker says so.** If Docker doesn't answer, the script tries to stop and then kill it for 2.5 minutes. If it still can't tell, it says `fail lodestar_stopped`, stops gluetun if it can, keeps the guard on, and gives no verdict.
- **`end.json` is Docker's own word** on the exit code, the memory kill and the time, read once Lodestar is down.
- **An exit code of 0 from `verdict.py` counts only with a new `verdict.json` that says PASS.** The other codes are checked the same way.
- **The watch ends the run when it couldn't look at the tunnel for over 30 s,** because a silence that long could have gone unseen. Its spans use the monotonic clock.
- **Lodestar stops before a hung helper is dealt with.** The collector and the sampler are asked to end, then made to, each within a limit.
- **One at a time.** The run, the dry run and `--end` share a lock, which the leak test keeps too.
- **The run needs the dry run of the same entry, preset, image, commit, notice and tools,** and a backstop that is set.
- **The dry run also takes the run's Compose step up to creating the containers,** under other names and never started. It showed on a real Docker 29.10.1 that Compose takes a local image by its id, once gluetun's container exists.
- **A cut-off second leak test is run again by `--end`,** with its log kept, unless a check in it had already failed.
- **No tunnel watcher.** A lost VPN key ends the run (runner, 2026-12-22): the owner chose not to keep a login on the machine.
- **Automatic updates are off during the run,** because one could restart Docker. The sheet brings them back.
- **`crawl_changes.py` is a tripwire.** Its path list is wider than step 0's: it adds the parsers, the filters and the image's build files. The runner judges each change it lists.
- **Tested on stand-ins, never on a live network.** The tests replace Docker, the firewall and the VPN. The dry run on testerbox is the first time the script meets a real Docker, and it tries every reader the watch uses except the tunnel's. The leak test, the guard and the tunnel's counters first meet the real ones in the run itself.

## What the evidence holds, and what the tool does with it
The runner asked for every field (2026-12-22), after its review found some that nothing read. A test compares this table with `collect.py`, so a new field has to be placed here.

**Judged** means it can change the verdict, through `verdict.py` or through a check of `analyze_cr.py`'s.

| Where | Fields | What happens |
|---|---|---|
| `run.json` | `commit`, `sha256`, `sha256_kind` | Judged: the build under test |
| | `image_digest` | Not judged: a local image has none, so it's only compared with itself. The image id decides |
| | `process_identity`, `started` | Judged: one run |
| | `network.gluetun_network_parent` | Judged: gluetun is the network parent |
| | `network_parent_container_id` and the rest of `network` (host class, port, proxy) | Not used: every row names the network parent itself |
| | `network_identity` | Judged: the machine's own exit, as a salted hash |
| | `settings`, `config`, `round1`, `clock`, `checklist` | Judged by the analyzer: window, preset, switches, witness, clock, updates and backups |
| | `settings.intensity`, `config.unknown_switch_env` | Judged: the preset the collector took its own limits from, and no crawler variable it doesn't know |
| | `effective_switches`, `switches`, `switch_sources`, `settings_api`, `config.config_file`, `config.env_preset`, `config.witness` with `configured`, `host_mounted` and `outside_data_dir` | Judged by the analyzer: the settings in effect |
| | `config.switch_env` | Not used for a qualification: what the environment said. The switches in effect decide. For a release candidate (an entry `G-v1-crawl-<n>`) it's judged: nothing may set a switch from outside (X-vs-bitmagnet-testerbox) |
| | `settings.mode`, `run_kind`, `rehearsal`, `baseline_hours`, `warmup_minutes`, `hour_seconds`, `spec_commit`, `tail_hours` | Judged by the analyzer: the kind of run, its window and the 12 h after it |
| | `leg`, `treatment`, `sample_seconds`, `spec`, `storage_guardrails`, `start_free_bytes`, `warn_free_bytes`, `stop_free_bytes`, `check_seconds`, `stop_instance_at_end`, `memory_stop_basis` | Not used: how the collector was set up. Gaps between readings are judged themselves |
| | `effective_switches_read_at_elapsed`, `settings.round1`, `settings_api.restart_pending` | Not used: the hourly readings check the settings again, and the limits follow from the preset |
| | `logical_cpus` | Reported |
| | `run_id`, `host_identity`, `container_id`, `image_id`, `restart_count`, `process_id`, `collector_process_id`, `collector_sha256`, `build_target`, `cgroup_version`, `schema_version`, `screen_thresholds_sha256`, `comparator`, `process_started_utc` | Not used: they repeat a field above, or belong to another kind of run |
| | `timezone`, `utc_offset_seconds`, `user_timezone`, `os`, `kernel`, `python` | Not used: they describe the machine |
| each row | `sequence`, `time`, `elapsed_seconds`, `metrics_ok`, `values`, `process_identity`, `series_capped` | Judged by the analyzer: gaps, clock drift, resets, one process |
| | `network_parent_identity`, `network_parent_running` | Judged: one VPN container. The collector repeats its last good reading when Docker can't answer, so a removed gluetun can still read as running; the watch, the hourly exit and exit code 75 cover that |
| | `egress`, `egress_retries`, `boundary`, `uplink` | Judged: the exit at every hour, against the machine's own address read at the same check |
| | `public_ip_tries`, and `tries` in `api` | Not used: how many tries a reading took |
| | `api`, `public_ip` | Judged by the analyzer: settings and imports at every hour, and the machine's own address |
| | `private_bytes`, `cpu_seconds`, `working_set_bytes` | Judged: the memory line, and that they were read. CPU is reported |
| | `health` | Noted, with the share that failed. Three in a row end the run |
| | `net` | Judged one way: no byte received between two readings is a silent VPN. A rise proves nothing, because the readings raise it too. Noted when it's missing from every row |
| | `phase`, `suppression_reason`, `schema_version`, `process_id`, `threads`, `volumes`, `ip_family_counters`, `container_health` | Not used: progress and resources. The collector itself stops on low disk |
| `result.json` | `reason`, `shutdown`, `oom_killed`, `network_parent_changes` | Judged: how the run and Lodestar ended |
| | `process_identity`, `samples`, `ended` | Judged: one run |
| | `identity_change` | Judged by the analyzer |
| | `finalization_complete` | Judged: anything but true means the collector couldn't write its end |
| | `publication_failures` | Not used: it names which write failed |
| | `state`, `stop_mode`, `stop_signal`, `elapsed_seconds`, `suppression_ended`, `baseline_started`, `opened_by`, `waiting_for`, `assessment`, `schema_version`, `observed` | Not used: they repeat the reason or the rows |
| | `working_set_over_1GiB_samples` | Not used: it counts page cache |
| | `ntp_end` | Not used. The analyzer judges the clock at the start and its drift through the run |
| `run/metrics/` | the series §2.115, CR-SPEC and the switch evidence name | Judged by the analyzer |
| | every other series, store write errors among them | Not judged: no line covers them. They stay in the evidence |
| `run/activity.jsonl` | what someone noted on the machine | Judged by the analyzer, and for the cause of a failure |
| `run/events.log`, `disk.jsonl`, `status.json`, `baseline-start.prom`, `collector.py` | | Not used: a log and copies |
| `screen.json` | `status`, `counters`, `min_samples`, `min_stored_spread`, `checkpoint_tolerance_seconds`, `thresholds_changed` | Not used: the release soaks' early screen, which this kind of run doesn't write |
| `qual.json`, `watch.json`, `end.json` | every field | Judged, or reported |
| the leak-test logs | every `fail` and `skip` line, the last line, the five `ok` lines that say nothing escaped, and their counts | Judged. The rest isn't used |
| `host.jsonl` | CPU, steal and disk | Reported. The uplink's dropped frames aren't used |
