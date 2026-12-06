# X-flake-rebuild-dirbytes-win decisions

Slice `X-flake-rebuild-dirbytes-win` (runner queue item 3o): on Windows, `crates/search/tests/rebuild.rs` `a_v5_index_serves_while_current_is_built_resumed_and_swapped_in` panicked in its `dir_bytes` helper with access denied (os error 5), which reddened Windows CI for unrelated PRs.

## Decisions

- **The helper skips an entry it can't open because it is being deleted.** On Windows a directory that is deleted while something still holds it open stays listed, and opening it fails with access denied until the last handle closes. The likeliest one is the titles suggester's scratch directory under the live index (`titles/build-*`): a background build creates it and removes it when it finishes, so the walk can list it and then fail to open it. On Linux the same race shows up as `NotFound`.
- **The assertions keep their meaning.** Both checks that use the helper are lower bounds on the disk high-water mark (`hw > v5_bytes` and `hw >= v5_bytes + dir_bytes(root) / 2`), so a skipped entry can only loosen them, never fail them falsely. What gets skipped is transient scratch, not index data, so the loosening is negligible.
- **Only the expected errors, and only when opening an entry, are skipped.** `NotFound` on every platform and `PermissionDenied` on Windows only, each when opening a listed entry. An error reading the root, an error from inside a directory that did open (so a whole subtree can't quietly count as zero), and any other error still fail the test, so a real permission problem on Linux or macOS isn't masked.
- **No wait.** The brief allowed either skipping or waiting with a deadline; skipping keeps the measurement at the moment the test means, while waiting on handles the test doesn't control could stall until the deadline.
- **Proof:** a temporary Windows-only test ran the flaky test 40 times in a row in the PR's Windows CI job (`tests-a`), all passing alongside the normal run; it was removed before the ready signal.
