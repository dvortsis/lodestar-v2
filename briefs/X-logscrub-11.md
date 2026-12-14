# X-logscrub-11: LOGSCRUB-11 fix (important, log redaction; detail held)

Runner brief, 2026-12-14. Opus, core: the log scrubber. Held findings: `docs/security/v1/README.md` §5 applies in full. After X-logscrub-cut (#1392, merged).

- **Branch:** `slice/X-logscrub-11`, from current main.
- **PR title:** `X-logscrub-11: LOGSCRUB-11 fix (important, log redaction; detail held)`.
- **Owns:** `crates/log/**`, `docs/decisions/*-X-logscrub-11.md`. Grants come by message.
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
- **Every push waits for the runner's hygiene review,** commit bodies included: send the diff by message first.
- **Check against main:** the output hides less on no line, levels 0 to 3 unchanged unless the design says why, and the benign set's changes listed.
- **/security-review** on the diff, and a fresh second read by the runner's reviewer.
- No fixed sleeps; condition waits use deadlines of at least 10 s.
- Follow `.claude/skills/steward/SKILL.md` and `runner/standards.md`. The runner merges.
