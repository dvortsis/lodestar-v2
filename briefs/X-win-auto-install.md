# X-win-auto-install: Windows: Install automatically and Always install security fixes

Runner brief, 2026-12-05. Opus, core work (the update chain: signed installs, concurrency and rollback).

- **Branch:** `slice/X-win-auto-install` from current main. **PR title:** `X-win-auto-install: Windows: Install automatically and Always install security fixes`. If step 0 splits it, the parts are `X-win-auto-install` (part 1) and `X-win-auto-install-b` (part 2), and the titles say so.
- **Owns:** `crates/lodestar/src/update/windows/**`, `crates/lodestar/tests/update_windows*.rs`, `docs/user/04-install-on-windows-and-linux.md`, `docs/user/appendix-b-settings-reference.md`, `docs/user/revisions.md`, `docs/decisions/*-X-win-auto-install.md`. Anything else (for example shared code in `crates/lodestar/src/update/*.rs`, or the Updates screen's text) is granted at step 0.
- **Never beside** M8-DOC-3b (shares the `docs/user/` files) or the held slices that own `crates/lodestar/src/update/**` (X-sec-S8-28, X-sec-S8-32). The runner keeps them apart; tell the runner if step 0 finds you need a file one of them owns.

## What to build
Owner decision §2.13 (`docs/owner-decisions.md`) gives every platform **Install automatically** at three levels (**Fixes only**, **Fixes and features**, **All releases**) and **Always install security fixes**. On Linux and Docker this exists. On Windows (MSI and portable) the watcher still only checks and notifies. Build both choices on Windows:
- on the existing signed, verified, windowed, health-checked and rolled-back path (`crates/lodestar/src/update/windows/`, the install window, probation and rollback);
- never for a release that needs manual steps;
- an MSI installed by hand can roll back its first unattended install (X-win-upd-first-rollback, merged).
- Read first: `docs/architecture.md` §12.2; the decisions files for PK-win-upd-1 to -3, the X-win-upd-* slices, X-crfix-update and X-win-upd-first-rollback; how Linux does it in `crates/lodestar/src/update/engine.rs`, `policy.rs` and `supervisor.rs`.
- **Docs:** the guide's lines saying Windows never installs unattended change with it. Follow the `user-docs` skill (`.claude/skills/user-docs/SKILL.md`): plain steps, the safe choice recommended (Fixes only, plus Always install security fixes).

## Step 0
Send the runner:
- What Windows does today, with file:line: where the watcher stops at "notify", and which pieces of the Linux auto-install path it can reuse.
- The plan: the decision rule (level × release kind × security flag × "needs manual steps"), where it runs, how it hands off to the existing helper/MSI/portable install, and what happens when a second check fires while an install is under way, the service is stopping, or the machine restarts mid-install.
- The tests: each must fail without its change. Include the decision table as a unit test, the concurrency cases above, and that a release needing manual steps is never installed. Windows-only code paths need tests that run on the Windows CI job; say which.
- The files you expect to change, any owns you need granted, and an estimate of changed lines (split if over ~1,500; the plan estimates 800 to 1,200).
Wait for the runner's go.

## Rules
- Never push a tag, publish a release or run a deploy. Never read, print or move a secret's value. Tests use test keys only.
- No CPU load tests 06:00Z–15:00Z. No fixed sleeps; condition waits use deadlines of at least 10 s.
- Run /security-review on the diff before `ready`. The runner has it reviewed fresh too.
- Check every claim in the PR body and the decisions file against the code and the tests before `ready` (B-7): each test you name exists, runs on CI, and fails without its change.
- Write branch names out in full when pushing (`git push -u origin slice/X-win-auto-install`).
- Push once per round of fixes. Follow `.claude/skills/steward/SKILL.md`. The runner merges.
- **Communication:** message the runner (`send_message` to `@parent`) for step 0 and `ready <PR> <full sha>`.
