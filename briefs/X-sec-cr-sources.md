# X-sec-cr-sources: PIPE-04, SRC-07 and IMP-02 fix (important, sources and importers; detail held)

Runner brief, 2026-12-04. Opus, core. Slot 1. Held work; its detail comes by message from the runner only. Follows X-sec-cr-wire-b (#1289, merged).

- **Branch:** `slice/X-sec-cr-sources` from current main (for a split, `slice/X-sec-cr-sources` then `slice/X-sec-cr-sources-r2`, …). **PR title:** `X-sec-cr-sources: PIPE-04, SRC-07 and IMP-02 fix (important, sources and importers; detail held)`, with "(part N)" when split.
- **Owns (component level, README §5):** `crates/pipeline/**`, `crates/sources/**`, `crates/sources-plugins/**`, `crates/sources-importers/**`, `crates/store/src/**`, `crates/tracker-scrape/**`, `crates/api/src/**`, `docs/decisions/*-X-sec-cr-sources.md`. The runner narrows this by message while other PRs are open in those crates.
- **Spec:** `docs/security/v1/README.md` §5, `runner/standards.md`.

## Step 0
Read the detail the runner sends. Reply with your plan (the changes, their tests, the files, the size, and a split into parts if it goes past about 1,500 changed lines), and wait for the go.

## Rules for held work
- Public text (code comments, test names, commit messages, the PR body, the decisions file) says only what the code now does. It never names the flaw, the trigger or the fix list, and never gives a finding's class. Held ids appear only in the PR title.
- Exact-input regression tests wait until after the release (README §5). Tests here assert the property generically.
- Synthetic examples only. No fixed sleeps. No CPU load tests 06:00Z–15:00Z.
- /security-review before you mark ready. Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`; the runner merges.
