# X-filter03-leftovers-3: Track Q: FILTER-03 follow-up, part 3 (child-safety core; detail held)

Runner brief, 2026-12-04. Opus, core work in the host crate. Slot 6. Held work; its detail comes by message from the runner only. Runner records r39 (#1287) adds the slice entry; step 0 can start before it merges.

- **Branch:** `slice/X-filter03-leftovers-3` from current main. **PR title:** `X-filter03-leftovers-3: Track Q: FILTER-03 follow-up, part 3 (child-safety core; detail held)`.
- **Owns (component level, README §5):** `crates/lodestar/src/**`, `crates/lodestar/tests/**`, and `docs/decisions/*-X-filter03-leftovers-3.md`. The runner narrows this by message; X-crfix-companions and X-crfix-update are open in the same crate, so edit only the files the runner names.
- **Spec:** architecture §20, `docs/security/v1/README.md` §5, `runner/standards.md`.

## Step 0
Read the detail the runner sends. Reply with your plan (the change, its tests, the files, the size), and wait for the go.

## Rules for held work
- Public text (code comments, test names, commit messages, the PR body, the decisions file) says only what the code now does. It never names the flaw, the trigger or the fix list, and never gives a finding's class. Held ids appear only in the PR title.
- Exact-input regression tests wait until after the release (README §5). Tests here assert the property generically.
- Synthetic examples only.
- /security-review before you mark ready. No fixed sleeps. No CPU load tests 06:00Z–15:00Z.
- Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`; the runner merges.
