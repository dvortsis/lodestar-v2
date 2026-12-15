# X-torznab-key-view

Runner brief, 2026-12-15. Slot 4.

**Goal:** Torznab's view of an API key matches the Search API key view (`docs/decisions/2026-12-15-X-search-key-view.md`, #1495; `docs/decisions/2026-12-15-X-search-key-cursor.md`, #1497). What a key's Torznab answer holds and counts comes from the same clauses the Search API applies to a key (`visibility_clause` and the key's view in `crates/api/src/search.rs`).

**Owns:** `crates/api/src/torznab.rs`, `crates/api/src/torznab/**`, `crates/api/tests/torznab.rs`, `docs/decisions/*-X-torznab-key-view.md`. Ask the runner for any grant before editing another file. Read-only use of `crates/api/src/search.rs` and `crates/search` helpers is fine; changing them needs a grant.

**Spec:** architecture §18.7 (Torznab), the two decisions files above.

**Step 0:** reply to the runner with what differs today between a key's Torznab answer and a key's Search API answer (items, totals, attributes, paging), the plan, the file list and the tests, before coding.

**Bar:** `runner/standards.md`; fmt, clippy `-D warnings`, `cargo test -p lodestar-api`; `/security-review` on the diff; public text stays at "the key's Torznab view matches its Search API view" level.

**PR:** `X-torznab-key-view: <title>` on `slice/X-torznab-key-view`; add the `slices.yaml` gates entry only if one names this slice. Send the runner the head when CI is green.
