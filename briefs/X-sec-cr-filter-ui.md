# X-sec-cr-filter-ui: APIFEAT-02 and WEBFEAT-02 fix (important, content safety; detail held)

Runner brief, 2026-12-18. Opus, core, security-sensitive. Slot 3. It blocks R-v1-cut and G-v1-security.

- **Branch:** `slice/X-sec-cr-filter-ui`, from current main. **PR title:** `X-sec-cr-filter-ui: APIFEAT-02 and WEBFEAT-02 fix (content safety)`.
- **Owns:** `crates/api/**`, `crates/store/src/**`, `web/src/lib/features/filters/**`, `web/src/lib/api/openapi.json`, `web/src/lib/api/schema.d.ts` and `docs/decisions/*-X-sec-cr-filter-ui.md`. Ask the runner before editing anything else.
  - Another open PR (#1543) and its follow-up edit `crates/store/src/lib.rs`, `crates/store/src/blob_check.rs`, `crates/store/src/schema.rs` and the filters API's adult-correction route. Keep clear of those, and ask the runner first if you need them.
  - The runner adds the `runner/slices.yaml` and dashboard entries; don't edit those files.
- **Spec:** `docs/security/v1/README.md` §5, `docs/architecture.md` §20 (content safety) and §10 (UI), `docs/ui-glossary.md`, `docs/design-tokens.md`.
- **Detail:** the runner sends the findings' detail by message. No file, commit, PR, comment, test name or code comment on any branch may hold it or hint at it (README §5).
  - Public text names each finding by id, severity and surface only, with the standard sentence: "Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5)."
  - Code comments describe what the code does, not what was wrong.
  - The decisions file opens with one line naming the ids, severity and surfaces, then lists behaviours with no ids on them (pattern: `docs/decisions/2026-12-14-X-sec-S2-11.md`). No "What a user may notice" section, and no marking of which tests fail on main.
  - No contrast wording: "now", "no longer", "instead of", "before", "previous", "still", "unchanged", "replaces", "supersedes", "stricter", "removed".
  - Commit subjects are neutral ("Track Q: APIFEAT-02 and WEBFEAT-02 fix"), with a body of the id/severity/surface line plus the standard sentence.
- **Step 0:** confirm each finding still holds on main, since the filters API has changed since the review. Drop any that are fixed and say which commit fixed them. Then reply to the runner with the plan, the file list, any new UI strings (from the feature's `messages/en.json`), any number you'd set, and the tests, before coding.
- **Bar:** `runner/standards.md`.
  - Rust: fmt, clippy `-D warnings`, and `cargo test` for each crate you touch.
  - In `web/`: `npm run check`, `npx vitest run`, `npm run build` and `npm run size:ci`.
  - Tokens only, with no hex values in components.
  - No fixed sleeps: wait for a condition, with a deadline of at least 10 s.
  - Run `/security-review` on the diff, then a fresh self-review.
  - Send the runner `ready-local <sha>` with the diff stat, test names, new strings and decisions text before every push, and push once per round.
- **Process:** follow `.claude/skills/steward/SKILL.md`, and message the runner `ready <PR> <full sha>`. The runner merges.
