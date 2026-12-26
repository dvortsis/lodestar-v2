# X-pause-trackers decisions

- **While the crawler is paused, nothing is scraped.** The scrape scheduler takes its pause from `Control`, like the fetch pool and the DHT, so every reason counts: the setting, the wait for setup and the VPN interface. No round starts, and a tracker's task looks before each request, also between two requests of one round. What's already sent is still answered.
- **The setup hold is the same pause.** The scheduler starts paused as the pool does, and `Control` lifts it, so a pause chosen while waiting for setup holds from the first moment.
- **Interest during a pause isn't kept** (runner). A search or an opened torrent asks nothing then, and nothing is made up for at the resume. Torrents seen again, new ones and due ones keep their lanes, and the first round comes one normal interval after the resume.
- **A torrent the pause left partly asked isn't written.** If a tracker or the DHT went unasked because of the pause, the torrent goes back to its lane and its stored numbers stay. Otherwise one that only the unasked tracker or the DHT knows would read as dead. What every tracker and the DHT were asked about is written as ever.
- **Not paused, nothing changes:** the same torrents in the same order at the same pace (`a_running_crawler_scrapes_every_round_in_order_and_paced`, which also passes on `main` before this change).
- **Only the trackers change** (runner). The torrent cache, Prowlarr, lookups of titles, list downloads, updates and notifications have their own switches. Workers have their own pause, and the guide says so (section 5.3).
