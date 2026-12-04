# X-logscrub-fix-4: LOGSCRUB-07 follow-up fix (important, log redaction; detail held)

Runner brief, 2026-12-04. Opus, core. Slot 2. Held work; its detail comes by message from the runner only. Runner records r40 (#1293) added the slice entry.

- **Branch:** `slice/X-logscrub-fix-4` from current main. **PR title:** `X-logscrub-fix-4: LOGSCRUB-07 follow-up fix (important, log redaction; detail held)`.
- **Owns (component level, README §5):** `crates/log/**` and `docs/decisions/*-X-logscrub-fix-4.md`.
- **Spec:** `docs/security/v1/README.md` §5, `runner/standards.md`.

## Step 0
Read the detail the runner sends. Reply with your plan (the change, its tests, the size), and wait for the go.

## Rules for held work
- Public text (code comments, test names, commit messages, the PR body, the decisions file) says only what the code now does. It never names the flaw, the trigger or the fix list, and never gives a finding's class. Held ids appear only in the PR title.
- Exact-input regression tests wait until after the release (README §5). Tests here assert the property generically.
- Synthetic examples only. No fixed sleeps.
- /security-review before you mark ready. Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`; the runner merges.
