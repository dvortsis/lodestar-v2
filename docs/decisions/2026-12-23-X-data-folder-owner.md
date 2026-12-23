# X-data-folder-owner decisions

When the data folder, or a file of Lodestar's in it, belongs to another user and Lodestar can't change that, the start says whose it is, which user it needs, and what to run on Docker, Unraid or Linux. Who is refused, the exit codes and the hand-over at a `PUID`/`PGID` start are unchanged.

## What the server does
- **One text for every case** (`crates/lodestar/src/data_dir/owner.rs`): the reason on the first line, then the fix, then a link to the guide. It covers:
  - the folder, at a start as an ordinary user (`docker run --user`, or natively);
  - the folder, at a `PUID`/`PGID` start that isn't allowed to hand it over (no CHOWN capability, some network shares). If the server doesn't allow the change either, it says to use a folder on a local disk;
  - a missing folder in a parent that belongs to another user;
  - Lodestar's own files in a folder that's fine, as after a copy or a restore by root.
- **In a container it prints the Docker and the Unraid command, labelled** (the runner). It doesn't guess which one applies: the folder's path on the server isn't visible from inside. Natively it prints one command with the folder's full path, links resolved, since `chown -R` stops at a link.
- **With `--user` the first advice is `PUID` and `PGID` instead,** since Lodestar then takes the folder over itself. It never advises group 0, which `PGID` refuses.
- **A worker says the same of its own files:** a folder it can't make, and `secrets.key`.
- **A worker's folder is named as the worker's:** its own Unraid path, and no advice that it would be taken over, because a worker takes none.
- **`chown -R` always comes with its folder and "not on appdata or a whole share".**
- **A folder that holds other files and nothing of Lodestar's gets no command** (the runner), only how many files and folders are in it: a command there could give away a whole share. The advice is an empty folder.
- **A command only where Lodestar is sure it's safe** (the runner). Otherwise the text gives the reason and the guide, whose steps check the folder first. There's no command when:
  - the folder is closed to Lodestar, so what it holds can't be read. The text says how to list it;
  - a file in it has a second name (a hard link), since a new owner would apply there too;
  - Lodestar's user can write in the folder or one inside it, so its contents can change before the command runs;
  - it holds more than 20,000 entries or is deeper than 32 folders, which is as far as a failed start looks;
  - a folder above it is closed, so whether it exists can't be told. The text names that folder.
- **For files, `chown -h` of the ones concerned** (the runner): `lodestar.db`, its `-wal` and `-shm`, `seal.key`, `secrets.key`, `auth.json` and `config.toml`. The runner named the database's three. The others are there because a restore by root leaves them all closed, and fixing only the database led to the next refusal. When folders in it are someone else's too, it says so and points to the guide.
  - **Only ordinary files are named.** A link where one of them should be is never in a command, and `-h` changes a link itself if one appears later: what it leads to may be anything.
  - **`config.toml` and `auth.json` alone are enough,** as after a restore by root.
- **For a missing folder, `mkdir -p` and a plain `chown`,** without `-R`.
- **The whole filesystem as the data folder gets no command,** only the advice to use a folder of its own.
- **Where user numbers are mapped** (rootless Docker, `userns-remap`, an LXC container: `/proc/self/uid_map` isn't the identity), it gives no command and says why. A number read in the container is another one on the server.
- **A read-only mount isn't blamed on the owner.** When both are wrong, the text says to mount it writable first, and gives no command. Root without its rights (`cap_drop: ALL`) isn't told to give the files to root.
- **It only says it** (the runner): no owner is changed that wasn't changed before.
- **When it looks:** the folder's owner is read where it already was. The rest is read only after a start has failed: the folder, those files, the folders Lodestar makes in it, and the walk above, which reads names and owners and opens no file.
- **Every command that reads `config.toml` says it,** not only the start.

## Tests
- `data_dir/owner.rs`: each text, for a container and natively, for the server and a worker.
- `tests/privdrop.rs`, the real binary, as root: a folder of another user's (open, closed, root's, missing), one with others' files, a worker's folder, a hand-over that isn't allowed, root's files in a folder that's right (each one alone, and links), a worker's key and missing folder, root without its rights, hard and soft links, a pipe as `config.toml`, a read-only mount, mapped user numbers, and other commands than the start. The mount and the mapped numbers use `unshare`, and are left out where the system doesn't allow it. No owner changes in any of them.
- **`.github/scripts/test_ci_changes.py`** no longer takes a full link to the guide on GitHub for a Rust file that reads the guide (the runner granted it). Only the link is left out: a file that has one and also reads a page is still caught.
- **Not tested:** a real Unraid server.
