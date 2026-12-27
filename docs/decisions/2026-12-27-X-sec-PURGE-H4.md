# X-sec-PURGE-H4 decisions

Fix for the important finding PURGE-H4 (store file). Its detail is held (`docs/security/v1/README.md` §5). This file says what the code does now.

- **The record that ties a hybrid torrent's two hashes together lasts as long as the store uses it** (owner, 2026-12-27): while either hash is stored (a torrent, an unverified item, an import candidate), held, recorded to be held again when another hold ends, or named by a blocklist, one that's off or a version held back included.
- **It goes with the last use, in the same transaction:** a source's or worker's purge, an import job's removal, a deleted torrent, an unverified item that ages out or makes room, a hold that expires or is released.
- **The child-safety core only gets stricter:** the end of one of its holds, or of a floor-marked list's, takes no record along. A later look for another reason, like the pass below, still drops one nothing uses by then.
- **A blocklist's new version takes none along either** (runner): an entry can come back. Removing a blocklist has the next start look, also when a pass is running just then.
- **An existing store is gone over once,** after its first start with this version, beside everything else and without holding up the start. It reads every hash the store stores, holds or lists. If it's interrupted, or can't get the store to itself for its last step, it starts over next time, and nothing is dropped before everything is read. The rest then goes at once, after a second look at what was written meanwhile, so no pair is ever half there. A restored store is gone over again.
- **A hold that ends frees both hashes for intake,** also when their record goes with it.
- **When in doubt a record stays:** if a hold, a list or the records' key can't be read, nothing is dropped.
- **Snapshots follow the live store,** as they do for deleted torrents: a snapshot's record goes with the live store's, unless the snapshot itself holds, lists or stores one of the hashes. One the live store has no record of goes with the deleted torrent, unless the live store holds or lists one of its hashes. The deletion journal carries it as a keyed value. No schema change: such an entry names no torrent.
- **A snapshot from before a restore keeps what the journal doesn't name by hash** (runner), until it goes at 90 days: it can store torrents the live store never had. A restored store records when it was restored (`pairs.restored`), and the first pass over an existing store records its own time. A rollback's copy is checked against every torrent it stores instead.
- **Checking a snapshot has a time limit** in the hourly pass, shared with the source purges: a check that runs out goes on in the next pass, one snapshot at a time, the one checked longest ago first. The deletion journal lets go of what every snapshot has followed by then.
- **A snapshot's own deletion journal follows the live store's** (runner): an entry goes once the live store has let go of it, which it does when every snapshot has lost what the entry names. A restored copy keeps its entries, with the live store's.
- **One log line says how the pass over an existing store ended:** `pipeline.pair_records_checked`, with `done`, `stopped` or `unreadable`.
- **A pair is known** once the torrent's info dict is fetched and verified here.
- **Size budget** (runner's grant): the on-demand chunk "Settings logging event names, pipeline" goes from 4,560 to 4,690 B for the new log line's name and help, en and zh.
