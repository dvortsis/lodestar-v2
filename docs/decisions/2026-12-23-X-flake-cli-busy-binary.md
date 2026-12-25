# X-flake-cli-busy-binary decisions

Only a test changes.

- **What failed:** `the_implicit_config_folder_is_judged_ahead_of_its_read` (`crates/lodestar/tests/cli.rs`) with "Text file busy". Run as root, `exits` starts a copy of the binary it has just written. A child that another test forked during the copy holds the copy open for writing until it starts its own program, and Linux refuses to start the copy meanwhile.
- **The start is tried again on that error only,** every 20 ms for up to 20 s, as `crates/companions/tests/supervise.rs` does. Any other error is handled as before.
- **The few lines aren't shared:** the two tests are in different crates, and neither can reach the other's without a new crate.
- **No other test in the crate needs it.** `exits` is the only one that copies the binary on Unix. `supervisor.rs` has `strip` write its copy, in a process of its own, and the other copies are Windows tests, where nothing is forked.
- **Measured** with 12 threads starting programs meanwhile, 60 starts each: refused 8 times before, never after. It takes root, so CI's own runs may never have met it.
