# X-crfix-platform: PLAT-01 and PLAT-04 fixes (important, startup and shutdown)

Runner brief, 2026-12-06. Opus, core work: start-up order, the shutdown path and Windows console events (concurrency, durable state). From the 2026-11-13 full code review, re-checked against main on 2026-12-04 (runner records r32). Line numbers below are the review's and have moved. These findings are not held; the text is the review's own.

- **Branch:** `slice/X-crfix-platform` from current main. **PR title:** `X-crfix-platform: Code review: PLAT-01 and PLAT-04 fixes (important, startup and shutdown)`. If step 0 splits it, the parts are `X-crfix-platform` (part 1) and `X-crfix-platform-b` (part 2), and the titles say so.
- **Owns:** `crates/lodestar/src/main.rs`, `crates/lodestar/src/services.rs`, `crates/lodestar/src/windows/service.rs`, `crates/pipeline/src/lib.rs`, `docs/decisions/*-X-crfix-platform.md`. Anything else (tests under `crates/lodestar/tests/**`, `docs/user/**`, `docs/operations.md`, `Start Lodestar.cmd`) is granted at step 0.
- **Sequencing:** running beside you: X-sec-S7-06 (`crates/lodestar/src/logging/**`, `crates/log/**`), X-win-auto-install (`crates/lodestar/src/update/windows/**`), X-filter12-fix (filter, classify, api). None share your files; don't edit theirs. X-filter12-fix-b (`crates/pipeline/src/**`) starts later; keep `crates/pipeline/src/lib.rs` changes to what PLAT-01 needs. Whichever of you merges second resolves the conflict.
- **Spec:** `docs/architecture.md` §12 (platforms, Windows service and portable), §9 (shutdown and durable state); `runner/standards.md` §5.
- **Communication:** message the runner (`send_message` to `@parent`) for step 0 and `ready <PR> <full sha>`.

## Step 0
Send the runner:
- For each finding, whether it still holds on current main, with file:line.
- **PLAT-01:** two options, sized, and your recommendation:
  - (A) bind the HTTP and cluster listeners before `open_hot` and `Pipeline::start`, handing the bound sockets on (how this fits the pending-address path that already binds early); or
  - (B) on a failed later step, run the shutdown for whatever has started (the pipeline's queue, DHT state and hot snapshot saved; the Windows service ledger left in a state the next start doesn't record as `unclean_stop`).
  Say which steps can still fail after the pipeline starts under each option, and what the exit code and log line are.
- **PLAT-04:** the plan for `ctrl_close`, `ctrl_logoff`, `ctrl_shutdown` and `ctrl_break` in `shutdown_signal`. Which state is saved first within Windows' few-second allowance, and what is left for the next start's repair. How it's tested off Windows (cfg) and on the Windows CI runner.
- The files you expect to change, any owns you need granted, an estimate of changed lines (split if over ~1,500), and the tests. Each test must fail without its change. A port already in use is the PLAT-01 test case.
Wait for the runner's go.

## Rules
- No CPU load tests 06:00Z–15:00Z. No fixed sleeps; condition waits use deadlines of at least 10 s.
- Start-up and shutdown touch durable state and the listening sockets: run /security-review on the diff.
- Check every claim in the PR body and the decisions file against the code and the tests before `ready` (B-7). Each test you name must exist, run on CI, and fail without its change.
- Write branch names out in full when pushing (`git push -u origin slice/X-crfix-platform`).
- Push once per round of fixes. Follow `.claude/skills/steward/SKILL.md`. The runner merges.

## Findings (from the review)

#### PLAT-01 A start that fails after the pipeline is running drops everything without a shutdown
- Severity: important
- Kind: correctness
- Confidence: confirmed
- Where: `crates/lodestar/src/services.rs:204` (`open_hot`), `:312-318` (auth load), `:408` (`Pipeline::start`), `:417-453` (cluster port, `Workers::open`), `:461-468` (`Control::start`), `:693-694` (HTTP bind); `crates/lodestar/src/main.rs:299-311`, `:237-246`; `crates/pipeline/src/lib.rs:1710-1723`; `crates/lodestar/src/windows/service.rs:1068-1093`
- What: `Services::start` opens the hot columns (which clears the snapshot's stamp, `lib.rs:1723`), starts the pipeline, and only then does the steps most likely to fail: the cluster port and the HTTP listener. Every later `?` returns the error and drops the running pipeline, index and tasks. Nothing calls `Handles::shutdown`; `main` then ends the runtime after 5 s.
- Failure scenario: the HTTP port is taken (a second container, a stale process, a mistyped `http.bind` in `config.toml`). Each start crawls for a moment, exits 1 with no queue, DHT state or hot snapshot saved, and the next start rebuilds the hot columns from SQLite and runs the unclean-stop repair. Under a restart policy this repeats every few seconds. On the Windows service the ledger stays `running`, so the next good start records `unclean_stop` and Restart now is paused for 25 hours.
- Suggested fix: bind the HTTP and cluster listeners before `open_hot` and `Pipeline::start` (the pending-address path already binds early), or run the shutdown for whatever has started when a later step fails.
- Tracked?: not found.


#### PLAT-04 The portable Windows build stops uncleanly when its window is closed or Windows shuts down
- Severity: important
- Kind: gap
- Confidence: confirmed (no handler exists); impact likely
- Where: `crates/lodestar/src/main.rs:363-382` (`shutdown_signal`)
- What: off Unix only `tokio::signal::ctrl_c()` is awaited. Nothing handles the console's close, log-off or shutdown events (`tokio::signal::windows::ctrl_close`, `ctrl_logoff`, `ctrl_shutdown`, `ctrl_break`); a search of `crates/` finds none.
- Failure scenario: a portable user closes the console window, signs out or restarts the PC. The process is killed with no graceful shutdown: the hot snapshot, fetch queue and DHT state are not saved, and the next start rebuilds from SQLite. The docs and `Start Lodestar.cmd` ask for Ctrl+C first, but closing the window is the usual way to stop a console program.
- Suggested fix: add the close, log-off and shutdown events to `shutdown_signal`. Windows allows only a few seconds after them, so save the cheap state first.
