# X-sec-S1-47: S1-47 fix (important, metainfo; detail held)

Runner brief, 2026-12-17. Opus, core, security-sensitive (untrusted-input parser). Slot 3. It blocks G-v1-security.

- **Branch:** `slice/X-sec-S1-47`, from current main. **PR title:** `X-sec-S1-47: <neutral title>`.
- **Owns:** `crates/metainfo/**` and `docs/decisions/*-X-sec-S1-47.md`. Ask the runner before editing anything else; the runner adds the `runner/slices.yaml` and dashboard entries.
- **Spec:** `docs/security/v1/README.md` §5, `docs/security/v1/1-network.md` (M8-SEC-1), BEP 52.
- **Detail:** the runner sends the finding's detail by message. No file, commit, PR, comment, test name or code comment on any branch may hold it or hint at it (README §5).
  - Public text names the finding by id, severity and surface only, with the standard sentence: "Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5)."
  - Code comments describe what the code does, not what was wrong.
  - The decisions file opens with one line naming the id, severity and surface, then lists behaviours (pattern: `docs/decisions/2026-12-17-X-sec-S1-46.md`).
  - No contrast wording: "now", "no longer", "instead of", "before", "previous", "still", "unchanged", "replaces", "supersedes".
  - Commit subjects are neutral ("Track Q: S1-47 fix"), with a body of the id/severity/surface line plus the standard sentence.
- **Step 0:** confirm the finding holds on main. Then reply to the runner with the plan, the file list and the tests, before coding.
- **Bar:** `runner/standards.md`.
  - fmt, clippy `-D warnings`, and `cargo test -p lodestar-metainfo` with the goldens.
  - Add property tests or a fuzz target for any parser change.
  - If a dependency changes, check `fuzz/Cargo.lock` (CI runs it `--locked`).
  - No fixed sleeps. Run `/security-review`, then a fresh self-review.
  - Send the runner the head before every push.
- **Process:** follow `.claude/skills/steward/SKILL.md`, and message the runner `ready <PR> <full sha>`. The runner merges.
