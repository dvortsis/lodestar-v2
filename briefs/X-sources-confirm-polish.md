# X-sources-confirm-polish: Source settings confirmation: polish from the review of #1475

Runner brief, 2026-12-15. Opus, core.

- **Branch:** `slice/X-sources-confirm-polish`, from current main.
- **PR title:** `X-sources-confirm-polish: Source settings confirmation: polish from the review of #1475`.
- **Owns:** `crates/api/**`, `web/src/lib/features/sources/**`, `web/.size-limit.mjs`, `docs/user/**`, `docs/decisions/*-X-sources-confirm-polish.md`.
- **One at a time with any slice that shares its owns.**

## Items (from the review of #1475)
1. **One password check per confirmation in the consent dialog.** The dialog checks the password twice for one confirmation, so one user action spends two tokens of the confirmation limit. Make it one check, without weakening what the confirmation proves.
2. **A narrower account-setting lookup.** `is_account` reads the full source list to answer for one source. Look up only what it needs.
3. **A test for a mixed save:** one request that both stores and removes credentials.
4. **The guide's password note:** in `docs/user/08-*`, a note that changing an account source's settings asks for the admin password. Add it only if the Prowlarr how-to is on main; if not, say so in the PR and leave it.

## Step 0
Send the runner (by message): the plan per item, the files, an estimate of changed lines and the tests. Wait for the runner's go.

## Rules
- Run the full pre-push list in CLAUDE.md, the web checks and size:ci for anything under `web/`, and the `user-docs` skill's gates for `docs/user/`.
- /security-review on the diff (it touches confirmation and rate limits), and a fresh Opus self-review before the PR. No fixed sleeps.
- Follow `.claude/skills/steward/SKILL.md` and `runner/standards.md`. The runner merges.
