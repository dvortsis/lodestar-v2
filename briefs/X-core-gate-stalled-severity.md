# X-core-gate-stalled-severity: a stuck core re-judge shows as an error

Runner brief, 2026-12-19. Slot 3. Small, api plus a web check.

From the #1583 review: Insights' `filter_core_gate` exception is always `Severity::Warning` (`crates/api/src/insights.rs`, `core_gate()`, about l.2078), even when the re-judge is stuck (`stalled_since` set). While the gate holds, search and browse show only the torrents already checked, so a stuck re-judge hides most of the library until someone acts. That's an error by the exception rules in `docs/metrics.md` (read its severity rules and the exceptions table first).

1. **The change:** `Severity::Error` while `stalled` is set; `Warning` otherwise. Follow how other exceptions pick their severity, and the metrics.md exceptions row for `filter_core_gate` (update that row).
2. **The UI:** #1583's Exceptions view shows the severity the API sends. Check that an error-level core-gate exception renders and sorts as other error exceptions do (Overview attention, any badge or count). Change nothing in `web/` unless it doesn't; if it doesn't, ask first.
3. **Alerts:** check whether an error-level Insights exception feeds the alert rules (X-notify-dispatch). If it does, say what a stuck re-judge would now send, and ask before changing anything there.
4. **Tests:** the api test that a stalled gate is Error and an unstalled one Warning; mutation-check it.

- **Branch:** `slice/X-core-gate-stalled-severity`. **PR title:** `X-core-gate-stalled-severity: a stuck core re-judge shows as an error`.
- **Owns:** `crates/api/src/insights.rs` (the core-gate exception only), `crates/api/tests/insights.rs`, the `docs/metrics.md` exceptions row, `docs/decisions/2026-12-19-X-core-gate-stalled-severity.md`. Ask before anything else.
- No step 0 needed unless item 2 or 3 turns something up. Follow `.claude/skills/steward/SKILL.md`; send `ready <PR> <head sha>` after ci-ok.
