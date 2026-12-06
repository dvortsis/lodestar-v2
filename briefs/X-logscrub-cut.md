# X-logscrub-cut: LOGSCRUB follow-up (important, log redaction; detail held)

Runner brief, 2026-12-06. Opus, core: the log scrubber. Held findings: `docs/security/v1/README.md` §5 applies in full. After X-logscrub-anchored (#1360).

- **Branch:** `slice/X-logscrub-cut`, from current main **after #1360 (X-logscrub-anchored) merges**. Step 0 can start now, read-only.
- **PR title:** `X-logscrub-cut: LOGSCRUB follow-up (important, log redaction; detail held)`.
- **Owns:** `crates/log/**`, `crates/lodestar/src/logging/**`, `docs/decisions/*-X-logscrub-cut.md`. Grants (such as the log lint) come by message.
- **One at a time with any slice that shares `crates/log/**`.**
- **The design and the detail** come from the runner by message. No file on any branch holds them.

## Step 0
Send the runner (by message):
- the design;
- how it's measured on the benign set before anything else changes;
- the files you expect to change;
- an estimate of changed lines;
- the tests;
- the cost on the fast path and on the worst line, against main.

Wait for the runner's go.

## Rules
- **Held text:** public text (commits, PR body, decisions file, test names, comments) names the finding only by id, severity and surface. No mechanism, no fix approach, no file paths in the decisions file, no hinting words in test names, and no test that feeds the exact input before the release. Generated tests that pin the behaviour in general terms are fine. Check this yourself before the first push.
- **Check against main** as in fix-6: the output hides less on no line, levels 0 to 3 unchanged unless the design says why, and the benign set's changes listed.
- **/security-review** on the diff, and a fresh second read by the runner's reviewer.
- **No CPU load tests 06:00Z–15:00Z,** including large differential runs and fuzzing. No fixed sleeps; condition waits use deadlines of at least 10 s.
- Follow `.claude/skills/steward/SKILL.md` and `runner/standards.md`. The runner merges.
