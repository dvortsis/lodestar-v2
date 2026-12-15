# X-nightly-off-v1: 1.0 offers no Nightly update channel

Runner brief, 2026-12-15. Opus, core (update channels and signing).

- **Branch:** `slice/X-nightly-off-v1`, from current main.
- **PR title:** `X-nightly-off-v1: 1.0 offers no Nightly update channel`.
- **Owns:** `web/src/lib/features/settings/updates/**`, `crates/lodestar/src/settings/**` (goldens included), `crates/update/**`, `docs/user/**`, `docs/decisions/*-X-nightly-off-v1.md`. If the channel enum is in the API schema, `web/src/lib/api/openapi.json` and `web/src/lib/api/schema.d.ts` too (regenerated, never hand-edited). Ask before touching anything else.
- **One at a time with any slice that shares its owns.**

## The decision (owner-decisions §2.113, item 3)
No nightly signing key exists, and none will be made for 1.0. So 1.0 offers Stable and Beta only.

## Work
1. **The Updates screen** offers Stable and Beta. Nightly is not shown.
2. **The settings layer** refuses `nightly` as a new value, with a clear error, from the API, `config.toml` and the environment alike. Check how each source is validated today.
3. **An install already set to Nightly** (from config, env, or a stored setting) moves to Beta at start, with a one-line notice in the log and on the Updates screen. It's never left on a channel it can't verify. Decide whether the stored value is rewritten or mapped on read; say which in the decisions file.
4. **The updater** never fetches or trusts a nightly manifest in 1.0. If the nightly key slot exists in `crates/update`, leave the key code for 1.1, and make sure no path reaches it.
5. **The guide** (`docs/user/**`, user-docs skill and gates): channel text lists Stable and Beta; no mention of Nightly as an option. The update chapter's current Nightly lines change accordingly.
6. **Tests:** the UI shows two channels; the API refuses nightly; a nightly config maps to Beta with the notice; the updater refuses a nightly manifest. Update the existing advanced.test.ts cases that click Nightly.

## Step 0
Send the runner (by message): where each piece lives, the plan for item 3, the files, an estimate of changed lines and the tests. Wait for the runner's go.

## Rules
- Run the full pre-push list in CLAUDE.md, the web checks and size:ci for `web/`, and the user-docs gates for `docs/user/`.
- /security-review on the diff (update signing), and a fresh Opus self-review before the PR. No fixed sleeps.
- Follow `.claude/skills/steward/SKILL.md` and `runner/standards.md`. The runner merges.
