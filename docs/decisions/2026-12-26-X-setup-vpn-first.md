# X-setup-vpn-first decisions

- **First setup asks "Do you use a VPN?", and crawling starts only after the answer** (owner, 2026-12-26; refines §10.10.10 and `docs/owner-decisions.md` §2.38's `LEGAL-2`). The question comes right after the password, before the wizard. "No, start now" is one click. "Yes" lists the network interfaces found, VPNs first, or in a container points to a VPN container. "Not yet" leaves crawling off.
- **Until the answer, nothing goes to the BitTorrent network:** no DHT node, peer or tracker. The existing setup hold (`crates/pipeline/src/setup_hold.rs`, unchanged) now waits for the answer instead of the password. The check for a newer version isn't part of the crawl and stays as it is.
- **`auth.json` holds the answer,** in `first_crawl`, saved in the same write as the password. So a crash between the two can't lose the question. A file without the field was never asked: every existing install, restore and rollback crawls as before. So does a new password in a folder whose DHT has run (`dht-state.bin`).
- **v0.5.1, v0.6.0 and v0.6.1 read a file that has the field.** The released binaries were each started on one: sign-in works, and the field stays in the file. They crawl without asking, as they always did.
- **A chosen interface is saved before the answer, and applies at a restart.** Until then nothing crawls, because this run would use the usual route. Lodestar restarts itself; where it can't, the page says how. An interface that isn't there after the restart keeps crawling stopped, by the guard that was there already, and the wizard and Insights say why.
- **It's asked again at each sign-in, not on each page.** "Not yet" and closing the browser end in the same state. Meanwhile the status pill says "Waiting for you", and Search, Discover and Insights say that crawling hasn't started, with the way to the question.
- **Setups by the API need one more call,** `POST /api/v1/crawler/start` with `{"vpn": false}` (`docs/operations.md` §3). It has the same right as `/crawler/pause`: a signed-in session. The smokes and the sheets' tools send it, and accept a 404 from a version without it.
- **With the DHT off the question is still asked,** because peers and trackers see the address too (runner).
- **The crawl's rate can't move:** nothing under `crates/dht`, `crates/peer-wire`, `crates/pipeline` or `crates/tracker-scrape` changes, and once the answer is stored the hold is released in the same way as before. So `G-cr-qual`'s run on 20211f27 stays valid.
- **The page headings on /welcome take focus without a ring,** as on the other pages.
- **For the 1.0 release notes:** "A new Lodestar asks whether you use a VPN before it starts crawling. Existing installs keep crawling. If you set Lodestar up with a script, send `POST /api/v1/crawler/start` with `{"vpn": false}` after `POST /api/v1/setup`."

## Sizes
Each limit is the measured size + 12 B. The first load is 80,779 B of its 80,780 B, unchanged as a limit.

| Entry | Limit before | Measured | Limit now | Why |
|---|---|---|---|---|
| Welcome route | 12,672 B | 13,230 B | 13,242 B | asks the server first, and says above each step why nothing crawls |
| First-crawl question (new) | none | 9,904 B | 9,916 B | its own chunk is 4,415 B; the rest is shared with other pages |
| Wizard steps | 65,000 B | 65,112 B | 65,124 B | the Network step says that its check waits |
| Insights overview | 52,080 B | 52,463 B | 52,475 B | "Crawling hasn't started", and "Not started" instead of "Paused" |
| Discover route | 37,540 B | 37,632 B | 37,644 B | the empty page's words |
| Search home | 3,020 B | 3,107 B | 3,119 B | the health line's words |
| Restart banner | 5,380 B | 5,459 B | 5,471 B | its shared code moved between chunks; the banner is unchanged |
