# X-worker-prepare-panic decisions

The runner approved the slice by message (2026-12-25Z).

- **A fault while one torrent is prepared or judged costs that torrent only.** The stage catches the panic and goes on with the next, on a worker and in the main node's own prepare stage, which is the same code.
- **The torrent is an ordinary loss** (`Invalid`), counted as unusable metainfo is. `pipeline.prepare_crashed` (a warning) names it, so the fault can be found; `app.crash` says where in the code, as for any panic.
- **It ends, however often the same torrent is found:**
  - the loss ends the lease, and nothing tries the key again by itself;
  - found again while the fetch pool remembers it (its last 50,000 fetched keys), it's a loss without a fetch;
  - after that, or on another worker, it's one fetch and one loss each time.
- **It isn't handed to the main node,** as a torrent too large for a worker is: the main node would run the same code.
- **It isn't remembered as refused either.** A later version may read it.
- **Nothing half done is used again.** The next torrent gets a new preparer, and the thread's word plans and buffers in the filter start over (`lodestar_filter::memory::start_over`). What the torrent held of the stage's room is freed as the panic unwinds.
- **A panic outside one torrent's preparing** ends the stage and stops the worker, so its service manager starts it again (WK-10d). That's unchanged.
- **A worker whose stderr nobody reads ends with its own exit status** (runner, 2026-12-26Z). Every line a worker prints goes through `cli::util::say`, which doesn't mind a reader that has gone, where `eprintln!` panics.
