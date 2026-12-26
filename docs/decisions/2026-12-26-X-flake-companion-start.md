# X-flake-companion-start decisions

Two tests were red on `main` at 1759f4883 and had nothing to do with that merge.

**The companion that never said a word** (`crates/companions/tests/limits.rs`, seen in three of its tests)

- **Cause.** After a start, Lodestar waits until its launcher has become the companion, and reads the launcher's state to see whether it gave up. When a thread other than a program's first one starts the new program, Linux shows the first thread as a zombie for a moment, though the process is alive. The wait took that for an exit and ended a healthy start. Twice in a row reached the tests' crash limit, so nothing started any more and the log stayed empty.
- **Only tests were hit.** Lodestar's own launcher runs first thing in `main()`, before any thread is started, so it has one (read in the code, not tried with the shipped program). The tests' launcher is a test in the test program, which has two.
- **Fixed in the wait all the same,** as what it believed is wrong: a zombie with threads left hasn't exited, and a launcher counts as gone only when two looks in a row say so. One that did exit stays a zombie until Lodestar collects it, so nothing is missed. The wait's limit of 10 s is unchanged.
- **A second, rarer cause is in the test:** it copied its own program and ran the copy. A process that another test started meanwhile could still hold the copy open for writing, and Linux then refuses to run it. Another process (`cp`) writes the copy now, here and in `tests/gate.rs`.
- **A start that fails now says so at once** in these tests, with the companion's state, and not after 60 s as output that never came.
- **Measured** on 4 cores, 4 runs of the test program side by side: 10 failures in 2,106 runs before; none in 7,785 after, and neither kind of failed start.

**The key with an expired subkey** (`tools/companion-pins/test_pin.py`)

- `gpg --faked-system-time` sets a clock that goes on running. The key was made by one call and its subkey by the next, both starting from the same second. When the first call crossed a second, the key lay in the second call's future, and gpg refused ("Time conflict"). The subkey's call now starts a day later.
- Shown by making the key 5 s later on purpose: refused with the old time, accepted with the new one. No other test there sets a time.
