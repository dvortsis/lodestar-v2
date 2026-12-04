# X-filter03-leftovers: Track Q: FILTER-03 follow-up (child-safety core; detail held)

Runner brief, 2026-12-04. Opus, core work: the content filter's re-judge and restore paths. Slot 5. Held work; its detail comes by message from the runner only. Track Q lane F3 (runner records r32, #1259).

- **Branch:** `slice/X-filter03-leftovers` from current main. **PR titles:** `X-filter03-leftovers: Track Q: FILTER-03 follow-up (child-safety core; detail held)`; a second PR, if you split, adds ` (part 2)`.
- **Owns (component level, README §5):** `crates/filter/**`, `crates/store/**`, `crates/search/src/**`, `crates/pipeline/**`, `crates/api/src/**`, `crates/api/tests/**`, `crates/update/**`, `crates/lodestar/src/**`, `web/e2e/**` (fixture specs only), and `docs/decisions/*-X-filter03-leftovers*.md`. The runner narrows these by message: X-sec-S4-15-17-18 is running in `crates/filter/**` at the same time. Don't edit `runner/slices.yaml` or `runner/dashboard.yaml`.
- **Spec:** architecture §20 (§20.3, §20.5, §20.11), `docs/security/v1/README.md` §5, `runner/standards.md`.

## Order
1. **Part 1, first and on its own:** the item the runner marks urgent. It blocks three open UI PRs and another held fix, so keep it small and fast.
2. **Part 2:** the remaining items, except any the runner says wait on the owner.

## Step 0
Read the detail the runner sends. Reply with your plan for part 1 (cause, change, tests, the fixture e2e specs it turns green) and a short outline of part 2. Wait for the go.

## Rules for held work
- Public text (code comments, test names, commit messages, the PR body, the decisions file) says only what the code now does. It never names the flaw, the trigger or the fix list, and never gives a finding's class. Held ids appear only in the PR title.
- Exact-input regression tests wait until after the release (README §5). Tests here assert the property generically.
- Synthetic examples only.
- /security-review before you mark ready. No fixed sleeps. No CPU load tests 06:00Z–15:00Z.
- Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`; the runner merges.
