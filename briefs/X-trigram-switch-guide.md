# X-trigram-switch-guide (builder brief, 2026-12-12)

**Slice:** X-trigram-switch-guide, follow-up from #1405 (docs/decisions/2026-12-11-X-trigram-switch.md). Docs, Opus worker. Fresh Opus review.
**Branch:** `slice/X-trigram-switch-guide` from current `main`.
**PR title (exact):** `X-trigram-switch-guide: the user guide explains the substring search switch`
**Owns:** the user-guide page that covers search settings (find it in step 0 under docs/user/), `docs/user/appendix-b-settings-reference.md` (the search.trigram entry only), `docs/user/revisions.md`, and this slice's own `runner/slices.yaml` entry (kind docs) and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`).

## Do
1. Use the project skill `.claude/skills/user-docs/SKILL.md` (and the owner's github-docs skill it points to). Explain, for the §2.14 reader, what the setting does in the app's own words (read the Settings screen's en messages and the decisions file), the cost of turning it on (disk, index build time, what the app itself says), what happens while it builds, what turning it off does to saved searches and alerts that use substring matching, and the safe recommendation.
2. Every fact checked against the code or the app's own text; no invented numbers. Screenshots only if the skill's screenshot tooling works here without installing anything; otherwise say so in the PR.
3. Run whatever docs checks CI runs for docs/user (link checks, lint).
