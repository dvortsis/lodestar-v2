# X-win-upd-manual-rollback-2: Windows manual Roll back, wired

- **Kind:** core, Opus. **Branch:** `slice/X-win-upd-manual-rollback-2` from fresh `origin/main`. **PR title:** `X-win-upd-manual-rollback-2: Windows manual Roll back, wired: the API, lodestar rollback --update and a scrubbed snapshot`.
- **Owns** (from `runner/slices.yaml`; refine at step 0): `crates/lodestar/src/update/windows/**`, `crates/lodestar/src/cli/rollback.rs`, `crates/lodestar/tests/update_windows*.rs`, `web/src/lib/features/settings/updates/**`, `docs/user/04-install-on-windows-and-linux.md`, `docs/user/revisions.md`, `docs/decisions/*-X-win-upd-manual-rollback-2.md`. If `crates/api` or `check.rs` outside these must change, name the files at step 0.
- **Spec:** §12.2; `docs/decisions/2026-11-12-X-win-upd-manual-rollback.md`, "What's left" items 1–5 (that file is the task list); `docs/decisions/*-X-win-auto-install.md` (merged in #1344, which shares `update/windows/**`).
- **Deps:** X-win-auto-install (merged). Fill work, not an R-v1-cut dependency: if this isn't merged at the cut, 1.0 ships Windows with automatic rollback only, as a known limit.

## The work (follow-ups 1–5 of part 1)
1. **Scrub before restore (content safety, blocking).** The service runs `snapshots::purge_for_restore` on the recorded snapshot before it asks the helper, as `lodestar rollback` does. If it can't scrub, it refuses. The helper restores the scrubbed copy: it hashes the snapshot after the service has stopped. Test: a snapshot holding a purged source's credentials and consent, and a hash deleted since, comes back without them; a scrub failure refuses with a clear reason.
2. **The helper's `rollback` request** (`helper.rs`): calls `rollback::manual` after `resume`, writes `result.json` and the Event Log answers.
3. **The API** (`check.rs`): `rollback.available` and `rollback.reason` from a check the service can make, using a copy of the plan the service account can read. Roll back writes the request and starts the helper's task. The Updates screen's confirmation names the torrents stored since the install, which are lost.
4. **Docs:** the guide's "automatic rollback only" lines, and the `not_built_yet` comments in `check.rs` and `windows/mod.rs`. Follow the `user-docs` skill.
5. **Tests:** unit tests run in CI's Windows job. The real service and installer path is the owner's manual M6 check: list the steps in the PR body, don't run anything on the owner's machines.

## Rules
- **Step 0:** before code, message the runner a plan: the scrub's order relative to stop and hash, the request format, how the service reads the plan, the refined owns, and an estimate of changed lines. Wait for `go`.
- Security-sensitive: helper requests are a privilege boundary (the service runs as the service account, the helper as SYSTEM). The PR gets /security-review plus a fresh review.
- No fixed sleeps in tests; condition waits of at least 10 s.
- Self-review per `.claude/skills/steward/SKILL.md`, then message the runner `ready` with the head sha.
