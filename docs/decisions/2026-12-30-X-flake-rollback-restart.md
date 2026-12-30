# X-flake-rollback-restart decisions

- **What failed:** `a_rollback_nobody_answers_is_told_after_a_restart_too` (`crates/lodestar/src/update/windows/check.rs`), once, in the nightly run on `main` of 2026-12-30. The failure was told twice, not once.
- **Cause: the test's old run lived on.** A run that asks for a rollback looks every 2 seconds for the helper's answer (`await_answer`), in a task that keeps the notifier alive. The test's `restart` dropped its own handle and opened a new notifier, so the old one's task went on beside the new one's. Both share the test's clock. When the test moves it past the 30 minutes, each of them tells that nobody answered. The test looks right after the first, so it fails only when it's held up long enough for the other to look too, as on a busy machine.
- **Fix, in the tests:** `restart` first takes back what the old notifier handed over. Its task then ends at its next look and tells nothing, as when the process is gone. Every test that restarts goes through it.
- **Shown:** with a pause of two looks before the assertion, the test fails every time on `main`, with the nightly's message, and passes with the fix. The pause isn't in the repository.
- **The product is right:** a restart ends the process and the task with it, and within one process the request is taken under a lock, so only one look tells it.
