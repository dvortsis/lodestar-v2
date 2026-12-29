# Offline CR-0 soak analysis

`analyze_cr0.py` reads the aggregate evidence written by `cr0-soak.ps1`.
It uses Python 3.12+ and the standard library; no packages or services are required.
It does not connect to the crawler, inspect its database, read process logs, or
change the collector or evidence. It works during startup and after termination.

From the checkout containing this tool:

```powershell
python docs/soak/tools/analyze_cr0.py C:/path/to/soak-run
python docs/soak/tools/analyze_cr0.py C:/path/to/soak-run --format json --output C:/path/to/new-report.json
python -m unittest discover -s docs/soak/tools -p test_analyze_cr0.py -v
```

Output defaults to Markdown on stdout. An explicit output path must be outside
the evidence directory and must not already exist. Exit status 2 means unreadable
or malformed evidence, or invalid arguments; status 0 means a report was produced,
**not that the soak passed**. Review `issues`, phase coverage, bounds and termination.

## Evidence contract

Required: `run.json` and `samples.jsonl`. Optional: `metrics/00000.prom`, etc.,
and `result.json` after termination. Snapshot filenames correspond to zero-based
JSONL row numbers. Preserve blank/missing records as errors; do not renumber files.
PowerShell UTF-8 BOMs and CRLF are supported. A concurrently appended incomplete
last JSONL record is reported and ignored; malformed complete records are errors.
Missing/invalid Prometheus snapshots are reported. The collector's valid scalar
JSON metrics remain available even when supplemental snapshots are unusable.

Only an allowlist of aggregate counters is read from Prometheus. Label series
are checked individually for resets, then aggregated; labels and unknown metric
names are never exported. The report exports only commit and binary/collector
hashes from run provenance, not paths, configuration, tokens, logs, hashes of
torrents, or peer addresses. Keep original process logs private.

## Interpretation

- Startup suppression, warm-up and baseline are distinct phases taken from the
  collector's recorded rows. Missing baseline data remains `not_started`.
- Time comes from collector monotonic `elapsed_seconds`, not local wall clocks.
  Rates use adjacent same-phase, same-process samples with unchanged server
  start time. A gap over 90 seconds is excluded by default (`--max-gap-seconds`).
  Missing metric intervals are excluded, never bridged or counted as zero.
- Every counter reports its own covered seconds. A reset, changed label set or
  missing counter invalidates that counter's interval. Rates describe covered
  intervals only; they cannot reconstruct work during gaps. Health failures and
  failed fetches are retained, including when valid metrics accompany failed health.
- RSS maximum includes every available process measurement. RSS change is
  first-to-last and is shown only for a continuous phase. Short startup trends
  and host memory pressure cannot establish a leak.
- The "Memory context" block (`memory_context` in the JSON) is informational and
  never changes the memory gate. Over the same hours 12-24 it fits private memory
  against `writer_stored_total` (MiB per 1,000 stored), reports store growth per
  hour and the private slope that growth alone would explain, and fits
  private ~ a + b*hours + c*stored, where b is time-only growth. Samples are not
  independent and the regressors are correlated: a hint, not a test. Without
  stored-torrent samples the block is skipped.
- The "Memory attribution" block (`memory_attribution`) is informational and
  never changes the memory gate. Its "other heap" subtracts SQLite only where
  C's `malloc` is the C library's. Where it's mimalloc (musl builds, from
  `run.json`'s `build_target`), SQLite is already inside mimalloc's bytes.
  Without a recorded target the C allocator is unknown; `--c-allocator
  mimalloc|libc` states it (`linux/README.md`, "Memory attribution").
- The caps for peer lookups and for the sample queue come from the preset and each
  sample's own snapshot (`dht_switch`). `dht_lookup_slots_capacity` can lower the
  lookup cap but never raise it above the preset's slots, and the report names a
  gauge that differs from them. A build older than those gauges is held to 32 and 20,000.
- `--dry-run` judges a run started with `cr0-soak.ps1 -DryRun`: one line per check,
  then `DRY RUN PASSED` or `DRY RUN FAILED`, and exit status 1 if one failed. It
  shows that the 24 hours would give a verdict, never what that verdict would be.
- Capacity equality is reported separately from exceeding a cap. These are
  sampled observations; they cannot prove that between-sample ownership was bounded.
- `writer_stored_total` measures newly stored torrents. It does not prove
  searchable yield, cohort latency, unique sampling coverage, byte efficiency,
  kernel packet drops or any improvement over another build.
- `result.json` records why the collector stopped. A completed collector window
  still requires review. Missing/forced shutdown, short evidence, gaps, resets
  and violated bounds remain visible. The untimed `final.prom` is deliberately
  excluded from rates; the final partial minute is not extrapolated.

The baseline must still be reviewed against the implementation plan and deployment
requirements. This tool does not authorize restarting the older Docker crawler.

## Screen

An early warning, run before and during a soak (X-soak-screen,
`docs/decisions/2026-11-07-X-soak-screen.md`). **It can fail a candidate early;
it never passes one.** The memory gate above is the only verdict, and the screen
never changes it.

- **What it watches**, at baseline hours 3, 6 and 12:
  - per 1,000 stored torrents and against a level: the search mmap-cache
    entries against the segments, the segment count, and the 128-512 KiB
    anonymous mappings outside the allocator's arena (r4's growth);
  - per 1,000 stored: anonymous memory outside mimalloc (RssAnon minus
    mimalloc's committed bytes, where r4's C heap grew);
  - against a level: mimalloc's committed bytes. Their growth per 1,000 is
    shown as `info`, never judged;
  - against their caps: the fetch pool's size and held bytes.

  Private memory isn't an input: r5's early slope read 6.58 MiB/h, and the run
  passed.
- **Before a soak**, the `Soak screen` workflow (`.github/workflows/soak-screen.yml`,
  on a `release/**` push or run by hand from the Actions tab)
  runs the dhat retention test and `mem-cheap` on musl, each with a control
  arm that must still trip (mmap-cache pruning off; mimalloc's `override` off).
- **During a soak**, the Linux collector writes `screen.json` and a
  `screen baseline hour N:` line to `events.log`. The analyzer prints a
  `screen:` line and a "Screen" section after everything else, under the
  JSON key `screen`; `--no-screen` leaves it out.
- **Reading it:**
  - `ok`: nothing tripped.
  - `ok(without <state>:<counter>, …)`: nothing tripped among the inputs that
    were there, and the named ones had no reading. That happens with an older
    binary, or on Windows, which has no mapping gauge and no RssAnon. When
    `anon_outside_mimalloc_mib_per_1000_stored` is named, r4's failure mode
    (a C heap growing outside mimalloc) wasn't watched.
  - `unjudged(no memory inputs: …)`: nothing tripped, but none of the memory
    inputs had a reading (an older binary, such as r4's rc.3). It isn't ok.
  - `trip(<counter>, <value>, <threshold>)`: **stop the run and investigate**.
    You stop it: the collector never does.
  - `not_available(<reason>)`: no input had a reading, an input couldn't be
    judged (`unusable`), a checkpoint wasn't reached, or the thresholds aren't
    usable.
  - Mimalloc's committed growth per 1,000 stored is shown as `info` and never
    judged. Its level bound still trips.
  - **`ok` never means the soak passed.**
- **The in-run screen advises only until it's calibrated.** Two steps remain:
  - Its mapping gauge needs a clean reading from the release build.
  - The owner needs to replay r4 and r5 with this analyzer and relay the
    `screen:` lines (`docs/decisions/2026-11-12-X-soak-screen-calibrate.md`).

  Until then, treat an in-run trip as a prompt to look, not a reason to stop
  on its own. The CI sweep isn't affected.
- **The thresholds** are in `docs/soak/screen-thresholds.json`, each with its
  reason, clean value and margin. The collector copies the file into the run
  and records its SHA-256 in `run.json`; the analyzer judges by that copy,
  refuses one that no longer matches its hash, and says when the checked-in
  file has changed since the run started.

## Collector failure rehearsal

Run these from the integration checkout in PowerShell 7:

```powershell
pwsh -NoProfile -File docs/soak/tools/test_cr0_collector.ps1
pwsh -NoProfile -File docs/soak/tools/test_cr0_rehearsal.ps1 -OutputRoot target/rehearsal-new
python -m unittest discover -s docs/soak/tools -p 'test_*.py' -v
```

Choose a new output directory each time. The integrated rehearsal copies the
production collector unchanged and appends test adapters to its private common
dependency. Its executable is an invalid text fixture, process and HTTP calls are
fake, and clock advancement is simulated. Never copy `rehearsal-adapters.ps1` into
a launch packet. Rehearsal evidence is test data, not elapsed soak coverage.

The 21 integrated cases cover preflight refusal; falling space in each phase;
repeated capacity-read failures; redirected-log growth; readable metrics with
unwritable evidence; status, result and informational-log failures; child exit;
signal failure and forced stop; stale process identity; failed cleanup-adapter
creation; health/metrics failures; an exact 24-hour endpoint; an unreadable endpoint
followed by a valid later sample; an unhealthy endpoint with valid metrics; and refusing restart into existing evidence.
The smaller injection suite separately exercises locked atomic replacement,
unique temporary files, independently guarded final writes and bounded waits.
Python fixtures cover malformed/truncated evidence, missing snapshots, resets,
label changes and collection gaps. No test fills the disk or deletes old evidence.

Real Windows Ctrl+C delivery is a separate `smoke_windows.ps1` check against a
fresh offline application fixture. The supervisor clears the inheritable
ignore-Ctrl+C flag before spawning the child. `cr0-signal.ps1` verifies PID/start
time, joins the child's console from a separate helper and records signal
generation; cleanup still requires confirmed process exit. A successful signal
alone does not establish graceful shutdown. Keep the signal helper alongside the
collector and common module in the frozen run directory.

The operator stop interface is a new empty `stop.request` file in the **new run's**
directory. It triggers protected shutdown and a failing collector exit because
collection is interrupted. Preserve the directory afterward; do not restart into
it. A stale identity or unconfirmed cleanup is an unknown process state requiring
operator investigation, never permission to kill a PID without checking its start
identity. Original logs and databases remain private.

## Preparing a source-qualified Windows package

After source review and the applicable validation gates, commit the integration
checkout locally. Keep unrelated root and Settings work separate. Then run:

```powershell
python docs/soak/tools/prepare_windows.py --output target/launch-candidate-r17
python docs/soak/tools/prepare_windows.py --output target/launch-candidate-r17 --verify
```

The output must be a new direct child of this checkout's `target`. Preparation
refuses dirty source, records the commit and tree, builds the frontend before
Rust, checks unchanged bundle budgets, freezes the UI and collector dependencies,
and exercises an isolated offline smoke. It uses existing offline dependencies,
four Cargo jobs and the bounded cache; it performs no cleanup or public crawl.
Source identity is checked again after building and after the smoke. Any failed
directory remains diagnostic evidence and must not be reused.

`build-record.json` binds the executable and index hashes to that source and
toolchain. `manifest.json` is written only after successful preparation and lists
every packaged executable, collector dependency and UI file hash. Verification
detects missing/modified files and inconsistent build identity. Keep the entire
directory private: the smoke's separate fixture logs can contain a setup token.
Only the aggregate manifest and smoke result are suitable for reporting.

The manifest is **packaging evidence**, not launch authorization or soak acceptance.
Recheck Docker stopped, available ports, storage growth and available space before
launching. Choose a separate, nonexistent run directory: the collector refuses
to use the package directory or any previous run as its evidence root. The frozen
collector's arguments are `-Exe <package>/lodestar.exe -Root <new-run> -Commit
<recorded-source-commit> -Ui embedded -BuildRecord <package>/build-record.json`.
Keep the default suppression, warmup, baseline duration and disk guardrails.

## Round 1: `segment --declaration` and `gate-round`

Round 1 of the revised path to 100 (`docs/plan/2026-11-27-revised-path-to-100.md` §5.2, §6, §8) is judged in two steps. The formats are in `docs/decisions/2026-11-27-X-cr-round1-gate.md`.

```sh
python3 docs/soak/tools/analyze_cr.py segment ARM_RUN --declaration DECLARATION.json --output ARM.json
python3 docs/soak/tools/analyze_cr.py gate-round MANIFEST.json --output VERDICT.json
python3 -m unittest discover -s docs/soak/tools -p test_gate_round.py -v
```

- **`segment --declaration`** judges one comb arm against its declared preset and 12 switches (at start and at every boundary), §6.1's bundle evidence for every on switch, the declared preset's query rate and outstanding cap, and fresh-store evidence. It adds the `anon` fit over `ws + 12 h` to `ws + 24 h` (`memory`). Without `--declaration`, `segment` behaves as before.
- **`gate-round`** reads a manifest that lists every input with its SHA-256: the declaration, the booked comparator's report, and for each day every declared arm's report, the day archive (exit assignment, egress hashes, activity, leak tests, events) and the 10 s host samples. A listed file that's absent or whose hash differs stops it with exit status 2. An input the manifest doesn't list is judged missing (`not_judged`).
- **Output:** each candidate's crawler verdict (`pass`, `fail` or `not_judged`) with its reasons per day, both per-day memory verdicts, contention per window, shipping eligibility, and the Balanced-first selection. Diagnostic arms are reported under `diagnostics` and never ship. The output is deterministic: the same archive gives the same bytes.
- **`gate` and `effect`** keep their behaviour for historical runs (§8 item 8): `gate --rule total` judges rule 4.3 on every sample, as runs before the backlog split (owner-decisions §2.115) were judged.
- **Fixtures:** `fixtures/round1/make_archive.py OUT --layout L3` writes a synthetic archive (no real addresses or identifiers; hashes are of fixed labels). `fixtures/round1/l3_pass_verdict.json` is `gate-round`'s output on it.
