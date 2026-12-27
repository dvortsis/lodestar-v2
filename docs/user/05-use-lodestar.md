# Chapter 5: Use Lodestar

After setup, Lodestar opens to **Search**. The [DHT](glossary.md#dht) crawler collects [metadata](glossary.md#metadata) in the background.

Newer than v0.6.1, crawling starts only once you answer **Do you use a VPN?** Until then, the status pill says **Waiting for you**. Select it to answer.

> [!NOTE]
> **What you will learn**
> - Search with words and filters on **Search**, and know what it leaves out.
> - Inspect a torrent's file tree and copy its magnet link in the detail drawer.
> - Browse newest discoveries on **Discover** and check pipeline health on **Insights**.
> - Choose whether to keep pattern searches, or save disk on a small server.
> - Get alerts, update and health messages on your phone or by email, and turn on the [digest](glossary.md#digest).

## 5.1 Search and filter
<!-- index: Search; facets; query syntax; composition bar -->

Type words in the search box: a torrent must contain all of them. Each result shows the title Lodestar read from the name, its type, a bar of what kinds of files are inside, and the total size.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/search-dark.png">
  <img src="images/search-light.png" alt="Lodestar Search screen with the filters on the left and a file composition bar on each result"></picture>
*Figure 5.1: The Search screen filtered by resolution, with the filters on the left and file composition bars on each row.*

These cover most searches. **Syntax**, beside the search box, shows most of them too:

| Type | To find |
|---|---|
| `"big buck bunny"` | The words together, in this order |
| `big buck bunny -cam` | Results without the word `cam` |
| `bunny \| squirrel` | Either word |
| `big buck bunny size:>4GB` | Only torrents over 4 GB |
| `big buck bunny res:1080p` | One picture size. `type:movie` and `ext:mkv` work the same way |
| `big buck bunny discovered:<7d` | What Lodestar found in the last 7 days |
| `~bnuny` | Close spellings too |
| An info hash or a magnet link | That one torrent |

[Searching in Lodestar](../query-language.md) explains every filter.

**Two helpers under the search box** save you from learning these. In v0.6.1 they show once you select the box.

- **Builder** makes a filter from a field, an operator and a value you choose.
- **Natural phrasing** reads your own words, such as a size, a year or a format. It shows the filters it found, and **Apply** uses them.

**Filter without typing.** The filters on the left are **Type**, **Resolution**, **Size**, **Seeders**, **Language**, **Release year** and **Discovered**. **More filters** holds the rest, such as **Extension**. On a narrow screen, select **Filters** to see them.

- Tick a value to keep only those results.
- Select the minus button beside a count to leave that value out. Some filters, such as the yes-or-no ones, don't have one.
- For size, year and date, drag across the bars.

**Sort** above the results changes the order: by **Relevance** (the default), date, size or number of files.

Where a result shows its seeders, **—** means that Lodestar hasn't asked yet. **0** means that it asked, and nobody is sharing the whole torrent.

### Know what a search leaves out
<!-- index: hidden results; Show unverified; Imported; Show adult content -->

| Left out | How to see it |
|---|---|
| Torrents your filter rules hide | The line above the results says how many. Select **Show** beside it. |
| Unverified torrents, which another source reported and Lodestar hasn't confirmed yet | Turn on **Show unverified** under **More filters**. |
| Adult torrents | Turn on **Show adult content** in **Settings → Appearance**. It applies to everyone who uses this server. |

**Recommended:** leave all three as they are.

`verified:imported` finds torrents that came from another [indexer](glossary.md#indexer)'s database, such as a Magnetico or [bitmagnet](glossary.md#bitmagnet) import. Lodestar shows them by default, but hasn't checked their file lists against the torrent's hash, so `verified:yes` leaves them out.

Lodestar checks them over time, by looking them up on the public BitTorrent network. A torrent marked private is never looked up; for one whose source doesn't say, Lodestar can't know. One you open is checked next, then those it also sees on the network. The rest follow slowly: beside a busy crawl, about three weeks for each million torrents at **Balanced**, and sometimes much longer.

### Use the keyboard
<!-- index: keyboard shortcuts; command palette -->

| Key | What it does |
|---|---|
| `/` | Go to the search box |
| `j`, `k` | Next result, previous result |
| `Enter` | Open the result |
| `c`, `o` | Copy its magnet link, or open it in your torrent app |
| `Ctrl` + `K` (`Cmd` + `K` on a Mac) | Open the command palette: type what you want to do |
| `?` | Show every shortcut |

You can change the single keys, or turn them off, in **Settings → Keyboard**.

### Keep pattern search on, or turn it off to save disk

A pattern search matches part of a name: you put a pattern between slashes, such as `/S0[1-9]E\d+/` for episodes of seasons 1 to 9. **Syntax** lists it as **Names matching a pattern**.

To find the few names a pattern could match, Lodestar keeps a trigram index: the three-character pieces of each torrent's name. Lodestar checks only the names that have the pattern's pieces, so most pattern searches are fast. A short or open pattern, such as `/\d/`, still checks every name. Add a word beside it to speed it up.

The **Trigram index** switch in **Settings → Search & ranking** turns that index on or off. It's on by default. The index costs disk space. In Lodestar's size test on 50,000 made-up torrents, it took about 47 bytes per torrent. The whole search index, for torrent names and file lists, took roughly 1,340 bytes per torrent. **(Newer than v0.6.1)** It takes about 1,260.

**Recommended:** leave it on. Turn it off only on a small server that is short on disk space, where nobody uses pattern searches.

| Choice | Pattern searches and exports | Other searches | Alerts with a pattern | Disk |
|---|---|---|---|---|
| **On** (recommended) | Run, within their 2-second limit | Unchanged | Run as usual | The index keeps the pieces of every name |
| **Off** | Refused | The same results, in the same order | Mostly wait, then catch up once you turn it back on | Saved on torrents indexed from then on. The space already used comes back only after you rebuild the index |

Lodestar reads the search text from an app that uses [Torznab](glossary.md#torznab), such as Prowlarr, as plain words. Text between slashes is read as words too, never as a pattern, so the switch doesn't affect those apps.

#### Turn the trigram index off

1. Open **Settings → Search & ranking**. Below **Enable search**, open **Advanced**.
2. Turn **Trigram index** off.

   A warning under it says what changes after the restart. Pattern searches are refused, and alerts that use one wait. Disk is saved only on torrents indexed from then on.
3. Select **Save changes**.

   **Result:** Lodestar shows **Saved · applies after restart**.
4. Select **Restart now** in the bar that says a change applies after a restart, and confirm. If the button isn't there, restart Lodestar yourself. On Unraid, select the **Lodestar** icon on the Docker tab, then **Restart**. With Compose, run `docker compose restart lodestar`. On Windows, see [Restart Lodestar yourself](04-install-on-windows-and-linux.md#restart-lodestar-yourself); on Linux, the service commands in [section 4.5](04-install-on-windows-and-linux.md#45-install-on-linux).

   **Result:** other searches work as before. A pattern search on **Search** shows **Couldn't load torrents**: "Pattern searches are turned off in Settings → Search & ranking (Advanced → Trigram index). Other searches still work." An app that uses Lodestar's API gets a message that names the setting.
5. Optional: to free the space the index already uses, [rebuild the search index](03-keep-lodestar-safe.md#rebuild-the-search-index). On Unraid, use the image tag you run in place of `0.6.1`. Lodestar must be stopped for it, and search results fill in again while the new index builds.

Your alerts keep their text while the index is off. An alert with a pattern mostly waits until you turn the index back on. Then it catches up on the torrents found in the meantime. You can still create an alert with a pattern while the index is off: Lodestar accepts it, and it waits like the others.

One exception: Lodestar sometimes verifies a torrent that another source told it about. It still checks that one torrent against your patterns, and can alert on it.

#### Turn the trigram index back on

1. In **Settings → Search & ranking**, below **Enable search**, open **Advanced** and turn **Trigram index** on.
2. Select **Save changes**, then restart Lodestar as in [step 4 above](#turn-the-trigram-index-off).

   **Result:** Lodestar adds the pieces to every torrent it already has, in the background. You don't need to rebuild the index, and search keeps working.

Until that finishes, a pattern search checks every name, so it's slower. It may stop at its 2-second limit and show **Stopped after 2 s** with what matched so far. The more torrents you have, the longer it takes.

## 5.2 Inspect a torrent
<!-- index: detail drawer; magnet link; file tree -->

Select a result to open its detail drawer without leaving your search. On a phone, the drawer fills the screen. It shows the size and dates, seeders and leechers, what kinds of files are inside, the folder tree and related torrents. Open **Technical details** for the info hash and the piece size.

When you search or open **Discover**, Lodestar may ask how many people share the first ten results. When you open a torrent, it may ask about that one. It asks public trackers, the servers that count who shares a torrent, and other computers on the [DHT](glossary.md#dht).

It asks nobody when you only move the pointer over the results. Opening an imported torrent also asks the DHT for people who can send its file list, if Lodestar hasn't checked that list yet.

To stop all of this, go to **Settings → Trackers**, turn off **Ask trackers for peer counts** and restart Lodestar. It still checks imported torrents in the background, a few at a time. The torrent cache isn't part of that setting. If you turned it on, it asks its websites about some of these torrents too. You turn it off in **Settings → Sources**.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/detail-dark.png">
  <img src="images/detail-light.png" alt="Search with the details of the first result, Lantern Keeper S01, open beside the list: its size, files and seeders, then what it contains"></picture>
*Figure 5.2: The torrent detail drawer showing summary fields, magnet actions and the contents tree.*

- **Copy magnet** copies the magnet link, to paste into a download client.
- **Open in torrent client** hands the link to the torrent app on this device.
- **Send to …** hands the torrent to your default download client. It shows only once you've added one in **Settings → Integrations**.
- The **⋯** menu has **Open full page**, which gives the torrent its own page, and **Block this…**, which adds a filter rule that hides it.

## 5.3 Browse Discover and Insights
<!-- index: Discover; Insights; crawler health -->

**Discover** lists the newest torrents, of every type or of one, such as **Movie**, **TV** or **Music**. Select a torrent to open its page.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/discover-dark.png">
  <img src="images/discover-light.png" alt="Lodestar Discover screen showing category tabs and newest indexed torrents"></picture>
*Figure 5.3: The Discover screen: the newest torrents, with a tab for each type.*

**Insights** starts with one sentence that says whether Lodestar is working well. Below it is one tile for each stage a torrent goes through: **Discover**, **Fetch**, **Understand**, **Index** and **Serve**. Each shows that stage's key numbers. Charts follow, and anything that needs attention. Select a tile to go to the part of the page that explains it.

In the first hour it shows mostly how the search for torrents is going.

To give your network a rest, select **Pause crawler** on this screen; search keeps working. While paused, Lodestar also asks no trackers **(newer than v0.6.1)**. It still answers other computers on the [DHT](glossary.md#dht), and the torrent cache, if you turned it on, still asks its websites. Workers on other computers go on: each has its own **Pause** in **Settings → Workers**.

**Crawler intensity**, beside **Pause crawler**, sets how hard Lodestar works. **Balanced** is recommended.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/insights-dark.png">
  <img src="images/insights-light.png" alt="Lodestar Insights overview: the crawler's state beside Pause crawler, and a row of five tiles, from Discover to Serve, each with its numbers"></picture>
*Figure 5.4: The Insights overview, with one tile for each of the five stages.*

**Status pill.** The pill at the top of the screen shows how the crawler is doing. Select it to open **Insights**. On a narrow screen, the pill shows only its icon.

| The pill says | What it means |
|---|---|
| **Working** | Lodestar is fetching torrent descriptions. |
| **Ready** | The crawler has nothing to fetch right now. |
| **Starting** | Lodestar has just started and is looking for its first DHT nodes. This usually takes seconds. |
| **Warming up** | Lodestar is searching, and nothing is stored yet. |
| **Paused** | You paused the crawler. Search still works. |
| **VPN down** | Crawling stopped to keep your traffic on the [VPN](glossary.md#vpn). It resumes by itself when the VPN is back. |
| **Needs attention** | Nothing new is being stored, or new torrents are stored but can't be searched yet. |
| **Restart needed** | Saved settings apply after a restart. The pill opens **Settings**, where you can restart. |
| **Rebuilding index** | Lodestar is rebuilding the search index and shows its progress. |
| **Index rebuild failed** | The search index couldn't be rebuilt. Open **Logs** and look for "Index: rebuilding failed": it says why. |
| **Reconnecting** | The page lost contact with Lodestar and is trying again. |

When the pill says **Needs attention**, select it. On **Insights**, read the sentence at the top, any warning below it, and the **Needs attention** section. If that doesn't help, see [section 6.3](06-troubleshooting.md#63-get-help).

> [!NOTE]
> Counts begin to move once Lodestar has found its first DHT nodes. The index still grows over days and weeks, so don't expect it to fill in the first hour.

## 5.4 Get alerts and the digest
<!-- index: alerts; notifications; ntfy; Discord; email; webhook; digest; health messages -->

Lodestar can tell you when new torrents match a search, about updates, and when it stops working well. It can also send a [digest](glossary.md#digest): a short daily or weekly summary of what it found.

Messages go to the [notification channels](glossary.md#notification-channel) you set up: ntfy, Discord, email or a webhook. Without a channel, alerts show in the app, and in a feed reader if you turn on the alert's feed ([section 7.7](07-connect-other-apps.md#77-follow-an-alert-in-a-feed-reader)).

### Set up a notification channel
<!-- index: Send test; ntfy topic; Discord webhook; mail server; allow private -->

1. Open **Settings → Notifications**.
2. Fill in one channel's group. For a secret field, select **Add** and paste the value.
   - **ntfy:** add your **ntfy topic address**. Add an **ntfy token**, under **Advanced**, only if your ntfy server needs one.
   - **Discord:** add the **Discord webhook** from your Discord channel's settings.
   - **Email:** enter the **Mail server**, **Send from** and **Send to**. If your mail server needs a login, enter **Mail user** and add the **Mail password** (for Gmail and similar, an app password). Choose **TLS (recommended)** under **Encryption** if your mail server offers it. The default is **STARTTLS**.
   - **Webhook:** add the **Webhook address**, then follow [Sign webhook messages](#sign-webhook-messages).
3. Select **Send test** for that channel.
   **Result:** **Test message sent.**, and the message arrives. If the test fails, the screen says so.
4. Select **Save changes**.

The topic address, token, Discord webhook, mail password and webhook address are kept secret and never shown again. A saved one shows **Set**. To change it, select **Replace**.

**Recommended:** ntfy on your own server, or your own email account. A public ntfy topic is readable by anyone who guesses its name, so give it a long random one.

**Allow private ntfy**, **Allow private mail server** and **Allow private webhook**, under each channel's **Advanced**, are for a server on your own network. Leave them off for a public service.

![Settings, Notifications screen with the ntfy, Discord, Email and Webhook groups and the Where events go routes, outlined](images/settings-notifications.png)

*Figure 5.5: Settings → Notifications. Each channel has its own Send test. The routes are at the bottom.*

### Sign webhook messages
<!-- index: webhook signing secret; Generate secret -->

Apart from tests, a webhook gets nothing until it has a [webhook signing secret](glossary.md#webhook-signing-secret). Lodestar signs every request with it, so your receiver can check that a message came from Lodestar.

1. Add the **Webhook address** and select **Save changes**.
2. Under **Signing secret**, select **Generate secret**.
   **Result:** The **New signing secret** appears once.
3. Select **Copy**, and paste it into your receiver's settings.

A new webhook address clears the secret: generate a new one after you change the address. **Regenerate** makes a new secret, and requests signed with the old one stop verifying at once.

Your receiver checks the `X-Lodestar-Signature` header. The [integrations README](../../crates/integrations/README.md#webhook-signatures-receivers) shows how.

### Choose what goes where
<!-- index: routes; Alerts go to; Updates go to; Health goes to -->

Under **Where events go**, tick the channels for each kind of message, then select **Save changes**.

| Route | What it sends |
|---|---|
| **Alerts go to** | New results for your alerts. |
| **Updates go to** | That an update was installed or failed. To hear when a new version is available, also turn on **Before an automatic install** under **Notify me**, behind **Advanced** in **Settings → Updates**. |
| **Health goes to** | "Lodestar has stopped saving" (nothing saved for over two minutes), "Lodestar's search is behind" (new torrents take over 30 seconds to show), and the message when each recovers. |

Health messages wait for two readings a minute apart, and a recovery waits for five quiet minutes. Each problem sends at most one message every 30 minutes. A paused crawler sends none. For 3 minutes after a start or a resume, Lodestar doesn't count the saving gap as a stall.

A webhook box stays greyed out until the webhook has a signing secret.

### Create an alert from a search
<!-- index: Create alert; saved search; pause an alert -->

1. On **Search**, type the search you want to follow.
2. In the toolbar above the results, select **Create alert**.
   **Result:** The **Create alert** dialog opens with your query.
3. Give it a **Name**. Leave **In the app** ticked: messages to your channels need it too. Tick **RSS feed** if you want to follow it in a feed reader.
4. Select **Create alert**.
   **Result:** **Alert created**. It covers torrents indexed from now on.

New matches show on **Alerts** and go to the channels in **Alerts go to**. To stop them for a while, turn the alert's **Active** switch off. Resuming skips torrents indexed while it was paused.

### Know what leaves your server
<!-- index: privacy; private sources -->

- **An alert message** names the alert and the matching torrents, with their sizes. A webhook also gets each torrent's info hash.
- **Torrents found only through a private source** are never named. The message only says how many were left out, and you see them in the app.
- **The digest** holds numbers and content types. It never names a torrent.
- **Health and update messages** hold no torrent details.

**Recommended:** send alerts to a channel only you can read, such as your own ntfy server or email.

### Turn on the digest
<!-- index: digest; Digest hour; Digest day; Preview digest -->

1. Set up at least one channel ([Set up a notification channel](#set-up-a-notification-channel)).
2. Open **Settings → Insights & digest**.
3. Under **Digest**, choose **Daily** or **Weekly**.
4. Set **Digest hour** (0–23). For a weekly digest, set **Digest day**.
5. Under **Digest goes to**, tick **Email**, **ntfy** or **Discord**.
6. Select **Save changes**.
7. Under **Preview**, select **Preview digest**.
   **Result:** The digest shows as it would be sent now.

The digest goes out at the start of **Digest hour**, in the server's time zone. In a [container](glossary.md#container), that's UTC unless you set [TZ](02-install-lodestar-on-unraid-and-docker.md#tz-advanced). On Windows, it's the PC's time zone. Each period goes out once. If Lodestar was stopped at that hour, the latest missed digest goes out once at the next start.

It holds the key numbers from **Insights** and how they changed, the funnel, the content types that changed most, and anything that needs attention. Email also gets a formatted copy. The digest is in English.

**RSS feed** isn't active for the digest yet: the app says **Not active yet: the RSS feed**.

![Settings, Insights and digest screen with the Digest group and its preview open, outlined](images/settings-insights-digest.png)

*Figure 5.6: The Digest group in Settings → Insights & digest, with its preview.*

> [!TIP]
> **Key takeaways**
> - Start with plain words on **Search**, then narrow with the filters.
> - Select any row to inspect its file list and copy a magnet link.
> - When the status pill says **Needs attention**, select it and read **Insights**.
> - Leave **Trigram index** on unless disk is short and nobody uses pattern searches.
> - Send alerts to a channel only you can read, and test each channel with **Send test**.
> - The digest goes out at **Digest hour** in the server's time zone, and never names a torrent.

<!-- nav:start -->
---

[← Chapter 4: Install on Windows and Linux](04-install-on-windows-and-linux.md) · [Contents](README.md#contents) · [Chapter 6: Troubleshooting →](06-troubleshooting.md)
<!-- nav:end -->
