# X-filter05-fix: Track Q: FILTER-05 fix (blocking, child-safety core; detail held)

Runner brief, 2026-12-04. Opus, core work: the content filter's core. A held finding from the 2026-11-13 code review, re-checked on main on 2026-12-04 and raised to blocking under `docs/security/v1/README.md` §3. Its detail comes by message from the runner only. Track Q lane F1 (runner records r32, #1259): it starts once X-sec-S4-15-17-18 (#1260) has merged, and X-apifeat01-fix follows it.

- **Branch:** `slice/X-filter05-fix` from current main, after #1260 has merged. **PR title:** `X-filter05-fix: Track Q: FILTER-05 fix (blocking, child-safety core; detail held)`.
- **Owns (component level, README §5):** `crates/filter/**`, and the other components `runner/slices.yaml` lists for this slice only where the runner agrees by message, plus `docs/decisions/*-X-filter05-fix.md`. Don't edit `runner/slices.yaml` or `runner/dashboard.yaml`.
- **Spec:** architecture §20 (§20.4, §20.5), `docs/security/v1/README.md` §3 and §5, `runner/standards.md`.

## Step 0
Read the detail the runner sends. Reply with your plan: the change, which stored torrents it re-judges (and how the core version bump reaches them), the tests, the cost on the §20.8 filter budget gate, and the PR split if it would be over ~1,500 lines. Wait for the go.

## Rules for held work
- Public text (code comments, test names, commit messages, the PR body, the decisions file) says only what the code now does. It never names the flaw, the trigger or the fix list, and never gives a finding's class. Held ids appear only in the PR title.
- Exact-input regression tests wait until after the release (README §5). Tests here assert the property generically.
- Synthetic examples only.
- /security-review before you mark ready. No fixed sleeps. No CPU load tests 06:00Z–15:00Z.
- Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`; the runner merges.
