# X-digest-core-gate-line: the digest names a held-back core re-judge in plain words

Runner brief, 2026-12-19Z. From X-core-gate-stalled-severity (#1588): the Insights digest lists every exception with its severity, but `crates/api/src/digest.rs` `alert()` has no sentence for the `filter_core_gate` kind, so a stuck re-judge reads as the generic "Needs attention: filter_core_gate." line.

## Do
1. Step 0 first: send the runner the sentence(s) for the moving and stuck cases, and where they come from (`docs/ui-glossary.md`, the Insights exception copy from #1583/#1588). Wait for approval.
2. Add the sentence for `filter_core_gate` in `digest.rs`, in the text, HTML and email copies, from the exception's own fields (progress, stalled_since); no torrent names.
3. Tests in `crates/api/src/digest.rs` tests / `crates/api/tests/digest.rs`: the moving and stuck cases render their sentence; the generic line is gone for this kind; the no-names test still holds.
4. Decisions file `docs/decisions/<date>-X-digest-core-gate-line.md`.

## Owns
- `crates/api/src/digest.rs`, `crates/api/tests/digest.rs`, `docs/decisions/*-X-digest-core-gate-line.md`.

## Gates
`cargo fmt --check`, workspace clippy `-D warnings`, `cargo test -p lodestar-api`. Fresh Opus review.
