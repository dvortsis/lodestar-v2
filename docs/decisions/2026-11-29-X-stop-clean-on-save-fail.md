# X-stop-clean-on-save-fail decisions

Draft: the step-0 reading is below; the fix is recorded here once the runner answers the step-0 question on the PR.

- **What decides whether the next start repairs.** The `clean` field of `app.stop` (`crates/lodestar/src/services.rs`) is only a log field. The unclean-stop repair (`insights::repair_after_unclean_stop`) asks the store whether the newest start/stop event is a start. The stop event is committed by the pipeline's writer at the top of its stop, before the queue save, the checkpoint, the hot-column snapshot, the index's stop and the insights recorder's last write, so a save that fails after it can't make the next start repair.
