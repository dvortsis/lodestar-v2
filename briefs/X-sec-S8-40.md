# X-sec-S8-40: S8-40 fix (important, packaging; detail held)

Runner brief, 2026-11-29. Opus. A held finding from M8-SEC-8 (important, packaging). The detail comes to the session from the runner by message only (`docs/security/v1/README.md` §5). Nothing in this brief, the PR, commits, comments or the decisions file describes the flaw or how it could be used; they say only what the setup now does and recommends.

- **Branch:** `slice/X-sec-S8-40` from current main. **PR title:** `X-sec-S8-40: S8-40 fix (important, packaging; detail held)`.
- **Owns:** `packaging/**`, `docker-compose.yml`, `docs/user/**` and `docs/decisions/*-X-sec-S8-40.md`. Anything wider goes to the runner first.
- **Docs:** follow the project skill `user-docs` (`.claude/skills/user-docs/SKILL.md`) and the owner's `github-docs`: plain, matter-of-fact, define terms, recommend the safe choice.

## Step 0
Send the runner (by message) the plan: which files change and how, the safe default you recommend, any compose or template default that changes, and the estimate. Wait for the go. A change to an owner-set default goes to the runner first.

## Rules
- Any compose, template or script change keeps its existing tests and checks green; add a check where one fits (for example, the compose file's port binding).
- Follow `.claude/skills/steward/SKILL.md`. A fresh unanchored reviewer before ready. Message the runner `ready <PR> <full sha>`. The runner merges.
