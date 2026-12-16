# X-sec-S6-18b: S6-18 follow-up (important, integrations; detail held)

Runner brief, 2026-12-16. Opus, core, security-sensitive. Slot 3. It blocks G-v1-security and R-sec-cut.

- **Branch:** `slice/X-sec-S6-18b`, from current main. **PR title:** `X-sec-S6-18b: <neutral title>`.
- **Owns:** `crates/integrations/**`, `crates/companions/**`, `crates/lodestar/**` and `docs/decisions/*-X-sec-S6-18b.md`. Ask the runner for any other grant (for example `crates/api/**` or the web folders) before editing that file. The runner adds the `runner/slices.yaml` entry and dashboard placement; don't edit those files.
- **Never** add a dev-dependency on a `testing` feature to `crates/lodestar/Cargo.toml`. CI's feature guard fails on it. Use a public constructor instead, as #1513 did.
- **Spec:** `docs/security/v1/README.md` §5, `docs/security/v1/6-cluster.md` (M8-SEC-6), `docs/decisions/2026-12-16-X-sec-S6-18.md` (merged just before this slice, in the same area) and `docs/decisions/2026-12-16-X-sec-S6-16.md`.
- **Detail:** the runner sends the findings' detail by message. No file, commit, PR, comment, test name or code comment on any branch may hold it or hint at it (README §5).
  - Public text names the finding by id, severity and surface only, with the standard sentence: "Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5)."
  - Code comments describe what the code does, not what was wrong.
  - The decisions file opens with one line naming the id, severity and surface, then lists behaviours with no ids on them (pattern: `docs/decisions/2026-12-14-X-sec-S2-11.md`).
  - No contrast wording: "now", "no longer", "instead of", "before", "previous", "still", "unchanged", "replaces".
- **Step 0:** before coding, reply to the runner with the plan, the file list, any new UI strings (en and zh) and the tests.
- **Bar:** `runner/standards.md`.
  - fmt, clippy `-D warnings`, and `cargo test` for each crate you touch. Windows-only code gets a Windows CI run; keep per-request process spawns off hot paths.
  - Regenerate `openapi.json` and `schema.d.ts` with the repo's tooling if the API changes; never by hand.
  - For any web change: `npm run check`, `npx vitest run`, `npm run build` and `npm run size:ci`.
  - No fixed sleeps: wait for a condition, with a deadline of at least 10 s.
  - Run `/security-review` on the diff, then a fresh self-review.
  - Send the runner the head before every push, and push once per round.
- **Process:** follow `.claude/skills/steward/SKILL.md`, and message the runner `ready <PR> <full sha>`. The runner merges.
