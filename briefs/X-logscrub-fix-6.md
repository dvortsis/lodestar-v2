# X-logscrub-fix-6: LOGSCRUB-09 fix (important, log redaction; detail held)

Runner brief, 2026-12-05. Opus, core: the log scrubber. A held finding, found during X-logscrub-fix-5's rounds: `docs/security/v1/README.md` §5 applies in full.

- **Branch:** `slice/X-logscrub-fix-6`, from current main (after #1311).
- **PR title:** `X-logscrub-fix-6: LOGSCRUB-09 fix (important, log redaction; detail held)`.
- **Owns:** `crates/log/**`, `docs/decisions/*-X-logscrub-fix-6.md`.
- **One at a time with X-sec-S7-06,** which also owns `crates/log/**`; S7-06 follows this slice.
- **The detail** is the session's own from X-logscrub-fix-5, plus the runner's list by message. No file on any branch holds it.

## Step 0
Send the runner (by message) the design for each form, the files you expect to change, an estimate of changed lines, the tests, and the cost on the fast path and on the worst line (against main). Wait for the runner's go.

## Rules
- **Held text:** public text (commits, PR body, decisions file, test names, comments) names the finding only by id, severity and surface. No mechanism, no file paths in the decisions file, and no test that feeds the exact input before the release. Generated tests that pin the behaviour in general terms are fine.
- **Check against main** as in fix-5: the output hides less on no line, levels 0 to 3 unchanged unless the design says why, and the benign set's changes listed.
- **/security-review** on the diff, and a fresh second read by the runner's reviewer.
- **No CPU load tests 06:00Z–15:00Z.** No fixed sleeps; condition waits use deadlines of at least 10 s.
- Follow `.claude/skills/steward/SKILL.md` and `runner/standards.md`. The runner merges.
