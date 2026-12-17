# X-sec-S6-10: S6-10, S6-13 and S6-14 fix (one blocking, two important; the cluster; detail held)

Runner brief, 2026-12-17. Opus, core. Held findings from M8-SEC-6. Slot 1. The runner sends the findings by message only. No file on any branch holds them, and none ever will before the release with the fix (`docs/security/v1/README.md` §5).

- **Branch:** `slice/X-sec-S6-10` from current main. **PR title:** `X-sec-S6-10: S6-10, S6-13 and S6-14 fix (the cluster)`.
- **Owns:** `crates/pipeline/**`, `crates/store/**`, `docs/decisions/*-X-sec-S6-10.md`.
  - Another open slice has a narrow grant on two files under `crates/store/tests/`. The runner names them by message. Don't touch them until the runner says that slice has merged.
  - Anything else goes to the runner first.
- **Spec:** `docs/security/v1/README.md` §5 (held findings), `docs/architecture.md` §19 (the cluster), `runner/standards.md`.

## Step 0
Confirm each finding on current main (the line numbers in the message are from an older head). Then reply to the runner by message with:
- the fix design for each;
- the tests;
- any wire or storage format change;
- the file list.

Wait for the go.

## Held-finding hygiene (binding)
- Public text gives only the ids, severity and surface ("the cluster"), plus the sentence "Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5)." This covers the PR, commits, decisions file, comments and test names.
- Code comments describe what the code does, not the flaw. Test names stay neutral. No exact-input repro tests: they're held for the post-release follow-up. If you write one, send it to the runner as a patch by message.
- No contrast words in public text ("now", "no longer", "instead of", "previously", "unchanged", "still", "before").
- Never say which tests fail on main. Commit subject: `Track Q: S6-10, S6-13 and S6-14 fix`; the body is the id/severity/surface line plus the §5 sentence.
- **Before any push,** send the runner `ready-local <sha>` with the diff stat, new test names and the decisions file text, then wait for the OK.

## Rules
- No fixed sleeps: condition waits need deadlines of at least 10 s.
- Run `/security-review` and a fresh second read ("fresh reviewer" in public text, no model name).
- Follow `.claude/skills/steward/SKILL.md`. After the push, message the runner `ready <PR> <full sha>`; the runner merges.
