# Chapter 5: Use Lodestar

Once you create the admin password, Lodestar opens to **Search** while the [DHT](glossary.md#dht) crawler collects [metadata](glossary.md#metadata) in the background.

> [!NOTE]
> **What you will learn**
> - Filter results with the facet rail or query tokens on **Search**.
> - Inspect a torrent's file tree and copy its magnet link in the detail drawer.
> - Browse newest discoveries on **Discover** and check pipeline health on **Insights**.
> - Choose whether to keep pattern searches, or save disk on a small server.

## 5.1 Search and filter
<!-- index: Search; facets; query syntax; composition bar -->

The **Search** screen pairs a query bar with a left-hand facet rail for type, discovery window, size, file extension and language. Each row shows a parsed title, content-type badge, file-composition bar and total size.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/search-dark.png">
  <img src="images/search-light.png" alt="Lodestar Search screen showing facet rail histograms and result composition bars"></picture>
*Figure 5.1: The Search screen filtered by resolution, with facet histograms on the left and file composition bars on each row.*

Select any value in the facet rail to include it, or select the minus button beside a count to exclude it. Select **Syntax** beside the search box to view operators such as `res:1080p`, `type:movie` or `ext:mkv`.

`verified:imported` finds torrents that came from another [indexer](glossary.md#indexer)'s database, such as a Magnetico or [bitmagnet](glossary.md#bitmagnet) import. Lodestar shows them by default, but hasn't checked their file lists against the torrent's hash, so `verified:yes` leaves them out (newer than v0.5.1). An alert made with **Show unverified** before this version leaves imports out until you turn **Show unverified** off and on again.

### Keep pattern search on, or turn it off to save disk (newer than v0.5.1)

A pattern search matches part of a name: you put a pattern between slashes, such as `/S0[1-9]E\d+/` for episodes of seasons 1 to 9. **Syntax** lists it as **Names matching a pattern**.

To find the few names a pattern could match, Lodestar keeps a trigram index: the three-character pieces of each torrent's name. Lodestar checks only the names that have the pattern's pieces, so a pattern search stays fast.

The **Trigram index** switch in **Settings → Search & ranking** turns that index on or off. It's on by default. The index costs disk space. In Lodestar's size test on 50,000 made-up torrents, it took about 47 bytes per torrent. The whole search index, for torrent names and file lists, took roughly 1,340 bytes per torrent.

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
4. Restart Lodestar. On Unraid, select the **Lodestar** icon on the Docker tab, then **Restart**. With Compose, run `docker compose restart lodestar`. On Windows, see [Restart Lodestar yourself](04-install-on-windows-and-linux.md#restart-lodestar-yourself); on Linux, the service commands in [section 4.5](04-install-on-windows-and-linux.md#45-install-on-linux).

   **Result:** other searches work as before. A pattern search on **Search** shows **Couldn't load torrents**: "Pattern searches are turned off in Settings → Search & ranking (Advanced → Trigram index). Other searches still work." An app that uses Lodestar's API gets a message that names the setting.
5. Optional: to free the space the index already uses, [rebuild the search index](03-keep-lodestar-safe.md#rebuild-the-search-index). On Unraid, use the image tag you run in place of `0.5.1`. Lodestar must be stopped for it, and search results fill in again while the new index builds.

Your alerts keep their text while the index is off. An alert with a pattern mostly waits until you turn the index back on. Then it catches up on the torrents found in the meantime. You can still create an alert with a pattern while the index is off: Lodestar accepts it, and it waits like the others.

One exception: Lodestar sometimes verifies a torrent that another source told it about. It still checks that one torrent against your patterns, and can alert on it.

#### Turn the trigram index back on

1. In **Settings → Search & ranking**, below **Enable search**, open **Advanced** and turn **Trigram index** on.
2. Select **Save changes**, then restart Lodestar as in [step 4 above](#turn-the-trigram-index-off).

   **Result:** Lodestar adds the pieces to every torrent it already has, in the background. You don't need to rebuild the index, and search keeps working.

Until that finishes, a pattern search checks every name, so it's slower. It may stop at its 2-second limit and show **Stopped after 2 s** with what matched so far. The more torrents you have, the longer it takes.

## 5.2 Inspect a torrent
<!-- index: detail drawer; magnet link; file tree -->

Select a result row to open its detail drawer on the right without leaving your search results. The drawer shows swarm numbers, piece size, flags and the folder tree inside the torrent.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/detail-dark.png">
  <img src="images/detail-light.png" alt="Lodestar torrent detail drawer open beside the search results list"></picture>
*Figure 5.2: The torrent detail drawer showing summary fields, magnet actions and the contents tree.*

Select **Copy magnet** to copy the magnet URI to your clipboard, or **Open full page** to open the torrent at its own URL.

## 5.3 Browse Discover and Insights
<!-- index: Discover; Insights; crawler health -->

**Discover** lists the newest torrents indexed across all categories or within a single tab such as **Movie**, **TV** or **Music**.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/discover-dark.png">
  <img src="images/discover-light.png" alt="Lodestar Discover screen showing category tabs and newest indexed torrents"></picture>
*Figure 5.3: The Discover screen showing recently indexed torrents grouped by category.*

**Insights** shows the live health of the five-stage pipeline: **Discover**, **Fetch**, **Understand**, **Index** and **Serve**, followed by searchable totals and attention notices.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/insights-dark.png">
  <img src="images/insights-light.png" alt="Lodestar Insights overview showing pipeline stage cards and status counters"></picture>
*Figure 5.4: The Insights overview showing stage status cards, searchable torrent counts and attention items.*

**Status pill.** The pill at the top of the screen shows how the crawler is doing. Select it to open **Insights**.

| State | What it means |
|---|---|
| **Crawling** | Lodestar is fetching torrent descriptions. |
| **Starting** | **v0.5.1:** Lodestar started less than 6 hours ago and nothing is flowing yet. Sampling waits up to 6 hours after every start. **(Newer than v0.5.1)** There is no six-hour wait. Sampling starts once Lodestar has found its first DHT nodes, so the pill shows **Starting** for only a few seconds (up to a minute after repeated crashes). |
| **Idle** | The crawler has nothing to do right now. |
| **Paused** | You paused the crawler. Search still works. |
| **Rebuilding index** | Lodestar is rebuilding the search index and shows its progress. |
| **Reconnecting** | The page lost contact with Lodestar and is trying again. |
| **Stalled** | The crawler is running, but nothing new has been stored for an hour. Or the search index is behind: new torrents are stored but can't be searched yet. |

When the pill says **Stalled**, open **Insights**. A banner there says the crawler looks stalled, and the stage strip below it shows which stage is stuck.

*Figure 5.5: The status pill in its normal and stalled states. (Screenshot pending; see [`images/SHOTLIST.md`](images/SHOTLIST.md).)*

> [!NOTE]
> **v0.5.1:** after a start, sampling waits 6 hours, so the pill and the counts move slowly at first. Full speed starts after those 6 hours. The index grows over days.
>
> **(Newer than v0.5.1)** There is no wait. Counts begin to move once Lodestar has found its first DHT nodes. The index still grows over days and weeks, so don't expect it to fill in the first hour.

> [!TIP]
> **Key takeaways**
> - Combine text queries with facet checkboxes or `field:value` tokens on **Search**.
> - Select any row to inspect its file list and copy a magnet link.
> - Open **Insights** to check whether the DHT crawler and index are healthy.
> - Leave **Trigram index** on unless disk is short and nobody uses pattern searches.

<!-- nav:start -->
---

[← Chapter 4: Install on Windows and Linux](04-install-on-windows-and-linux.md) · [Contents](README.md#contents) · [Chapter 6: Troubleshooting →](06-troubleshooting.md)
<!-- nav:end -->
