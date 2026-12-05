# X-torrent-cache-reserve: Torrent cache: a queued file holds its parse reserve no longer than it needs, and shutdown doesn't wait on it

Runner brief, 2026-12-05. Opus, core work: it touches parse-pool accounting and concurrency. It's a follow-up from a review of the sources work (runner records r41). Fill work for 1.0: keep it small.

- **Branch:** `slice/X-torrent-cache-reserve`, from current main.
- **PR title:** `X-torrent-cache-reserve: Torrent cache: a queued file holds its parse reserve no longer than it needs, and shutdown doesn't wait on it`.
- **Owns:**
  - `crates/sources-plugins/src/torrent_cache.rs`, its tests and its fuzz target if the signature changes;
  - `docs/decisions/*-X-torrent-cache-reserve.md`.
  - Correction: `runner/slices.yaml` lists `crates/lodestar/src/torrent_cache.rs`, which is wrong. The code is in `sources-plugins`, and the runner fixes the entry in its next records PR. Don't edit `runner/*.yaml`.
  - Anything in `crates/sources/src/parse.rs` (the `Parses` pool) needs the runner's grant at step 0.
- **Spec:**
  - `docs/decisions/2026-11-02-SRC-2.md` and the SRC-13 decisions (torrent caches);
  - the `Parses` docs in `crates/sources/src/parse.rs`;
  - `runner/standards.md` §5.
- **Communication:** message the runner (`send_message`) for step 0, and send `ready <PR> <full sha>` when it's ready.

## The problem
`TorrentCache::lookup` parses a fetched body inside `spawn_blocking`.
- It first takes room from the node's parse pool with `parses.reserve_for(&LIMITS, body.len())`. That waits up to the pool's `wait` for room. It then stores the `Reserved` in `Verified.held`, so the room stays taken for as long as the `Verified` lives, including while it waits in the queue to the writer.
- Two consequences:
  1. **Room held while queued:** a queued file holds pool room it no longer needs for parsing. The other parsers on the node (the crawler's BEP 9 fetches, uploads and other plugins) can then be refused or delayed while cache results sit in a queue.
  2. **Shutdown waits:** shutdown can wait up to the pool's wait, about 30 s, on a `spawn_blocking` blocked in `reserve_for`, because the task isn't cancellable.

## Step 0
Send the runner:
1. **Confirm both on main,** with where the reserve is held, how long, and which consumer drops it.
2. **The design.**
   - For example: hold the reserve only while it's actually needed (the parse, plus whatever the pool's contract says must stay covered), or release it at hand-off.
   - Make the wait for room cancellable or bounded by the plugin's `Shutdown`, for example by waiting for room on the async side before `spawn_blocking`, or with a short wait and retry.
   - Check the pool's contract first. If `Parses` says a parsed file's memory must stay reserved until it is stored, say how the design keeps memory bounded.
3. **The tests:** each must fail without its change, with no fixed sleeps. Use condition waits with deadlines of at least 10 s, or a paused clock.
4. **The size.** Expect a few hundred lines.

Wait for the runner's go.

## Rules
- **Memory stays bounded:** no change may let more parsed bytes be in memory than the pool accounts for.
- **No CPU load tests 06:00Z–15:00Z.**
- **Process:** follow `.claude/skills/steward/SKILL.md`. Run the Rust checks in CLAUDE.md before you push. The runner merges.
