# X-vs-bitmagnet-inputs decisions

- **The comparison starts from the zip of input B's PostgreSQL data** (runner, 2026-12-26). The original folder is gone, and the restored copy has been used by imports. Unpacking touches nothing that exists, and goes straight into the comparison's own folder, so it needs no room of its own.
- **Every file's length and checksum is checked** while it's unpacked. A zip with links, paths that lead out, a name twice, or more than one data folder is refused.
- **bitmagnet is pinned: v0.10.1's image by its digest,** read from its registry on 2026-12-26. Nothing had been pulled on testerbox before.
- **v0.10.1 changes a v0.10.0 database once,** at its first start: it moves a filter into a large object. The import's read-only login takes the functions for that from everyone, so bitmagnet's own login now gets them back, in the comparison's copy only. The first rehearsal didn't show this, because its database had been made by v0.10.1.
- **Both restore containers are stopped for the whole comparison** and stay so. The steps that measure refuse to start beside any other container, except one that the session names: the VPN's.
- **Whether the restore containers can go isn't decided here.** The 50M import reads both inputs, and it moved to 1.0.x without being cancelled (`docs/owner-decisions.md` §2.123).
