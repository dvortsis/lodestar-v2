# X-filter03-leftovers-3 decisions (PR pending)

Part 3 of a held follow-up (child-safety core). Its detail is held until a release ships it (`docs/security/v1/README.md` §5), so this file says only what the code now does. Owns: `crates/lodestar/src/watch.rs`, `crates/lodestar/src/watch_index.rs`, the watch's spawn line in `crates/lodestar/src/services.rs`, `Store::held_any` and its test in `crates/store/src/` (runner, 2026-12-04), and this file.

## The watch folder (UP-1)
- **Lodestar removes its own copies of a torrent it doesn't keep.** A file the floor or a list refuses, or the filter holds, is deleted when it's taken, not moved to `failed/`. So is one whose torrent a hold already covers (`Store::held_any`).
- **Each file moved to `added/` is recorded in an index in the data directory** (`watch-index`): the torrent's info hash, the file's name in `added/`, its size, inode (Unix) and modification time. Nothing else. It's readable by Lodestar's user only (0600) and written whole to a temporary file that replaces the last one. An index for another folder, or one that doesn't read, starts afresh. It holds at most 100,000 entries; past that, a file accepted from the folder is deleted instead of moved to `added/`, as in delete mode.
- **A copy in `added/` whose torrent a hold covers is deleted:**
  - all of the index is checked once the watch starts;
  - on a poll after the store's removal log moved, up to 4,096 entries are checked (`CHANGED_SLICE`), in turn;
  - on every other poll, up to 256 (`CHECK_SLICE`), in turn.
- **Only the file recorded is deleted,** through `added/`'s own handle, never following a link: a regular file, its only link, of the size, inode and time recorded. Anything else in its place is left alone and its entry dropped. An entry whose file is gone is dropped too. A delete that fails keeps its entry for a later poll.
- **A file in `added/` not in the index yet** (moved there by an earlier build) is read once, as intake reads a file (never following a link, one link to it, within `local_torrent::MAX_BYTES`, parsed by `local_torrent::read`), and recorded; up to 32 a poll. One that doesn't read is left where it is.
- **Files an earlier build kept in `failed/` as refused or held** (`<stem>.refused.torrent`, `<stem>.held.torrent`, numbered or not) are deleted when the watch starts, under the same checks, unread.
- **`watch.removed`** counts what a poll deleted and what it couldn't yet. Counts only: no hash and no file name.

## The store (§20.5)
- **`Store::held_any(hashes)`** says per hash whether a hold the start-up sweep covers holds it: the floor's hashes, the floor-marked lists, tombstones and quarantine, or a hash paired with one of them. It reuses the sweep's own query and list reader, so the two cover the same holds.
