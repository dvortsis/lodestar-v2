# X-core-gate-stalled-severity decisions (#1588)

Insights' `filter_core_gate` exception is an error once the core re-judge is stuck, and a warning while it moves. Calls were made by message with the runner and are flagged to the owner under §2.19.

Owns, by the runner's grants:
- the core-gate exception in `crates/api/src/insights.rs` (`core_gate`);
- its assertions in `crates/api/tests/insights.rs`;
- the `exceptions[]` row in `docs/metrics.md`;
- this file.

## The severity
- **Stuck (`stalled_since` set): an error.** While the gate holds, search and browse show only the torrents already checked. A re-judge stuck on one batch keeps most of the library out until someone acts (runner's brief, from the #1583 review).
- **For the stuck case, this overrides "a warning" for `filter_core_gate`** in `docs/decisions/2026-12-18-X-pack-switch-prompt-b.md` (its Insights bullet).
- **Moving: a warning,** since it clears by itself when the re-judge finishes.
- **The choice follows the other exceptions' pattern:** a severity picked from the exception's own state, as `data_filesystem` does for a network filesystem.

## What else reads the severity
- **The web:** the Insights overview's exceptions list shows the severity it's sent, with its icon and label, and puts errors first (`sortExceptions`). Nothing in the web keys on this kind's severity, and #1583's component test covers an error-level core gate. Nothing in `web/` changes.
- **The alert rules (X-notify-dispatch):** they read health (`insights::health_now`: paused, writer stalled, index lag), not Insights exceptions. A stuck re-judge sends no alert of its own. Nothing there changes.
- **The digest email:** it lists every exception with its severity. A stuck re-judge appears there as `Error`, worded by the digest's generic line (`Needs attention: filter_core_gate.`), since the digest has no sentence for this kind. That's a known gap. A sentence of its own follows as a separate change once the digest's open work has merged (runner, 2026-12-19); `digest.rs` isn't changed here.

## Tests
`crates/api/tests/insights.rs`: the gate's exception is a warning in phase 1, and an error once putting aside what wouldn't read has failed three times in a row. Both mutations are caught: severity always a warning fails the stuck assertion, and the condition inverted fails the moving one.
