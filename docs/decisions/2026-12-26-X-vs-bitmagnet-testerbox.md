# X-vs-bitmagnet-testerbox decisions

The release candidate's tests run on testerbox, not on lodestar-host (owner, 2026-12-25). This slice gives them sheets of their own, in `docs/operations/v1-testerbox/`. It lands as two pull requests: the 24-hour run first, then the comparison with bitmagnet, the 10M benchmark and the search-quality run.

## The 24-hour run
- **One run for two gates** (runner, 2026-12-25): G-v1-crawler and G-v1-soak-linux.
- **The qualification run's tools judge it,** in a mode of their own, for an entry called `G-v1-crawl-<n>`. The lines and the order of judgement are the same. For a qualification run the tools give the same output as before, to the byte.
- **The candidate runs as shipped.** No crawler setting is given, and one that comes from outside makes the run no verdict. The qualification set all 13 by hand, so it couldn't show what the program does by itself.
- **What it must show comes from the qualification's own report** on testerbox, read from the running process's switch gauge then and now (runner). The sheet holds no copy that could go stale.
- **The published image, by its digest.** The qualification built its image there; here the image users get is what's tested.
- **The VPN connection stays up** between runs. The leak test may take the tunnel down and make its container again, with the same key, only between runs (runner). If it doesn't come back, nothing crawls: only the owner can log in again.
- **Architecture §17's smoke query** runs on the library the crawl left, without a network (`smoke_query.py`). No hit proves nothing, so it isn't a pass.

## Tried before testerbox sees it
- **The dry run, with real Docker,** on 4 cores and 15 GB: a qualification passes in full. A candidate whose defaults aren't the qualified settings is refused.
- Stand-ins there: the free-disk reading and the collector's own disk limits, `systemctl`, the clock's state, the route and the service that answers with the caller's address.
