# X-macos-tests-b-hang decisions

The macOS test shard that ran `crates/lodestar/tests/serve.rs` never finished: GitHub cancelled it at the 6-hour job limit. Every such cancellation on `main` from 2026-12-16 to 2026-12-20 stopped in the same test, `served_router_checks_the_host`, and none of the finished macOS shards checked from those days ran it. The test moved between `tests-a` and `tests-b` as `test_shards.py` rebalanced the split, which is why the hang seemed to jump between shards.

## The cause
- **On Unix, `lodestar serve` is the update supervisor (§12.2), and the server runs in its `serve --child`.** Both share the stderr pipe the test reads.
- **The test stopped the server with `Child::kill`, a SIGKILL to the supervisor alone.** On Linux the child has a parent-death signal (`probation.rs`, SIGTERM), so it stopped too. macOS has no parent-death signal, so the child kept serving, now an orphan, and kept the pipe open.
- **The test then joined the thread that reads stderr.** That thread waits for the pipe to close, so on macOS it waited until the job was cancelled.

## The fix
- **The test stops `serve` with SIGTERM,** the way an operator or Docker does and as `serves_status_and_stops_cleanly` already does. The supervisor forwards it to the child and exits only once the child has, so the pipe closes.
- **No wait in the test is unbounded any more:** the exit is awaited for 30 s, then the stderr reader for 10 s, and each failure names what it saw. The test also now checks that `serve` exits successfully on SIGTERM.
- **Nothing was skipped or loosened.** The host checks are unchanged.

## Left open (for the runner)
- **On macOS (and the other non-Linux Unix builds), a supervisor ended by SIGKILL leaves its `--child` running.** That's a gap in the product, not in this test: an orphan child keeps the port and the data folder until it is stopped by hand. A fix would be a parent check in the child on non-Linux Unix. It isn't in this slice's scope; it's named here for a follow-up.
- **Other tests in `crates/lodestar/tests/` also SIGKILL `serve` in their `Drop`.** They don't wait for stderr afterwards, so they don't hang, but on macOS each leaves an orphan `--child` until the job ends. The same follow-up would cover them.
