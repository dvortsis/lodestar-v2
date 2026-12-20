# X-sec-S8-16

Slot 2. Track Q, held. Branch `slice/X-sec-S8-16` from current main. The runner sends the scope by message only.

## Public text
- PR title: `X-sec-S8-16: S8-16 fix (api search)`.
- Commit subject: `Track Q: S8-16 fix`.
- PR body, decisions file, comments and test names describe the feature only. The body carries "Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5)." and "Fresh reviewers' blocking and important findings are addressed".
- Every push waits for the runner's hygiene review (ready-local first).

## Owns (refine at step 0)
- `crates/api/src/search.rs`, `facets.rs`, `suggest.rs` (the search entry paths);
- `crates/search/` if the shared piece belongs there;
- tests;
- `docs/decisions/2026-12-20-X-sec-S8-16.md`.

## Done when
- The scope's rule holds, with a deterministic test (no fixed sleeps).
- fmt, workspace clippy `-D warnings`, and the api and search crates' tests are green.
- A fresh Opus review and a security pass are done.
