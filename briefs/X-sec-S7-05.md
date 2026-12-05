# X-sec-S7-05: S7-05 fix (important, companions and logs; detail held)

Runner brief, 2026-12-05. Opus, core. A held finding from M8-SEC-7 (#1313): `docs/security/v1/README.md` §5 applies in full.

- **Branch:** `slice/X-sec-S7-05`, from current main.
- **PR title:** `X-sec-S7-05: S7-05 fix (important, companions and logs; detail held)`.
- **Owns:** `crates/companions/**`, `crates/lodestar/src/**`, `docs/decisions/*-X-sec-S7-05.md`. If the fix needs another crate (such as a public helper in `crates/log`), say so at step 0 and the runner rules on it.
- **One at a time with X-sec-S7-01-04 (#1320),** which shares `crates/lodestar/src/**`. Step 0 can start now; the runner tells you when #1320 has merged, and you branch from main after that.
- **The detail** comes from the runner by message. No file on any branch holds it.

## Step 0
Send the runner (by message) the design for each item, the files you expect to change, an estimate of changed lines and the tests you'll add. Wait for the runner's go.

## Rules
- **Held text:** public text (commits, PR body, decisions file, test names, comments) names the finding only by id, severity and surface. No mechanism, no file paths in the decisions file, and no test that feeds the exact input before the release. Tests that pin the fixed behaviour in general terms are fine.
- **/security-review** on the diff, and a fresh second read by the runner's reviewer.
- **No CPU load tests 06:00Z–15:00Z.** No fixed sleeps; condition waits use deadlines of at least 10 s.
- Follow `.claude/skills/steward/SKILL.md` and `runner/standards.md`. The runner merges.
