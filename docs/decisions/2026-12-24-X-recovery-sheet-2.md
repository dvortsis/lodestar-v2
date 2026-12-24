# X-recovery-sheet-2 decisions (PR pending)

The recovery-rate run's sheet (`docs/operations/imports/pilots/recovery/`, `2026-12-19-X-import-recovery-sheet.md`), made to fit `main` again. The owner allowed the run on 2026-12-24. The runner made the calls by message (2026-12-24Z). They replace the earlier file where the two differ.

- **A preparation without a network comes first** (`prepare.sh`), ahead of the owner's VPN login. The filter's core has moved on since the 50M store was made, so the first start judges every stored torrent again: about 8 h for 46.8 million, at the pace entry 3 measured. The 24 h would have measured that. The migration and its snapshot happen there too.
- **It runs with the DHT and the scrape off,** on a Docker network with no way out. With the DHT on and nobody to reach, the verify feeder tries the imports in vain: in the trial it lost 2,080 of them in about 100 s, and it doesn't come back to a lost one for 30 days. The feeder's saved place is compared before and after.
- **The copy gets a fresh first-run setup:** its `auth.json` is deleted, the password is random and thrown away, and only the Legal Notice version named in the run entry is accepted. The import driver's password stands in this repository, and the copy goes online. `data50m`'s own file isn't touched.
- **The start counts are read after the preparation,** because the re-judge can hold torrents back.
- **The prepared copy is sealed** and may wait for the owner. `run.sh` starts only that copy, unchanged, with the image that prepared it.
- **`run.sh` checks that it crawls** within 10 minutes of healthy, before the clock starts. A crawler that is held, paused or switched off, or a re-judge, ends the run there and not after a day.
- **The store is read `immutable`** while its server is stopped. A plain read-only open by root leaves files beside it that Lodestar's account can't open.
- **Two commits in the run entry:** the image's and the sheet's. The image comes from before the search index's next schema, so no index rebuild gets in the way.
- **Nothing resumes the bench loop.** The backstops only stop the run: 26 h for the preparation, 27 h from the login for the run.
- **No backup needs turning off:** this build makes one only on `lodestar backup`.
- **Tried here** with real containers and no way out, on 60,000 made-up torrents imported by the 50M store's own build: the whole preparation, a wrong notice version, a stop halfway, `run.sh` up to its crawl check with a stand-in for gluetun, and a second start on a used copy, which it refuses.
- **Not tried here:** the image from the repository's Dockerfile (the trial wrapped the same build's binary), the VPN login, the leak test, `systemd-run` and its timers, a crawl that does fetch, and the real size. testerbox runs the preparation first, long before the login.
