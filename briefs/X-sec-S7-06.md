# X-sec-S7-06: S7-06 fix (important, logging; detail held)

Runner brief, 2026-12-06. Opus, core: logging. A held finding from M8-SEC-7 (#1313): `docs/security/v1/README.md` §5 applies in full.

- **Branch:** `slice/X-sec-S7-06`, from current main (after #1332).
- **PR title:** `X-sec-S7-06: S7-06 fix (important, logging; detail held)`.
- **Owns:** `crates/log/**`, `crates/lodestar/src/logging/**`, `docs/decisions/*-X-sec-S7-06.md`. Anything else needs the runner's grant at step 0.
- **One at a time with X-logscrub-anchored,** which also owns `crates/log/**` and follows this slice.
- **The detail** comes from the runner by message. No file on any branch holds it. The runner's message also names one item folded in from the X-logscrub-fix-5 review.

## Step 0
Send the runner (by message) the design for each item, the files you expect to change, an estimate of changed lines, the tests, and any effect on callers outside the owns. Wait for the runner's go.

## Rules
- **Held text:** public text (commits, PR body, decisions file, test names, comments) names the finding only by id, severity and surface. No mechanism, no file paths in the decisions file.
- **No change to what the scrubber hides** in this slice; that is X-logscrub-anchored's.
- **/security-review** on the diff, and a fresh second read by the runner's reviewer.
- **No CPU load tests 06:00Z–15:00Z.** No fixed sleeps; condition waits use deadlines of at least 10 s.
- Before `ready`, `git diff --stat origin/main...HEAD` lists only owned or granted files.
- Follow `.claude/skills/steward/SKILL.md` and `runner/standards.md`. The runner merges.
