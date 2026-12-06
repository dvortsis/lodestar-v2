# X-crfix-platform decisions

PLAT-01 and PLAT-04 (important, start-up and shutdown), from the 2026-11-13 full code review. The runner made these calls by message: option B plus the early HTTP bind for PLAT-01, and the short stop for PLAT-04.

## PLAT-01: a start that fails part-way stops what it started
- **The HTTP listener binds before anything runs** (`Services::start`, architecture §12). It used to bind near the end, after the pipeline was crawling. It now binds right after the settings registry loads, through the settings connection, which opens first.
  - What fails there: a taken port (a second copy, a stale process), or an address the machine doesn't have (a mistyped `http.bind`).
  - That failure now comes before the index repair, the hot columns and the pipeline. Nothing is crawled, and nothing needs saving. Under a restart policy, each failed start costs a store open.
  - While the rest of the start runs (an index repair, or the hot columns rebuilt from SQLite after a crash), a browser or health check that connects waits in the listener's queue until serving begins, instead of being refused. Either way it gets no page until then.
  - The pending-address path is unchanged. `address::prepare` binds a pending address before the registry loads, and `address::bind` hands that listener on or binds the configured address, as before. Only the call moved.
  - **The start is still marked done at its end** (`Restart::listening`, runner's grant of `system/address.rs`). `bind` used to mark it; the mark moved to the end of `Services::start`, just before `app.serving`. `bind` has no other caller, and nothing else relied on its mark. So both of its meanings stay where they were:
    - a failure after the bind is still a failure at start: a Restart now relaunch that fails still holds its window (`hold_if_relaunch_failed`);
    - the time to the mark is still what a restart costs, not a store open.
- **Any later failure stops whatever had started** (`Abandon` in `services.rs`), in `Handles::shutdown`'s order, before the start returns its error.
  - **Before the pipeline ran:** `auth.json` unreadable, Prowlarr's saved settings unreadable, the egress reader, or `Pipeline::start` itself.
    - The companions stop, the indexer stops, and the hot snapshot is saved again through the settings connection.
    - `open_hot` had cleared the snapshot's stamp. Without this, the next start rebuilt the hot columns from SQLite.
    - No stop event is written. A pipeline that failed part-way through its start may have written its start event; the next start then runs the repair.
  - **Inside the start's blocking step, after `open_hot`:** the user-data, reader, percolator or index open fails. The snapshot is saved again through the writer's connection.
  - **After the pipeline started:** the cluster port, `Workers::open`, `Control::start`, or the torrent cache's reader.
    - The blocklist refresher and the cluster stop first, if they had started.
    - Then the pipeline stops as at a stop: the writer's last commit, the fetch queue, the DHT state, the checkpoint.
    - Then the companions, and the same tail as a stop (`stop_after_pipeline`): the hot snapshot, the indexer, and the stop event last, only when every save worked.
    - So the next start finds a clean stop, loads the snapshot, and runs no repair.
- **The exit and the logs.** The exit code is still 1, with `app.command_failed` and the same stderr line (`serve: binding 127.0.0.1:8090: …`).
  - Before it, the partial stop logs what a stop logs: `app.stopping`, then `app.stopped_cleanly` or `app.stop_saves_failed` once the pipeline had run.
  - No new log event: the log catalogue is X-sec-S7-06's.
- **Not moved: the cluster port.** `Cluster::start` needs the pipeline's lease authority and remote intake. Binding it earlier means splitting its start in `crates/lodestar/src/cluster/**`, which this slice doesn't own. A taken cluster port now stops the pipeline cleanly instead.
- **Unchanged: a stop during the start.** The Windows service's Stop while the start runs still drops the start (`windows/service.rs`, `serve`), as before.
- **Unchanged: the Windows service ledger** (`service-restarts.txt`). Step 0 offered to record a start that failed cleanly as `stopped`. Building it showed that would be wrong, so the runner was told and the ledger is left as it is.
  - The ledger is Lodestar's own count of the SCM recoveries used in the last 24 hours. Its only reader is the Restart now pause (plan Q10). Nothing under `crates/lodestar/src/update/**` reads it.
  - A failed start still ends the service with an error (exit 1, a service-specific code), however cleanly it stopped. So the SCM spends one of its two daily recoveries on it.
  - Recording it as `stopped` would undercount those recoveries. Restart now could then be offered with no recovery left for a crash: a fail-closed guard loosened.
  - So a failed start still leaves the record at `running`; the next start records `unclean_stop`, and Restart now pauses.

## PLAT-04: the console's close, log-off and shutdown events
- **On Windows, a portable or console run hears all five console events:** Ctrl+C, Ctrl+Break, close, log-off and shutdown (`tokio::signal::windows`, `main.rs`). Before, it waited only for Ctrl+C. Closing the window, signing out or shutting down ended the process with no stop: no fetch queue, DHT state or hot snapshot saved.
  - tokio's handler keeps Windows from ending the process at a close, log-off or shutdown event, until the stop has run or Windows' own timeout has passed (about 5 s for a closed window).
  - No `unsafe` and no new `windows-sys` features: tokio's own listeners.
  - If they can't be registered, Ctrl+C alone is waited for, as before.
- **Close, log-off and shutdown take the short stop** (`StopKind::Short`). It makes the same saves in the same order, with the slow waits cut:
  - open connections drain for 1 s (`SHORT_STOP_GRACE`), not 10 s (`SHUTDOWN_GRACE`);
  - each plugin gets 1 s to end before it's aborted (`SHORT_PLUGIN_WAIT`, through `Pipeline::stop_within`), not 15 s. The DHT saves its state well inside that. An aborted plugin counts as for any stop that timed out: unclean unless its saves had landed (`saved_at_stop`).
  - the companions stop after the saves, not before them.
- **The order of saves:**
  1. the pipeline: the writer's last commit, the fetch queue, the DHT state, the checkpoint;
  2. the hot snapshot;
  3. the indexer's last commit;
  4. the stop event, last.
- **If Windows ends the process first,** there's no stop event. The next start runs the unclean-stop repair, as after any crash: Insights' counts recounted, and the store repaired behind the index. The hot snapshot loads if it was saved; otherwise it's rebuilt from SQLite.
- **Ctrl+C and Ctrl+Break keep the full stop.** Unix is unchanged (Ctrl+C, `SIGTERM`).
- **Refinement of step 0: the updates task keeps its 2 s wait** (`UPDATES_STOP_WAIT`) in a short stop. Step 0 planned to cut it to zero.
  - That wait is X-win-upd-stop-wait's last look, which withdraws a waiting install when updates were just switched Off (owner §2.13).
  - It costs nothing unless a check is mid-download. Cutting it would trade an update-safety guarantee for at most 2 s.
- **Caveat: log-off and shutdown may not arrive.** Windows doesn't send them to a console process that loads `user32.dll` or `gdi32.dll`. If they don't arrive, Windows ends the process as before: no worse than today. Closing the window is the main case, and that event always arrives.
- **A close during a full stop doesn't shorten it.** After Ctrl+C, closing the window lets the stop already under way run on until Windows ends it, as before.
- **The worker too.** `lodestar worker` in a console shares the same signal (`cli/worker.rs`). A close, log-off or shutdown now starts its graceful stop; before, it was ended at once.
- **Docs:** the portable guide's step 4 (`docs/user/04-install-on-windows-and-linux.md`) and `Start Lodestar.cmd` say closing the window also stops Lodestar, with only the few seconds Windows allows, and that Ctrl+C is safer.
  - The chapter's other line about closing a console (the mistakes table in §4.5) is about Linux. There, closing a terminal still ends Lodestar without a stop (`SIGHUP` isn't handled), so it's unchanged.

## Tests
Each fails with its part of the change taken out.
- `crates/lodestar/src/services.rs`, `start_failure_tests` (real starts over a temporary data folder):
  - `a_taken_http_port_fails_the_start_before_anything_runs`: the review's case. The start fails with the bind's error; there's no start event, and the snapshot still loads.
  - `a_failure_after_the_pipeline_started_stops_it_cleanly`: workers allowed with the cluster port taken. The newest event is the stop event, and the snapshot loads.
  - `a_failure_before_the_pipeline_saves_the_hot_snapshot_again`: an unreadable `auth.json`. The snapshot loads, and there's no start event.
  - Both of those also check the start isn't marked done (`has_listened` false): each fails after the bind. This reads the process-wide mark, so it holds while no unit test in the binary starts successfully, as today.
- `crates/pipeline/tests/stop_saves.rs`, `stop_within_cuts_each_plugins_wait_and_never_extends_it`: two plugins that ignore their stop are aborted after the short wait, not 15 s each, and count as usual. A longer wait never extends the configured one.
- `crates/lodestar/src/main.rs`:
  - `closing_logging_off_and_shutting_down_take_the_short_stop`: the event-to-stop mapping.
  - `every_console_event_registers` (Windows CI): all five listeners register. Delivering a real event needs `GenerateConsoleCtrlEvent`, which the workspace's no-`unsafe` rule leaves out.
- The existing `bounded_tests` and the stop tests run through the changed `bounded` and `stop_after_pipeline`.
