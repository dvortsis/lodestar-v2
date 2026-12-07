# Runner fixes for main's nightly reds (2026-12-07)

The build runner's fixes for main: #1368, and the nightly reds of 2026-12-07 (this PR). These are the runner's calls under `docs/owner-decisions.md` §2.19. No owner decision changes.

## The advisory check runs on any manifest change (#1368)
- **Supersedes:**
  - the "When it runs" bullet of `2026-11-13-X-ci-advisories.md` that says only lockfile, `deny.toml` and CI-file changes run it;
  - the CI bullet of `2026-11-22-X-fuzz-advisories.md`, which adds `fuzz/Cargo.lock` to `ADVISORIES`.
- **Every `Cargo.toml` now sets the `advisories` filter:** the root one, `fuzz/`, `bench/` and `crates/*/`.
  - **Why:** a dev-dependency that becomes a normal one leaves `Cargo.lock` as it was, but `fuzz/Cargo.lock` has to change.
  - The PR that did this never ran the check, and main's `--locked` run refused the stale fuzz lockfile.

## serde_json 1.0.157 (RUSTSEC-2026-0649, RUSTSEC-2026-0650)
- **Two advisories against serde_json 1.0.154 were published before the nightly of 2026-12-07:**
  - deserializing a `RawValue` from a `Map` skips validation;
  - a crafted `RawValue` key can overflow the stack while parsing a `Value`.
  - 1.0.157 fixes both.
- **Every manifest that names a minimum now names 1.0.157:** `bench`, `companions` (an exact pin, as all its dependencies are), `integrations`, `sources-plugins`, `update` and `fuzz`. So no lockfile can resolve to a vulnerable version.
  - Both lockfiles and `web/licenses/rust.json` are regenerated. The licence is unchanged.
- **The shipped binary is covered too:** axum turns on serde_json's `raw_value` feature, so the advisories' paths applied to it, not only to fuzz. Lodestar's own code never uses `RawValue`.
- **The fuzz harness's private-key rule holds.** 1.0.157 leaves `value/de.rs` (`visit_map`, `KeyClassifier`) unchanged, and `common/private_key.rs` follows that file. Its comment now names 1.0.157.
  - 1.0.157 adds RawValue validation, which refuses the same first key by the same rule. `tpdb`'s reader reaches it only after the walk has read the whole document, so no harness result changes.

## A plugin-state test waits instead of counting (pipeline)
- **`the_writer_commits_while_plugins_write_state`** used to count the plugin's writes while the writer stored 20 discoveries.
  - **The problem:** on macOS a slow fsync let the writer finish inside one plugin write, so the count was 0. That's no stall, but the test failed.
- **It now waits, with the usual 10 s deadline, for another plugin write once the writer has stored every discovery.** A plugin the writer left stalled fails it.
  - The assertions on the writer's errors, the plugin's failed writes and its final state are unchanged.

## Fixture screenshot baselines
- **Search's fixture baseline (`search-fixture-linux.png`) was stale.** #1350 and #1356 changed Search's toolbar and rows, and updated the mock-route baselines.
  - The fixture baselines run only nightly, so nothing on those PRs regenerated them.
- **This PR regenerates the baselines with the `.update-snapshots` marker.** The runner checked the new image against the two PRs' intended change before removing the marker.
- **A candidate, not yet a slice:** run the fixture screenshots on a PR that changes `web/src/lib/features/search/`, so a stale baseline shows before merge.
