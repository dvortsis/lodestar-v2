# X-stream-client-key (builder brief, 2026-12-11)

**Slice:** X-stream-client-key (its runner/slices.yaml entry is on main; read its notes). Core, Opus, API lane (no other crates/api slice runs beside it now). Fresh Opus review plus /security-review.
**Branch:** `slice/X-stream-client-key` from current `main`.
**PR title (exact):** `X-stream-client-key: The event and log streams use one client key with the rest of the API`
**Owns:** `crates/api/src/events.rs`, `crates/api/src/logs/**`, `crates/api/tests/**`, `docs/decisions/2026-12-11-X-stream-client-key.md`. Anything else is a step-0 question unless it is a one-line, obviously necessary touch you name in the PR body.

## Source
runner records r29 (find it under docs/decisions/, search for "X-stream-client-key" and r29): the runner's call that the event and log streams identify the client with the same client key the rest of the API uses (for per-client limits such as the live-events stream cap and its replace-the-oldest rule from X-crfix-api-insights), rather than their own scheme. Read the r29 text and the code it names first; confirm what "client key" means on main (grep crates/api for the shared key function) and follow it exactly.

## Do
1. Route the event and log streams' per-client accounting through the shared client key.
2. Tests: two streams from the same client share the cap; different clients don't; a request without the usual identity behaves as the rest of the API does. No fixed sleeps.
3. Decisions file: what changed and any behaviour a user could notice.
4. /security-review on the diff (cd into the worktree first): identity and limits are a security surface. Name any finding by id and severity only in public text if it is security-relevant, and report its detail only in your final answer.
