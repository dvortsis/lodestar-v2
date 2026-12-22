# X-cr-qual-sheet: the run sheet and tooling that qualify 1.0's crawler defaults

**Model:** Opus. **Kind:** core. **Branch:** `slice/X-cr-qual-sheet`. The `runner/slices.yaml` entry holds the pass lines and `owns`: read it in full.

## Why
The owner chose the faster crawl settings as 1.0's defaults, after one 24 h run on testerbox through the VPN (`docs/owner-decisions.md` §2.123 item 1, §2.115). The run (G-cr-qual) comes before the 1.0 cut, and its verdict must follow from the sheet, not from a discussion afterwards.

## Step 0: one message to the runner, no code
1. **What is run:** the exact settings of round 1's all-on set at Balanced, read from the code and round 1's evidence, and which of them are defaults on `main` today.
2. **Which build:** a commit of `main`, how its image is built on testerbox, and what must be true of that commit.
3. **What you reuse:** the recovery run's VPN setup and leak test (`docs/operations/imports/pilots/recovery`), the 0.6.0 soak's sheet and script (`docs/soak/runsheets/v060-soak-runsheet.md` on `prep/v0.6.0`), and `analyze_cr.py`. Say what's new.
4. **Every outcome the pass lines leave open,** each with a proposed rule fixed before the run: a gap, a leak-test failure, a VPN drop or reconnect, a restart, a disk or CPU shortage, a mean between lines, one bad hour, a memory slope whose bounds straddle 2.0 MiB/h, too few backlog-free minutes for the p95 line.
5. Size and split.

## Rules
- testerbox runs the sheet by itself from a run entry: one script, with a `--check` dry run that changes nothing.
- The leak test passes before any crawl, and the crawl stops if the VPN does. A gap stops the run; runs are never stitched.
- Nothing outside testerbox changes. Reports hold no addresses, VPN login, keys, passwords or torrent names. Raw logs, databases and binaries stay there.
- CPU contention is recorded. No steal limit applies (a physical machine).
- The verdict comes from a tested script: PASS, FAIL or NO VERDICT, with the figures behind it.

## Done when
The sheet, the script and the verdict tool are merged with tests that cover each outcome of step 0's item 4 on made-up data. `runner/standards.md`, the steward skill, a fresh self-review and `/security-review` (it runs as root on testerbox). **Push when the runner says so.** Never message a test machine's session: the runner does that.
