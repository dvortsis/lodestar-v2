# X-companion-sandbox-start: the sandbox level at each start, and the guide

Runner brief, 2026-12-18. Opus (companion sandbox, process supervision). Slot 3.

X-sec-S6-16 (#1507, `docs/decisions/2026-12-16-X-sec-S6-16.md`) shows the sandbox level (`full`, `partial` or `none`) at install. A `none` install needs an explicit acknowledgement. Two pieces were left for a follow-up:

1. **The level at start.** The level can drop after install. For example, the host boots a kernel without Landlock, or the companion moves to another machine with the data folder. A companion installed at `full` or `partial` then starts at a lower level with nobody told.
   - Record the level each install was confirmed at, and the acknowledgement if one was given.
   - At every launch (start, restart, the supervisor's restarts), compare `supervise::limits::host_sandbox()` with that record.
   - When the level is lower:
     - Don't start the companion. Say why in its row, with a stable reason code, and in the log as an event.
     - Let the owner accept the lower level, through the same acknowledgement as install: the screen's checkbox, `accept_unsandboxed` in the API, `--accept-unsandboxed` in the CLI. Accepting records the new level, and the companion starts.
     - A level that rises, or stays the same, needs nothing.
   - Companions installed before this change have no record. Treat their current level as the record on the first launch. Don't stop anything already running.
2. **The user guide.** In `docs/user/08-add-companions.md`, cover:
   - the Sandbox line on the install confirmation and on a companion's row;
   - the warning, and what it means for the reader's data;
   - the checkbox and `--accept-unsandboxed`;
   - the new "level dropped" state and how to accept it;
   - the guided path (install it yourself under another account) as the safer choice.
   Follow `.claude/skills/user-docs/SKILL.md`, and run its gates on `docs/user`.

- **Branch:** `slice/X-companion-sandbox-start`. **PR title:** `X-companion-sandbox-start: companion sandbox level at each start`.
- **Owns:**
  - `crates/companions/**`
  - `crates/lodestar/src/companions.rs`, `crates/lodestar/src/companion_wiring_guided_tests.rs`, `crates/lodestar/src/cli/companion.rs`, and the `--accept-unsandboxed` lines in `crates/lodestar/src/cli/mod.rs`
  - `crates/api/src/companions.rs`, `crates/api/src/dto/companions.rs`, `crates/api/tests/companions.rs`, and the OpenAPI entries for those routes
  - `web/src/lib/features/settings/companions/**`, `web/src/lib/features/companions/**`, `web/src/lib/features/wizard/companion/**`, and their messages (en, zh)
  - `docs/user/08-add-companions.md` and its images
  - `docs/decisions/*-X-companion-sandbox-start.md`

  Another slice holds other files in `crates/api`, so ask the runner before editing anything else there, or anywhere else. Size-limit changes to `web/.size-limit.mjs` need a runner call (§2.26): send the `npm run size:ci` numbers.
- **Step 0:** before coding, send the runner one message with:
  - where the install-time level is stored now, if anywhere;
  - your record format, and whether it needs a schema change (a store migration would need its own ruling);
  - the reason code's name;
  - how a launch refuses on Linux and on Windows;
  - the list of files.
- **Bar:** `runner/standards.md`. fmt, clippy `-D warnings`, `cargo test -p lodestar-companions -p lodestar-api -p lodestar`, and the web checks in CLAUDE.md for anything touched under `web/`. No fixed sleeps. Run `/security-review` on the change.
- **Process:** follow `.claude/skills/steward/SKILL.md`, and send `ready <PR> <full sha>`. The runner merges.
