# X-filter02-fix: Track Q: FILTER-02 fix (blocking, child-safety core; detail held)

Runner brief, 2026-12-04. Opus, core work: the content filter's locked floor. Slot 5. A held finding from the 2026-11-13 code review, re-checked on main on 2026-12-04; its detail comes by message from the runner only. Track Q lane F3 (runner records r32, #1259).

- **Branch:** `slice/X-filter02-fix` from current main. **PR title:** `X-filter02-fix: Track Q: FILTER-02 fix (blocking, child-safety core; detail held)`.
- **Owns (narrowed for lane F3, component level, README §5):** `crates/store/src/**`, `crates/store/tests/**`, `crates/pipeline/src/**`, `crates/pipeline/tests/**`, `crates/api/src/**` and `crates/api/tests/**` (narrowed by message), `crates/lodestar/src/**` only where the runner agrees, and `docs/decisions/*-X-filter02-fix.md`. `crates/filter/**` and `crates/classify/**` are lane F1's (X-sec-S4-15-17-18 is running there): call into them, don't change them; if you must, ask the runner first. Don't edit `runner/slices.yaml` or `runner/dashboard.yaml` (#1259 carries the entry).
- **Spec:** architecture §20 (§20.5.1, §20.5.2, §20.11), `docs/security/v1/README.md` §5, `runner/standards.md`.

## Step 0
Read the detail the runner sends. Reply with your plan: the change, where state is kept and how it migrates, how it reaches workers and snapshots, the tests, the cost on the §20.8 filter budget gate, and the PR split if it would be over ~1,500 lines. Wait for the go.

## Rules for held work
- Public text (code comments, test names, commit messages, the PR body, the decisions file) says only what the code now does. It never names the flaw, the trigger or the fix list, and never gives a finding's class. Held ids appear only in the PR title.
- Exact-input regression tests wait until after the release (README §5). Tests here assert the property generically, through the API operations a user takes.
- Synthetic examples only.
- On-disk format change: a migration with a test from the previous schema.
- /security-review before you mark ready. No fixed sleeps. No CPU load tests 06:00Z–15:00Z.
- Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`; the runner merges.
