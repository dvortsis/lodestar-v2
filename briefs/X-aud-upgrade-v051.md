# X-aud-upgrade-v051: one upgrade test from a data folder that v0.5.1 wrote

Runner brief, 2026-12-13. Opus, core. Fresh Opus review.

- **Who decided:** the audit of 2026-12-12 (F-011, runner records r50). R-sec-cut, the security release for v0.5.1 users (owner-decisions §2.107 item 67), waits on this slice: the release must upgrade a real v0.5.1 data folder safely.
- **Slice:** read its `runner/slices.yaml` entry on main. The entry stays as it is: don't add or edit one.
- **Branch:** `slice/X-aud-upgrade-v051` from current `main`.
- **PR title (exact):** `X-aud-upgrade-v051: One upgrade test from a data folder the v0.5.1 binary wrote: migrate, reindex, search`
- **Owns:**
  - `crates/lodestar/tests/upgrade_v051.rs`;
  - `crates/lodestar/tests/fixtures/v051/**`;
  - `docs/decisions/*-X-aud-upgrade-v051.md`.

  WK-G runs beside you and adds `cluster_gate.rs` and `worker_rss.rs` in the same folder. Edit no other file there.

## Do
1. **Step 0:** say how you'll make the fixture, how big it will be, and how the test drives the upgrade (the same code path a user's first start of the new version takes). Message the runner and wait for `go`.
2. **The fixture.**
   - **Getting v0.5.1:** use the released binary, `lodestar-0.5.1-x86_64-linux-musl.tar.gz` from the v0.5.1 GitHub release. Check its sha256 against the release's `SHA256SUMS`. Verify `SHA256SUMS.minisig` too, if the release-signing public key is in the repo.
   - **Writing the data folder:** run v0.5.1 in your container on a fresh data folder, with the network off (no crawl, no outbound traffic). Load a small, synthetic set of torrents through a path v0.5.1 supports offline. Use only synthetic names, never real torrent names.
   - **Committing it:** commit the data folder, kept small (well under 1 MB). Record the v0.5.1 tag, the binary's sha256, the fixture's sha256 and how it was made, both in the decisions file and in a README in the fixture folder.
3. **The test:**
   - open that folder with the current code: V12 to the current store version, plus the search rebuild, in one pass;
   - then search, and find the fixture's torrents by name and by a filter;
   - a corrupted copy of the fixture must refuse cleanly, not panic.
   - The per-step V13–V20 tests stay as they are.
4. **No fixed sleeps.** Waits have a deadline of at least 10 s. The test runs on Windows CI too, so file paths and line endings must work there.
5. **Checks:** `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and the lodestar crate's tests.

## Rules
Follow `.claude/skills/steward/SKILL.md`, and message the runner `ready <PR> <full sha>`. The runner merges.
