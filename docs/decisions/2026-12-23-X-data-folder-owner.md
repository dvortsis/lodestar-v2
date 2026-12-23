# X-data-folder-owner decisions

When the data folder, or a file of Lodestar's in it, belongs to another user and Lodestar can't change that, the start says whose it is, which user Lodestar runs as, and where the guide helps. Who is refused, the exit codes and the hand-over at a `PUID`/`PGID` start are unchanged.

## What the server does
- **One text for every case** (`crates/lodestar/src/data_dir/owner.rs`), the reason on one line. It covers the folder, at a start as an ordinary user or at a hand-over that isn't allowed; a folder of others' files, with how many it holds; a missing folder in someone else's parent, or one behind a closed folder; and Lodestar's own files, by name, in a folder that's fine.
- **One case gets a command** (the runner): the empty folder Docker makes as root when a mapped folder is missing, the commonest mistake. The folder is real and not a link, root's, empty and not mounted read-only; every folder above it is root's too, real, and closed to other writers; and user numbers aren't mapped. The command is `chown -h` on that one path.
  - **In a container it's printed for Docker and for Unraid.** The rule is checked inside the container, where `/data` has only `/` above it. The folders above it on the server don't show from inside.
  - **Unraid's `appdata` is accepted as it is** (the runner). Someone who can write in all of `appdata` could, with exact timing, get another app's private folder handed to Lodestar's user. That needs write access to every app's folder already.
  - **There, `PUID` and `PGID` come first,** since Lodestar then takes the folder over itself. Never group 0, which `PGID` refuses.
- **Everything else gets the reason and the guide.** Whether a command is safe depends on what's in the folder, above it and mounted in it, so section 2.3 checks first.
- **A worker says the same,** of its own folder and files, and is never told that it would take one over.
- **Every command that reads `config.toml` says it,** not only the start.
- **It only says it** (the runner): no owner is changed that wasn't changed before. The look at files and folders comes only after a start has failed.

## Tests
- `tests/privdrop.rs`, the real binary, as root: the one case, for the server, a worker and a hand-over; and no command for a link (the folder, or one above it), a folder that isn't empty, one of another user's, one below a folder others can write in, a missing one, a closed one, a read-only mount and mapped user numbers. The last two use `unshare`, and are left out where the system doesn't allow it.
- **`.github/scripts/test_ci_changes.py`** no longer takes a full link to the guide on GitHub for a Rust file that reads the guide (the runner granted it). Only the link is left out: a file that has one and also reads a page is still caught.
- **Not tested:** a real Unraid server.
