# X-search-key-cursor: an API key's paging cursor holds only what the key's view allows

Runner brief, 2026-12-15. Opus, core (search cursors and leases, API key visibility).

- **Branch:** `slice/X-search-key-cursor`, from current main.
- **PR title:** `X-search-key-cursor: an API key's paging cursor holds only what the key's view allows`.
- **Owns:**
  - `crates/search/src/cursor.rs`, `crates/search/src/lease.rs` (and their tests);
  - `crates/api/src/search.rs`, `crates/api/tests/search_keys.rs`;
  - `docs/decisions/*-X-search-key-cursor.md`;
  - this slice's own `runner/slices.yaml` entry and `runner/dashboard.yaml` placement rule.
  - Step 0 names any other file; ask before touching it.
- **One at a time with any slice that owns `crates/search` or `crates/api/src/search.rs`.**

## Background
`docs/decisions/2026-12-15-X-search-key-view.md` (#1495): a key's hits and detail omit `id` and `score`, and "a key's paging cursor is covered by a follow-up slice". This is that slice. The runner sends the specifics by message; keep them out of public text (PR, decisions file, comments, test names) except at the level of "a key's cursor holds only what its view allows".

## Work
1. A key's `next_cursor` (and any other paging token a key receives) carries nothing a key's hits omit. Sessions keep today's cursors unchanged.
2. No new dependency without asking. Prefer server-side state the lease already keeps, with an opaque token for the key.
3. Cursors stay per view, per client, as #1485 made them; an expired or foreign token gets the existing `400 bad_cursor`.
4. Tests: a key pages through a result set and gets the same rows as one large page; a key's token reveals nothing the hits omit (the runner's message says what to assert); a session's cursor is unchanged; expiry and cross-view use refused. Mutate each guard and show a test fails.
5. Add this slice's own `runner/slices.yaml` entry (kind core, model opus, deps [X-search-key-view], spec §7) and a placement rule in `runner/dashboard.yaml`, then run `cd tools/status-connector && npm test`.

## Step 0
Send the runner (by message): where each piece lives, the token design, the files, an estimate of changed lines, and the tests. Wait for the runner's go.

## Rules
- Run the full pre-push list in CLAUDE.md, and the web checks if the API schema changes.
- Run /security-review on the diff, and a fresh Opus self-review before the PR. No fixed sleeps.
- Follow `.claude/skills/steward/SKILL.md` and `runner/standards.md`. The runner merges.
