# X-trigram-switch (builder brief, 2026-12-11)

**Slice:** X-trigram-switch (its runner/slices.yaml entry is on main; read its notes). Core, Opus; touches the search index's document build (on-disk format): fresh Opus review.
**Branch:** `slice/X-trigram-switch` from current `main`.
**PR title (exact):** `X-trigram-switch: A search.trigram setting: turn the trigram index off (low-resource mode off by default)`
**Owns:** `crates/lodestar/src/config.rs`, `crates/search/src/doc.rs`, `crates/lodestar/src/settings/search.rs`, `crates/lodestar/src/settings/golden/**`, `docs/decisions/2026-12-11-X-trigram-switch.md`. Anything else is a step-0 question unless it's a minimal, obviously necessary touch named in the PR body (for example passing the flag through to where documents are built, or the regex refusal's reason text).

## Source
runner records r16 (docs/decisions/2026-11-23-runner-records-r16.md), from RX-1's Q10 (c): RX-1 ships the trigram producer always on; this adds a `search.trigram` setting so a low-resource install can skip it. Default: on (low-resource mode off). When off, regex search is refused with a clear reason (and the API's existing error shape); results of non-regex searches are unchanged. Settings golden files are regenerated.

## Do
1. The setting in config and the settings registry (with help text in the settings' own style), defaulting to on.
2. When off, documents are built without the trigram field and regex clauses are refused with a clear, specific reason. Decide and document what happens when the setting flips on an existing index (rebuild needed? existing trigram data ignored?) — prefer the safe, simple choice and record it; a forced reindex or format change is a step-0 question.
3. Tests: default on matches today; off produces no trigram terms and refuses regex with the reason; non-regex results identical either way. Regenerate the settings golden files the documented way.
4. Decisions file. /security-review isn't required (not an untrusted-input parser change) unless you touch the regex path.
