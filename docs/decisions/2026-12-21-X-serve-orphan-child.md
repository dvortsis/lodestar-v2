# X-serve-orphan-child decisions

On Unix, `lodestar serve` is the update supervisor (§12.2) and the server runs in its `serve --child`. Linux stops the child when the supervisor dies through a parent-death signal (`probation.rs`). Other Unix systems have no such signal, so a supervisor ended by SIGKILL left its child serving, holding the port and the data folder (`2026-12-20-X-macos-tests-b-hang.md`, "Left open").

## The lifeline
- **Outside Linux, the supervisor gives its child a lifeline: a pipe on the child's standard input.** The supervisor holds the only writer, opened close-on-exec, so neither the child nor anything else it starts inherits it. It's held until the child has been reaped. When the supervisor dies, however it dies, the kernel closes it and the pipe ends.
- **The child watches the pipe on a thread of its own and, when it ends, sends itself SIGTERM.** That's the stop a forwarded SIGTERM makes, and the one Linux's parent-death signal makes: state saved, port closed. A pipe rather than polling `getppid()`: nothing wakes until the supervisor is gone, and nothing is missed between two polls.
- **The supervisor names the lifeline in `LODESTAR_SUPERVISOR_LIFELINE=stdin`.** A child started any other way (by hand, or by an older supervisor that gives no lifeline) watches nothing, so an ordinary standard input that ends (`/dev/null`) never stops a server.
- **The child watches whether or not its parent is still the supervisor when it checks.** A supervisor that died before that check has already ended the pipe, so the child stops at once instead of serving on unwatched.
- **Bytes on the pipe are ignored; a read that fails for any reason other than a signal ends the watch, said on stderr.** The supervisor never writes, and such a failure leaves the child as it was before this change, stopped by the supervisor's forwarded signals.
- **Linux is unchanged:** it keeps the parent-death signal and gets no lifeline. The switch is a constant (`probation::LIFELINE`), not a `cfg`, so the Linux builds that run on every PR compile and lint the lifeline code too; PR CI builds no other Unix.
- **The serve child's standard input was the supervisor's (a terminal or `/dev/null`).** Outside Linux it's now the lifeline. `serve --child` never reads standard input.

## Windows
- **Windows has no gap to close:** there's no supervisor and no `serve --child` there (`update/supervisor.rs` and `probation.rs` are Unix-only, and `serve --child` is refused off Unix). The Windows update helper runs as its own process with its own bounded waits (`windows/process.rs`).

## Tests
- **`tests/serve.rs` `a_killed_supervisor_takes_its_child_with_it`** SIGKILLs the supervisor alone, then waits up to 30 s for the stderr pipe the supervisor and child share to close, and checks that the port no longer answers, that the hot columns (written only at shutdown) were saved and that the child logged `app.stopped_cleanly`. It runs on every Unix CI runs, macOS included (on `main`, or a PR labelled `full-ci`): on Linux it covers the parent-death signal, elsewhere the lifeline. Without either, it fails after 30 s.
- **The `probation.rs` unit tests** check the watch itself on any Unix: the pipe ending calls the stop once, and bytes on it don't.
- **`served_router_checks_the_host` and the new test start `serve` in a process group of its own,** and give up by killing the whole group, so a failing run can't leave a child behind on any Unix (before, its timeout killed only the supervisor).
