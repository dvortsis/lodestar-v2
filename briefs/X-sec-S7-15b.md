# X-sec-S7-15b: S7-15 follow-ups (polish, integrations; detail held)

Runner brief, 2026-12-15. Opus, core. Held findings: `docs/security/v1/README.md` §5 applies in full. After X-sec-S7-15 (#1480, merged).

- **Branch:** `slice/X-sec-S7-15b`, from current main.
- **PR title:** `X-sec-S7-15b: S7-15 follow-ups (polish, integrations; detail held)`.
- **Owns:** `crates/lodestar/**`, `web/src/lib/features/settings/**`, `web/.size-limit.mjs`, `docs/decisions/*-X-sec-S7-15b.md`. Grants come by message.
- **One at a time with any slice that shares its owns.**
- **The items** come from the runner by message. No file on any branch holds them.

## Step 0
Send the runner (by message): the plan per item, the files, an estimate of changed lines and the tests. Wait for the runner's go.

## Rules
- **Held text:** public text (commits, PR body, decisions file, test names, comments) names the finding only by id, severity and surface. No mechanism, no inputs, no hints. Check it yourself before the first push.
- **Every push waits for the runner's hygiene review,** commit bodies included: send the diff by message first.
- **Commit subject:** `X-sec-S7-15b: Track Q: S7-15 follow-ups`. The body: "Follow-ups for S7-15 (important), surface integrations (M8-SEC-7). Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5)." plus the trailers.
- /security-review on the diff, and a fresh Opus self-review before the PR. No fixed sleeps.
- Follow `.claude/skills/steward/SKILL.md` and `runner/standards.md`, including the web checks for anything under `web/`. The runner merges.
