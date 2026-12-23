# X-data-folder-owner decisions

When the data folder, or the database in it, belongs to another user and Lodestar can't change that, the start says whose it is, which user it needs, and what to run on Docker, Unraid or Linux. Who is refused, the exit codes and the hand-over at a `PUID`/`PGID` start are unchanged.

## What the server does
- **One text for every case** (`crates/lodestar/src/data_dir/owner.rs`): the reason on the first line, then the fix, then a link to the guide. It covers:
  - the folder, at a start as an ordinary user (`docker run --user`, or natively);
  - the folder, at a `PUID`/`PGID` start that isn't allowed to hand it over (no CHOWN capability, some network shares);
  - a missing folder in a parent that belongs to another user;
  - `lodestar.db`, `lodestar.db-wal` or `lodestar.db-shm` in a folder that's fine, as after a copy or a restore by root.
- **In a container it prints the Docker and the Unraid command, labelled** (the runner). It doesn't guess which one applies: the folder's path on the server isn't visible from inside. Natively it prints one command with the folder's own path.
- **With `--user` the first advice is `PUID` and `PGID` instead,** since Lodestar then takes the folder over itself.
- **`chown -R` always comes with its folder and "not on appdata or a whole share".** For the database it's a plain `chown` of the files concerned.
- **A folder that holds other files and nothing of Lodestar's gets no command** (the runner), only how many files and folders are in it: a command there could give away a whole share. The advice is an empty folder.
- **It only says it** (the runner): no owner is changed that wasn't changed before, the database's included.
- **When it looks:** the folder's owner is read where it already was. The rest is read only after a start has failed for lack of permission, and only at the folder and those three files.

## Tests
- `data_dir/owner.rs`: each text, for a container and natively.
- `tests/privdrop.rs`, the real binary, as root: a folder of another user's (open, closed, root's, missing), one with others' files, a hand-over that isn't allowed, and root's database in a folder that's right. No owner changes in any of them.
- **Not tested:** a real Unraid server.
