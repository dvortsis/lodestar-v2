# X-upd-notice-owners-guide (builder brief, 2026-12-12)

**Slice:** X-upd-notice-owners-guide, follow-up from #1414 (X-upd-notice-owners). Docs, Opus worker. Fresh Opus review.
**Branch:** `slice/X-upd-notice-owners-guide` from current `main`.
**PR title (exact):** `X-upd-notice-owners-guide: the guide explains the update that couldn't confirm who owns running programs`
**Owns:** the user-guide page that lists Windows update notices (find it in step 0, likely docs/user/04-install-on-windows-and-linux.md or a troubleshooting chapter), `docs/user/revisions.md`, and this slice's own `runner/slices.yaml` entry (kind docs) and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`).

## Do
1. Use `.claude/skills/user-docs/SKILL.md`. Add the `install_refused_owners` notice: what the user sees on Settings → Updates (copy the app's en wording exactly from web/src/lib/features/settings/updates/messages/en.json), what it means in plain words, and what to do (Select Install now to try again; Event Viewer → Windows Logs → Application, source "Lodestar update helper", event ID 900, and which entry has the count), all checked against docs/decisions/2026-12-11-X-upd-notice-owners.md and the code.
2. Describe only the user-facing behaviour; add nothing about any held security finding beyond what the public decisions files already say.
3. Docs checks: docs_tool.py sync docs/user --check and lint_docs.py docs/user --strict. No screenshots unless Chromium is available here.
