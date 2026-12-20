# X-sec-S4-09-c

Runner brief, 2026-12-20T02:25Z. Held fix (Track Q): S4-09 fix, part 3 (important, network). Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). The runner sends the detail by message only.

## Owns
- `crates/filter/src/held.rs` and its tests;
- the place in `crates/lodestar/src` that builds the node's held check, as the runner's message names it;
- `docs/decisions/2026-12-20-X-sec-S4-09-c.md`, with a heading naming the PR.

## Process
1. **Step 0:** read the runner's message and reply with a plan.
2. **Before you push:** send ready-local with the commit subject, the PR title and body, the decisions text and the test names. Public texts follow the held-findings rules in the runner's message. The push waits for the runner's hygiene review.
3. Branch `slice/X-sec-S4-09-c` from main. Commit subject: `Track Q: S4-09 fix`. Follow `.claude/skills/steward/SKILL.md`.
