# X-filter12-fix: FILTER-12 and S4-16 fix (important, child-safety core; detail held)

Runner brief, 2026-12-06. Opus, core work. Two held findings in the same area: FILTER-12 (Track Q) and S4-16 (from M8-SEC-4), both important. Surface: child-safety core. The runner gives you the findings' detail by message. No file on any branch, this brief included, holds it (`docs/security/v1/README.md` §5).

- **Branch:** `slice/X-filter12-fix` from current main. **PR title:** `X-filter12-fix: Track Q: FILTER-12 and S4-16 fix (important, child-safety core; detail held)`.
- **Owns (narrowed by the runner at launch):** `crates/filter/**`, `crates/classify/src/payload.rs` and the classify tests that cover it, `crates/api/src/filters.rs`, `crates/api/tests/filters*.rs`, `docs/decisions/*-X-filter12-fix.md`. Anything else (for example `crates/pipeline/**` or `crates/store/src/**`) is granted at step 0 only. X-crfix-enrich (part 1, `crates/pipeline/**`, `crates/sources*/**`, `crates/store/src/sources.rs`) is building now, so ask before touching those.
- **Locked floor.** This is child-safety core (README §3): no fix may weaken any floor or locked rule, and stored signatures for honest torrents must stay the same unless step 0 shows why not.
- **Public text** (PR title and body, commit messages, code comments, test names, decisions file) names each finding by id, severity and surface only. Describe the change by what it does in general terms ("the payload signature reads the file list more strictly", "exceptions are checked against the same rules as the signature"), never as "this closes a way to …". The decisions file records the decision, not the attack.
- **Spec:** `docs/architecture.md` §20 (CS-8 and CS-8a, §20.11 weakening changes); `docs/security/v1/README.md` §3 and §5; `runner/standards.md`.
- **Communication:** message the runner (`send_message`) for step 0 and `ready <PR> <full sha>`.

## Step 0
Send the runner:
- For each finding, whether it still holds on current main, with file:line.
- The plan for each, and how the two interact (the runner's message explains why they're briefed together).
- What happens to signatures already stored, and to exceptions users already saved that the new rule would refuse: kept, re-judged or flagged, and what the user sees.
- The files you expect to change, an estimate of changed lines (split if over ~1,500), and the tests. Each test must fail without its change. Include a property test or generated inputs for the signature where practical.
Wait for the runner's go.

## Rules
- No CPU load tests 06:00Z–15:00Z. No fixed sleeps; condition waits use deadlines of at least 10 s.
- The filter budget bound (§20.8) must hold; report the budget bench before and after if the judging path changes.
- Run /security-review on the diff before `ready`. The runner security-reviews it too, with an unanchored second read.
- Push once per round of fixes. Follow `.claude/skills/steward/SKILL.md`. The runner merges.
