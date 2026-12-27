# X-vs-bitmagnet-testerbox decisions

The release candidate's tests run on testerbox, not on lodestar-host (owner, 2026-12-25). This slice gives them sheets of their own, in `docs/operations/v1-testerbox/`. It lands as two pull requests: the comparison, the 10M benchmark and the overview, and the 24-hour run once G-cr-qual has ended.

## The 24-hour run
- **One run for two gates** (runner, 2026-12-25): G-v1-crawler and G-v1-soak-linux.
- **The qualification run's tools judge it,** in a mode of their own, for an entry called `G-v1-crawl-<n>`. The lines and the order of judgement are the same. For a qualification run `verdict.py` gives the same output as before, to the byte. `qual.sh` prints one more line, `ok crawler_running`.
- **The candidate runs as shipped.** No crawler setting is given, and one that comes from outside makes the run no verdict. The qualification set all 13 by hand, so it couldn't show what the program does by itself.
- **What it must show comes from the qualification's own report** on testerbox, read from the running process's switch gauge then and now (runner). The sheet holds no copy that could go stale.
- **The published image, by its digest.** The qualification built its image there; here the image users get is what's tested.
- **The VPN connection stays up** between runs. The leak test may take the tunnel down and make its container again, with the same key, only between runs (runner). If it doesn't come back, nothing crawls: only the owner can log in again.
- **Architecture §17's smoke query** runs on the library the crawl left, without a network (`smoke_query.py`). No hit proves nothing, so it isn't a pass.

### Tried before testerbox sees it
- **The dry run, with real Docker,** on 4 cores and 15 GB: a qualification passes in full. A candidate whose defaults aren't the qualified settings is refused.
- Stand-ins there: the free-disk reading and the collector's own disk limits, `systemctl`, the clock's state, the route and the service that answers with the caller's address.

## The comparison with bitmagnet
- **The method is the one fixed on 2026-12-21** (`2026-12-21-X-aud-bitmagnet-runsheet.md`): the same data, the same 3,500 queries, four turns, the same rules for reading them. On the real kind of data the client makes the same query list as before.
- **What changed for testerbox:**
  - It's a physical machine, so the steps for the Unraid server and its cache are gone.
  - The commands are one script with steps, and the client is a file with tests. The old sheet held both as text that nothing ran.
  - Everything has names of its own (`cmp-…`), because `bitmagnet-restore` is testerbox's standing copy and stays.
  - The three tables are compared before and after by a hash over every row, inside PostgreSQL. The old sheet built a separate checker, which read a sample.
- **The original can't be written to.** It is copied by its real path into a new folder. An original that overlaps the working folder (also through a bind mount), or holds a link (as a database with a second tablespace does), is refused. A listing of its files, owners, sizes and times, taken before anything is made, is compared after the copy, after the last search and before the clean-up.
- **bitmagnet's side is done before the candidate exists.** So the candidate's day holds only what needs the candidate.
- **The disk floor is counted, not taken from the old rule** ("twice the data plus 150 GiB", made for another machine): each step's own peak, and 25 GiB always free (runner). The 93 GiB copy kept there can stay.
- **The paired crawl isn't part of it.** It comes after the release and gates nothing (runner).

## Search quality on real torrents
- **Reported, never a gate** (runner, 2026-12-25). There was no judged set, and one made by hand would hold someone's taste.
- **A rule instead:** 200 torrents in a fixed random order, each asked for by a query made from its name: its first four words of at least three characters, and its first year. How often it comes first, in the first 5 and in the first 10, for both systems.
- **Only torrents Lodestar shows by default,** because one that its filter hides can't be found by design. The number passed over is reported.

## The 10M benchmark
- **One full run on `main` first.** None has ever finished, so its length and its result are unknown today.
- **Its library's checksum is then committed,** so the candidate's run needn't build it again.

## Tried before testerbox sees it
- **The whole comparison,** on 4 cores and 15 GB, with bitmagnet 0.10.1 built from its source, PostgreSQL 16 and two Lodestar images, on 60,000 made-up torrents: every step, a second image after `clean-lodestar`, `clean-all`, and the sheet's own command blocks with both emergency stops. After the review every step ran again, with the original named by a link: it was the same before and after.
- **Stand-ins there:** the memory figures were translated from the older cgroup v1, and `systemd-run` and `systemctl` were scripts.
- **Its speeds say nothing about the real size.**

## The watch, after X-cr-qual-watch-start's review
- **A clock set back during a run hides nothing that happens after it.** Each look at Docker's events reaches back over the time gone by on the monotonic clock too. Before, the rest of that 10 s interval was skipped, so a signal or a short health failure of the VPN container could go unseen. What X-cr-qual-watch-start names as its limit stays: an event dated before the watch's start isn't counted.

## The question about a VPN (X-setup-vpn-first)
- **The run answers it and then checks that Lodestar crawls,** by its own word, within 30 s. A 404 is accepted from a version that doesn't ask, so the answer alone proves nothing. Without the check, a crawler that waits would be noticed after 25 hours.
- **The comparison answers it too, and checks nothing:** its containers have no network, and nothing crawls there.
