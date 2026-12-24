# X-recovery-sheet-2 decisions (PR pending)

The recovery-rate run's sheet (`docs/operations/imports/pilots/recovery/`, `2026-12-19-X-import-recovery-sheet.md`), made to fit `main` again. The owner allowed the run on 2026-12-24. The runner made the calls by message (2026-12-24Z). They replace the earlier file where the two differ.

- **A preparation without a network comes first** (`prepare.sh`), ahead of the owner's VPN login. The filter's core has moved on since the 50M store was made, so the first start judges every stored torrent again: about 8 h for 46.8 million, at the pace entry 3 measured. The 24 h would have measured that. The migration and its snapshot happen there too.
- **It runs with the DHT and the scrape off,** on a Docker network with no way out. With the DHT on and nobody to reach, the verify feeder tries the imports in vain: in the trial it lost 2,080 of them in about 100 s, and it doesn't come back to a lost one for 30 days. The feeder's saved place is compared before and after.
- **The copy gets a fresh first-run setup:** its `auth.json` is deleted, the password is random and thrown away, and only the Legal Notice version named in the run entry is accepted. The import driver's password stands in this repository, and the copy goes online. `data50m`'s own file isn't touched.
- **The start counts are read after the preparation,** because the re-judge can hold torrents back.
- **The prepared copy is sealed and never started.** The crawl runs on a copy of it (`crawl-copy.sh`), and `run.sh` starts only one that's the same, unused, with the image that prepared it. So a run that ends before it crawls costs minutes and no second login. testerbox may make one such new start without asking, within 2 h 30 of the login.
- **The disk's floor is twice `data50m` plus 125 GiB,** about 311 GiB. testerbox had 344 GiB free. The migration's snapshot fits in it, because it's gone before the second copy is made.
- **Automatic updates are paused while a part runs,** as in the crawler qualification: one could restart Docker. Every stop starts their timers again.
- **The re-judge gets 24 h.** Lodestar tries a failed batch again and comes back to a skipped one, so neither ends the wait. Both are counted.
- **One look that fails doesn't end a part:** the wait for the re-judge gives up after 10 in a row, the crawl's check at its time limit.
- **The host guard stays on while Docker can't say that Lodestar is down,** and gluetun is stopped then.
- **A write-ahead log is written into the store after a clean stop.** The server can leave one even then, and the checks read the store without it. The trial showed it.
- **`run.sh` checks that it crawls** within 10 minutes of healthy, before the clock starts. It waits for Docker to call the container healthy too, a change the watch would stop on. A crawler that is held, paused or switched off, or a re-judge, ends the run there and not after a day.
- **The store is read `immutable`** while its server is stopped. A plain read-only open by root leaves files beside it that Lodestar's account can't open.
- **Two commits in the run entry:** the image's and the sheet's. The image comes from before the search index's next schema, so no index rebuild gets in the way.
- **Nothing resumes the bench loop.** The backstops only stop the run: 30 h for the preparation, 29 h from the login for the run.
- **No backup needs turning off:** this build makes one only on `lodestar backup`.
- **Tried here** with real containers and no way out, on 60,000 made-up torrents imported by the 50M store's own build: the whole preparation, a wrong notice version, a stop halfway, the crawl's copy, `run.sh` up to its crawl check with a stand-in for gluetun, a second start on a used copy, which it refuses, one more start on a new copy, and a signal halfway.
- **Not tried here:** the image from the repository's Dockerfile (the trial wrapped the same build's binary), the VPN login, the leak test, `systemd-run` and its timers, a crawl that does fetch, and the real size. testerbox runs the preparation first, long before the login. The scripts' tests run by hand: CI doesn't run them.
