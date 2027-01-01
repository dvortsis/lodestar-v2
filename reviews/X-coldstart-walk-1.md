# The first cold walk (X-coldstart-walk-1), 2027-01-01

**Passed.** A session that knew nothing installed the nightly from the guide alone, went through the first run, searched and copied a magnet link, in about 20 minutes. The script ended with `ok walk`: both leak tests passed, and testerbox is as it was. Image: the nightly of `df7cafa78a`, Legal Notice 7.

## What the runner decided, by the report's numbers

| Point | Decision |
|---|---|
| 1 | A gap in the guide: section 3.3 gets steps for Docker Compose with a gluetun that already runs. M8-DOC-3b-5 |
| 2 | Comes from the walk: its stand-in for the VPN container shares a network, so it shows "host". The brief of the second walk says so. Nothing for the guide |
| 3 | Lodestar did the right thing: inside a VPN container's network, a loopback address can't be reached from outside. The real port is published on this machine only, so the page wasn't open to others. The guide says not to set it there. M8-DOC-3b-5 |
| 4, 5, 7 to 9 | Small wordings. The full notice does scroll in its own box once opened (checked in the code). M8-DOC-3b-5 |
| 6 | As built: whoever answers later lands on **Search**, without the wizard. **Search** has a line that crawling hasn't started, and **Waiting for you** opens the question. The guide gets both. M8-DOC-3b-5 |
| 10 | Harmless with Compose. The guide says so. M8-DOC-3b-5 |

No fault in Lodestar was found. The project's instructions for developers and testerbox's notes reached the session. It says that it used none of them.

## The fresh session's report

**Magnet link copied: yes.** I searched, opened the first result's detail drawer and selected its **Copy magnet** button. The app showed "Magnet copied", and the clipboard then held a magnet link. I didn't open the link and downloaded nothing.

Setup: Docker Compose, image tag `nightly`, running through the existing `gluetun` container (section 3.3, route A). The app reported version 1.0.0-nightly. It took about 20 minutes. Times are UTC.

### Pages of the guide I opened
- `docs/user/README.md` (the start page)
- `docs/user/01-before-you-start.md`
- `docs/user/02-install-lodestar-on-unraid-and-docker.md` (2.4 and 2.5 in full, 2.3 partly)
- `docs/user/03-keep-lodestar-safe.md` (3.1, 3.2, 3.3 route A in full)
- `docs/user/05-use-lodestar.md` (5.1 and 5.2)

I also downloaded `docker-compose.yml` from `main`, because section 2.4 step 2 says to. I opened no other repository file and none of the links inside the app.

### Where I was stuck, had to guess, or saw something different

1. **Chapter 3, section 3.3, route A: no steps for Docker Compose with a gluetun container that already runs.** "Run Lodestar through gluetun" is written for the Unraid template (`--network=container:gluetun` in **Extra Parameters**). "Run Lodestar through gluetun with Docker Compose" creates a new gluetun container, and I wasn't allowed to change the existing one. **My guess:** I wrote a Compose file with only the `lodestar` service from the guide's gluetun example. It uses `network_mode: "container:gluetun"` instead of `"service:gluetun"`, keeps `LODESTAR_EXIT_ON_NETWORK_LOSS: "true"`, has no `ports:` and no `depends_on`, and uses the `nightly` image.

2. **Section 3.3, route A, steps 2 and 3 ("Add Lodestar's post-rules to gluetun", "publish port 8090"): I couldn't do either, because I wasn't allowed to change gluetun.** Instead I ran the guide's own check (step 4 in "Close gluetun's gap when the VPN drops"): `docker exec gluetun iptables -S OUTPUT | head -4` and `docker exec gluetun ip link show wg0`. These only read gluetun's state. The output matched the guide word for word: `-P OUTPUT DROP`, then three lines naming `wg0` (one CONNMARK, two DROP), and a `wg0` link.
   - **Something I didn't expect:** `docker inspect gluetun`, which also only reads, showed that the container uses the host's network, publishes no ports, and has settings that name an OpenVPN tunnel (`tun0`). A `wg0` link exists anyway and the rules name it, so the check passed and I went on.
   - The guide doesn't say what to do when gluetun uses the host's network.

3. **Which address the web UI listens on (section 2.4, "Do not use `network_mode: host`").** Because gluetun shares the host's network here, I followed that paragraph's advice and set `LODESTAR_HTTP_BIND` to the loopback address (this machine only), port 8090.
   - Lodestar then logged that it served on the loopback address, but the page wasn't reachable on this machine ("Connection reset by peer").
   - I removed the variable. The page then opened, and the log said it serves on "this host's address" port 8090. That probably means every address of gluetun's network, which here is the host's.
   - **I couldn't confirm who else can reach the web UI. It may be open on more networks than the guide recommends.** The guide doesn't cover this case.

4. **Chapter 2, section 2.5, step 2: "copy the word right after it".** The app's token page says "Paste the XXXX-XXXX-XXXX-XXXX token or its whole line". They agree, but the app is clearer. The compose file was recreated while I changed it, so I used the newest token, as the guide's worked example says. It worked.

5. **Section 2.5, step 4: "Scroll the box to read all of it."** **Read the full Legal Notice** opens the full text inline on the page, under the summary. I found no separate box to scroll; I scrolled the page. The button then reads **Hide the full Legal Notice**. The checkbox and **Continue** matched the guide.

6. **Section 2.5, step 7: the VPN question, and what comes after it.**
   - Right after **Create password and sign in**, I saw **Do you use a VPN?** with **Yes**, **No, start now** and **Not yet**, as the guide says.
   - The next browser session opened on **Search** without the question, although I hadn't answered it. Crawling hadn't started. The guide says Lodestar "asks again each time you sign in", but the login was kept, so it never asked. Someone who closes the tab at that point may not notice that nothing is crawling.
   - On **Search**, my first capture showed no status pill. **Settings** had a pill, **Waiting for you**: "Crawling hasn't started. Lodestar waits for your answer: do you use a VPN?". Selecting it opened the question again.
   - After **Yes**, the page said "Lodestar runs in a container" and offered **Back**, **Start crawling** and **Not yet**, as the guide describes. I selected **Start crawling**.
   - **Different from the guide:** step 7's result says "Lodestar opens **Finish setting up**, a short wizard of optional steps". Instead it went straight to **Search**. The only "Finish setting up" I saw was the browser tab title of the VPN question page. I never saw the wizard, so I skipped step 8.

7. **Section 2.4, step 9 and section 2.5, "What to expect".** The container showed `healthy` after about 20 seconds. Crawling started at once, and after about 6 minutes there were roughly 900 searchable torrents. That matches the guide.

8. **Section 5.1.**
   - **Helpers:** the guide says **Builder** and **Natural phrasing** show once you select the search box "in v0.6.1". In the nightly they show all the time. That's fine for a newer build.
   - **Filters:** the left side had **Type**, **Resolution**, **Size**, **Seeders**, **Release year**, **Discovered** and **More filters**. The guide also lists **Language**, which I didn't see, probably because no result had a language yet.
   - **Search words:** my first four searches found nothing in the small new index. A more common word did.

9. **Section 5.2: selecting a result.** Rows aren't links, and no "Open" control is visible. Selecting the row text opened the drawer beside the list. **Copy magnet**, **Open in torrent client** and **⋯** were there, as the guide and Figure 5.2 show. Each row also shows a small copy icon when the pointer is over it. The guide doesn't mention it, and I used the drawer's button.

10. **The log line "The companion-files folder was left as it is: save gluetun's post-rules yourself" (error=missing)** appeared at every start. The guide explains this line only for the Unraid **Companion files** path, not for Compose. I took it as harmless here, because gluetun already had the rules.
