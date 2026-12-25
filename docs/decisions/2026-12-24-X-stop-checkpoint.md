# X-stop-checkpoint decisions (#1717)

- **A clean stop ends with one more checkpoint,** right after the stop event (`crates/lodestar/src/services.rs`, `empty_the_log`). The writer's checkpoint comes before the stop's last writes: the hot columns' stamp, the Insights and percolator records, and the stop event. Those stayed in the write-ahead log.
- **SQLite's own checkpoint at the last close isn't enough.** Trials on 60,000 made-up torrents (2026-12-24Z) left a log of about 48 KiB in two ways:
  - **A plain stop, 3 times of 160.** The server's connections close together as it exits. Of two that close at the same moment, each can see the other's lock, so neither counts as the last. SQLite does the same without Lodestar.
  - **A stop during a re-judge, 8 times of 8,** and 10 of 16 in the review's own trial. It's probably the same collision: in 8 leftovers the review checked, no store file was open when the process ended, and in two traced ones the last two connections closed within about 1 ms. One earlier trace suggested a connection that was still open.

  With this change the log was empty or gone after all 212 stops, 12 of them during a re-judge.
- **Nothing was lost before,** because the next open reads the log. But something that takes `lodestar.db` alone, or reads it as immutable, missed the last writes.
- **Every stop of the server takes this path:** Docker, the terminal, a restart from the web page and the Windows service all end in `Services::run`. An import from the command line runs without the server, in a process of its own, and isn't changed.
- **It waits 1 second at most for other connections,** not the store's 5 s busy timeout: a stop has 30 s in all, and a Windows sign-out a few.
- **While another connection is checkpointing, SQLite says busy at once.** The log then stays, with the warning below.
- **A checkpoint that fails or is blocked is logged** (`pipeline.checkpoint_failed`, with `busy` for a blocked one), **and the stop stays clean.** The stop event is saved by then.
- **A stop with a failed save makes no last checkpoint.** It writes no stop event either, and the next start repairs.
- **A write can still follow the last checkpoint:** the start's `resume_requeues` runs in a blocking task that a stop cancels and doesn't wait for. It was so before, and does no harm: the write is in the log, and the next open reads it.
- **The log file can still be there after a stop, empty.** Copying a data folder by hand still means the whole folder, as the guide says.
