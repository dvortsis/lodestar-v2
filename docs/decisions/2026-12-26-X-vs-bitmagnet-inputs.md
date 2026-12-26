# X-vs-bitmagnet-inputs decisions

- **The comparison starts from the zip of input B's PostgreSQL data** (runner, 2026-12-26). The original folder is gone, and the restored copy has been used by imports. Unpacking touches nothing that exists, and goes straight into the comparison's own folder, so it needs no room of its own.
- **Every file's length and checksum is checked** while it's unpacked. A zip with links, paths that lead out, a name twice, or more than one data folder is refused.
- **bitmagnet is pinned: v0.10.1's image by its digest,** read from its registry on 2026-12-26. Nothing had been pulled on testerbox before.
- **v0.10.1 changes a v0.10.0 database once,** at its first start: it moves a filter into a large object. The import's read-only login takes the functions for that from everyone, so bitmagnet's own login now gets them back, in the comparison's copy only. The first rehearsal didn't show this, because its database had been made by v0.10.1.
- **Both restore containers are stopped for the whole comparison** and stay so. The steps that measure refuse to start beside any other container, except one that the session names: the VPN's.
- **They're kept until the 50M import is done or dropped** (runner, 2026-12-26), because it reads both inputs.
- **Data from a server that wasn't shut down is a stop,** and so are other counts than 12,403,806 torrents and 28,617,823 files. The steps run as one chain, so a sheet that says "look first" isn't enough.
- **After `VACUUM FULL` comes a plain `VACUUM`.** `FULL` leaves no page marked as visible to all, so PostgreSQL couldn't answer from an index alone, and bitmagnet would have been measured slower than it is.
