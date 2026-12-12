# X-guide-polish (builder brief, 2026-12-12)

**Slice:** X-guide-polish, two guide wording follow-ups from earlier reviews (#1419 re-review, #1414 review). Docs slice, Opus worker. Fresh Opus review.
**Branch:** `slice/X-guide-polish` from current `main`.
**PR title (exact):** `X-guide-polish: The guide says how Torznab searches are read and what the update helper logs`
**Owns:** `docs/user/**` (only the two passages below), `docs/decisions/2026-12-12-X-guide-polish.md`, and this slice's own `runner/slices.yaml` entry and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`).

## Problem
1. `docs/user/05-use-lodestar.md`, the trigram (pattern search) switch section: the #1419 re-review asked that it say plainly that Lodestar reads a Torznab app's searches as plain words. Check what the code does (`crates/api/src/torznab.rs` and the query path it calls) and make the guide's sentence state exactly that, no more. If the current text already says it correctly, change nothing there and say so in the report.
2. The guide's text on the Windows update notice for `install_refused_owners` (find it in `docs/user/`): per `docs/decisions/2026-12-11-X-upd-notice-owners.md` (the "Grounded in what the code does" bullet), on the copy path a second Error names the refusal without the count. Make the guide's Event Viewer words true for both paths, as the in-app text already is.

## Do
1. Step 0: read the two decisions files and the code each passage describes. Follow the `user-docs` skill (`.claude/skills/user-docs/SKILL.md`) for style.
2. Make the fixes. Record them in the decisions file (one bullet each, superseding nothing unless a decision changes).
3. Run the repo's docs checks that CI runs on `docs/user` (find them in `.github/workflows`; run them locally where possible).
