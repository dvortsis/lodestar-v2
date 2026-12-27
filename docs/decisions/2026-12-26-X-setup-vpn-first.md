# X-setup-vpn-first decisions

- **First setup asks "Do you use a VPN?", and crawling starts only after the answer** (owner, 2026-12-26; refines §10.10.10 and `docs/owner-decisions.md` §2.38's `LEGAL-2`). The question comes right after the password, before the wizard. "No, start now" is one click. "Yes" lists the network interfaces found, VPNs first, or in a container points to a VPN container. "Not yet" leaves crawling off.
- **Until the answer, this Lodestar sends nothing to the BitTorrent network:** no DHT node, peer or tracker. Workers on other computers have their own connection and aren't held. The existing setup hold (`crates/pipeline/src/setup_hold.rs`, unchanged) now waits for the answer instead of the password. The check for a newer version isn't part of the crawl and stays as it is.
- **`auth.json` holds the answer,** in `first_crawl`, saved in the same write as the password. So a crash between the two can't lose the question. A file without the field was never asked: every existing install, restore and rollback crawls as before. So does a new password in a folder whose DHT has run (`dht-state.bin`). The one exception: an install that has always run with the DHT off has no such file. After its `auth.json` is removed to reset the password, it's asked, and asks no tracker until the answer. A library alone is no proof of a crawl, because an import can come before the first setup.
- **v0.5.1, v0.6.0 and v0.6.1 read a file that has the field.** The released binaries were each started on one: sign-in works. The field stays in the file only until such a version next saves it. They crawl without asking, as they always did.
- **A chosen interface is saved before the answer, and applies at a restart.** Until then nothing crawls, because this run would use the usual route. Lodestar restarts itself; where it can't, the page says how. An interface that isn't there after the restart keeps crawling stopped, by the guard that was there already, and the wizard and Insights say why.
- **Settings saves are synced to the disk before they're answered,** so a power cut can't keep the answer and lose the interface. That's one more sync per save by a person.
- **An interface sent after somebody else's answer gets a `409`,** and the page says that the choice wasn't saved. Answers take turns, and one whose client goes away still runs to its end. When the reply is lost, the page asks the server what holds, and goes on if the answer was saved. If that fails too, it says that it isn't known.
- **What the list offers:** interfaces that can be used now, by names the setting accepts. `ppp` devices, and on Windows anything without a VPN program's name, stand under "Show other connections", because they can be the home's own broadband.
- **A backup copies `auth.json` before the store,** so a backup made during setup never holds the answer without its interface.
- **It's asked again at each sign-in, not on each page.** "Not yet" and closing the browser end in the same state. Meanwhile the status pill says "Waiting for you", and Search, Discover and Insights say that crawling hasn't started, with the way to the question.
- **Setups by the API need one more call,** `POST /api/v1/crawler/start` with `{"vpn": false}` (`docs/operations.md` §3). It has the same right as `/crawler/pause`: a signed-in session. The smokes, the sheets' tools and the cloud fleet's `start-block.sh` send it, and accept a 404 from a version without it.
- **With the DHT off the question is still asked,** because peers and trackers see the address too (runner).
- **The crawl's rate can't move:** nothing under `crates/dht`, `crates/peer-wire`, `crates/pipeline` or `crates/tracker-scrape` changes, and once the answer is stored the hold is released in the same way as before. So `G-cr-qual`'s run on 20211f27 stays valid.
- **The page headings on /welcome take focus without a ring,** as on the other pages.
- **For the 1.0 release notes:** "A new Lodestar asks whether you use a VPN before it starts crawling. Existing installs keep crawling. If you set Lodestar up with a script, send `POST /api/v1/crawler/start` with `{"vpn": false}` after `POST /api/v1/setup`."

## Sizes
Each limit is the measured size + 100 B (runner, 2026-12-27). The first load is 80,770 B of its 80,780 B, unchanged as a limit.

| Entry | Limit before | Measured | Limit now | Why |
|---|---|---|---|---|
| Welcome route | 12,672 B | 13,255 B | 13,355 B | asks the server first, and says above each step why nothing crawls |
| First-crawl question (new) | none | 10,799 B | 10,899 B | its own chunk is 5,218 B; the rest is shared with other pages |
| Wizard steps | 65,000 B | 65,151 B | 65,251 B | the Network step says that its check waits |
| Insights overview | 52,238 B | 52,639 B | 52,739 B | "Crawling hasn't started", and "Not started" instead of "Paused" |
| Discover route | 37,540 B | 37,701 B | 37,801 B | the empty page's words |
| Search home | 3,020 B | 3,197 B | 3,297 B | the health line's words |
| Restart banner | 5,380 B | 5,459 B | 5,559 B | its shared code moved between chunks; the banner is unchanged |
