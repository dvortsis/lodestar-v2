# X-win-soak-limits decisions

The Windows 24-hour test (`docs/soak/v1-windows.md`) would have stopped itself on the 1.0 candidate. Its collector held the crawler to 32 lookups and 20,000 waiting nodes. With the settings CR-COMB makes the default, Balanced has 128 lookups and the second number can reach 40,000. Three readings above a limit end the run.

## The limits
- **They come from what the build says about itself,** in every sample, by the Linux collector's rules (`round1_bounds`): the lookups from `lodestar_dht_lookup_slots_capacity`, the sample queue from the switch `sample_backoff_escalate`. So the same script fits `main` before and after CR-COMB, with no switch to set.
- **A gauge that is missing or 0 is no limit.** It reads 0 until the DHT has started (`2026-12-28-X-qual-dry-run.md`). Until then the preset's slots count, or 32 when the build says `preset_slots` is off. Without the switches, the higher number counts.
- **A value above its limit still ends the run** after three readings, and `events.log` now says which one and by how much.
- **The report does the same.** `analyze_cr0.py` had the two numbers too, and would have shown a sound run as over its capacity all day. Evidence from a build older than the gauges is read as before.
- **A test compares the numbers with the product's code,** for all three tools.

## The 1 GiB stop counts Lodestar's own memory
The collector stopped at 1 GiB of working set, which includes the library and index files Windows keeps loaded. The owner's limit doesn't count those (`docs/owner-decisions.md` §2.146). It now takes the smaller of the working set and private memory, because Lodestar's own memory in RAM can't be more than either. The figure and the five samples are unchanged, and it never stops where the old rule didn't. This replaces the Windows part of `2026-10-31-X-soak-docker-memrule.md`. **The memory gate itself, `MEMORY_FIT`, is untouched.**

## Faults that would have shown late
- **One failed question to Windows about the service failed the whole run,** because the verdict needs its identity in every sample. It's asked up to three times now.
- **A program holding a file for a moment ended the run,** a virus scanner for example, or a viewer with `status.json` open, which the runbook has people open. Writing now waits up to 5 seconds for it. `status.json` only shows progress, so it takes five samples in a row to end the run.
- **Sleep.** The collector asks Windows to stay awake while it runs. If a gap of more than 180 seconds falls in hours 12 to 24, the run ends there: the memory rule refuses such a window, so the remaining hours couldn't give a pass. An earlier gap is noted and costs nothing.
- **The library's drive is watched too,** when it isn't the run folder's.
- **The report said "Gate evidence: no" for every Windows run,** because the collector never recorded two of the fields it asks for. It records them now.
- **`configuration.json` no longer states a transport and a sampling order** that only fit the old defaults.

## The dry run
`cr0-soak.ps1 -DryRun` goes the whole way in about 7 minutes: a minute of warm-up, 5 measured minutes, a sample every 15 seconds. `analyze_cr0.py --dry-run` then prints one line per check, and `DRY RUN PASSED` or `DRY RUN FAILED`. Among them are the limits, Balanced, that it crawls, and the upgrade record. It's recorded as a rehearsal, so it can't count as the test. It can't show memory growth or the uninstall.

## What is tested, and what isn't
- **PowerShell wasn't run where this was written:** it isn't installed there, and nothing was installed for it. CI's Windows job runs it. `test_cr0_collector.ps1` now also takes the unchanged collector through six attached-service dry runs, with the clock, Windows and Lodestar replaced, and has the real `analyze_cr0.py` judge each one.
- **Not tested anywhere:** a real service, a real sleep, and a real Lodestar with these scripts. The dry run on the owner's PC is the first time those meet.
- **The run can still pass beside a crawler that found little.** The four pass lines don't ask for a number of torrents, and this doesn't add one. The report shows the counts.
