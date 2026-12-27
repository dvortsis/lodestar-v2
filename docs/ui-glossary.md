# UI glossary

The words the UI uses for Lodestar's concepts (architecture §10.14). Every
screen, message, tooltip, help page and digest uses these labels exactly, and
never a synonym ("swarm size" for seeders, "hash" for torrent, "spam" for
junk). Metric definitions and formatting live in `docs/metrics.md`; this file
fixes the words.

- **en** is the settled label. Sentence case everywhere ("Trackers reporting",
  not "Trackers Reporting").
- **zh**: no Chinese label is settled yet. The zh column holds a **proposal**
  for the translator (W4); every entry is **TBD** until the owner or a
  reviewer confirms it, and then this file is updated and the marker removed.
- Message keys (Paraglide) use the term's key column, so a label changes in
  one place.

## 1. Core terms (§10.14)

| Key | en label | Definition | zh (proposed, TBD) |
|---|---|---|---|
| `torrent` | Torrent | One info dict, identified by its info hash (v1, or truncated v2; a hybrid is one torrent). Never "hash", "item" or "result" in labels. | 种子 (TBD) |
| `file` | File | One entry in a torrent's file list, with a path and a size. Padding files are files, hidden by default. | 文件 (TBD) |
| `resolved_title` | Resolved title | The name Lodestar shows: parsed from the torrent name or, when that's uninformative, resolved from its files, folder, structure or a plugin, with the method shown ("resolved via files"). | 解析标题 (TBD) |
| `release_list` | Release | The list in a torrent's Parsed metadata of what the name says about this release: codecs, languages, group and the rest, worded as Compare words them. | 发布信息 (TBD) |
| `pack` | Pack | A season pack, complete series, collection or discography: one torrent that holds many episodes or albums. | 合集 (TBD) |
| `release_group` | Release group | The team or person who packaged the release, as written in its name ("GROUP" in `Show.S01.1080p-GROUP`). Not the uploader and not a Lodestar group. | 发布组 (TBD) |
| `container_format` | Container | The kind of file the release is (mkv, mp4, epub, flac), taken from its name or its files. | 封装 (TBD) |
| `release_tags` | Flags | Words in a release name that say how it was made or changed, such as proper, repack, internal or dubbed. | 标记 (TBD) |
| `raw_name` | Raw name | The torrent's own `name` field, decoded, shown in mono when it differs from the resolved title. | 原始名称 (TBD) |
| `discovered` | Discovered | When Lodestar first saw the torrent's key, not when it was created. Torrents first seen during the warm-up window carry "First seen during backfill". | 发现时间 (TBD) |
| `last_seen` | Last seen | The latest time the torrent's key was seen active in the DHT. | 最后出现 (TBD) |
| `seeders` | Seeders | Peers with the complete torrent: the highest count among sources within the freshness window. "—" means never scraped; 0 means scraped and nobody seeding. | 做种数 (TBD) |
| `trackers_reporting` | Trackers reporting | Trackers whose last scrape reported any seeders, leechers or completions for this torrent, out of the trackers that answered the last answered scrape round ("4 / 20"; "Reported by 4 of 20 trackers checked"). | 报告的 Tracker (TBD) |
| `junk` | Junk | A torrent whose junk score (0–100, with reasons) is over the threshold: lure files, executables in media, mismatched names and similar. Hidden by default ("N hidden · Show"). | 垃圾 (TBD) |
| `version_group` | Version group | Torrents of the same release in different versions (resolution, codec, edition, group). "Group versions" collapses them. | 版本组 (TBD) |
| `clone` | Clone | A torrent with an identical payload (same files and contents) to another, under a different info hash. | 克隆 (TBD) |
| `alert` | Alert | A search Lodestar keeps running, which tells you when new torrents match it: in the app, in an RSS feed, or on a notification channel. The only noun for it: never "saved search" (§10.8). | 提醒 (TBD) |

## 2. Related labels

Terms the core terms depend on, and the truthful-state strings from §10.14.

| Key | en label | Definition | zh (proposed, TBD) |
|---|---|---|---|
| `leechers` | Leechers | Peers still downloading. Same null/zero rules as seeders. | 下载数 (TBD) |
| `completed` | Completed | Downloads trackers report as finished. | 完成数 (TBD) |
| `trackers_checked` | Trackers checked | Trackers that **answered** in the last answered scrape round (the "m" in "n of m"). Trackers that didn't answer aren't counted, and a round where none answered changes nothing. | 已检查的 Tracker (TBD) |
| `dht_estimate` | DHT estimate | Seeds and peers estimated from the DHT (BEP 33). Always shown as an estimate ("≈"). | DHT 估计 (TBD) |
| `never_scraped` | Never scraped | No swarm data yet; shown as "—" in rows. | 从未抓取 (TBD) |
| `scrape_age` | Seen {relative} | How old the swarm data is. `{relative}` is the full `formatRelative` output, which already carries "ago" ("Seen 3 hours ago", "Seen yesterday"). | 检查于{relative} (TBD; e.g. 检查于3小时前) |
| `backfill` | First seen during backfill | The discovered date only means "when Lodestar first saw it" (warm-up window). | 回填期间首次发现 (TBD) |
| `estimate` | ≈ | Prefix for an estimated value ("≈ 2.4M"). The accessible name is "about". Explained once per account, then by "What's this?" (§10.12, §10.14.1). | ≈ / 约 (TBD) |
| `size_binary` | KiB, MiB, GiB, TiB | The units Lodestar shows sizes in, counting in 1,024s: 1 GiB is 1,024 MiB, about 7% more than 1 GB. | KiB、MiB、GiB、TiB (TBD) |
| `size_typed` | KB, MB, GB, TB | Units a user may type, counting in 1,000s: 1 GB is 1,000 MB. A size typed this way keeps its unit when Lodestar echoes it back. Piece lengths (`piece:`) still count in 1,024s (§10.12). | KB、MB、GB、TB (TBD) |
| `create_alert` | Create alert | The one action that makes an alert, with the same label on Search's toolbar, the Alerts page and the command palette. Not "Save search" or "New alert". | 创建提醒 (TBD) |
| `sampled_note` | Counts are estimated from a sample | Note on a sampled facet panel. | 计数基于抽样估计 (TBD) |
| `incomplete` | Incomplete | A discovery cohort that hasn't finished (not yet final). | 未完成 (TBD) |
| `swarm_suspect` | Suspect seeders | One tracker reports a swarm nobody else sees. | 可疑做种数 (TBD) |
| `composition` | Composition | The share of a torrent's bytes (not counting padding files) in each file category group ("82% video"). | 内容构成 (TBD) |
| `category_group` | File type | A colour group of file categories: Video, Audio, Images, Documents, Archives, Software, Other. | 文件类型 (TBD) |
| `vpn_down` | VPN down | The crawl stopped by itself because the VPN interface it's limited to (Settings → Crawler → VPN interface) is missing, down or has no address, or the crawl's sockets can't be attached to it. It protects the person's traffic, and it isn't their fault or an error: crawling resumes on its own when the interface is back. Shown in the status pill and on Insights with the reason ("wg0 is down"). Not "Paused", which is the person's own pause. | VPN 已断开 (TBD; machine-drafted) |
| `waiting` | Waiting for you | A new instance's crawl hasn't started: nobody has answered "Do you use a VPN?" yet, or Lodestar must restart to apply the answer, so Lodestar has contacted nobody on the BitTorrent network. Shown in the status pill, which leads to the question, and on Search, Discover and Insights as "Crawling hasn't started". Not "Paused", which is the person's own pause, and not "Starting". | 等你回答 (TBD; machine-drafted) |
| `content_type` | Type | What the torrent is: Movie, TV, Music, Audiobook, Ebook, Comic, Software, Game, Images, Video, Other, Adult. | 类型 (TBD) |
| `adult_kind` | Adult type | The kind of adult item: Scene, Movie, Photos, Comics, Game, VR, Audio (§20.9). Shown only when "Show adult content" is on. | 成人类型 (TBD) |
| `hidden_by_filters` | Hidden by filters | Hidden by a content-filter rule, with a "why" per item (§20). Distinct from junk. Search's toolbar counts them for the query beside the results ("12 hidden by filters · Show"), and Show adds exactly those: never Adult while it's hidden. Where the toolbar is too narrow for the full words it reads "12 filtered · Show", a short form of this term, not another concept; the full words stay its accessible description. | 已被过滤器隐藏 (TBD); short form 已过滤 (TBD) |
| `searchable` | Searchable | Indexed and returned by search. The searchable count is the whole index ("2.2K searchable" in the status pill, "Index still growing: 2,208 searchable in all", "Search 2,208 searchable torrents"): torrents a filter rule hid, unverified ones and Adult while it's hidden included. A search's results leave those out, so they can be lower; "N hidden by filters · Show" counts the filter-hidden part. | 可搜索 (TBD) |
| `harvested` | Harvested | A key Lodestar collected from a discovery source (e.g. the DHT), before any metadata. | 已收集 (TBD) |
| `crawled` | Crawled | A torrent Lodestar found and fetched itself from the network (the DHT and other discovery sources). Only crawled torrents count in discovery cohorts, the funnel and yield. | 抓取 (TBD) |
| `imported` | Imported | A torrent added from another database by an import (`lodestar import`), not found by the crawl. Shown next to crawled counts ("+ 1,240 imported") and never added into them; the "Searchable torrents" total includes them. | 导入 (TBD) |
| `verified_imported` | Imported (badge, `verified:imported`) | A stored torrent not checked against its hash here: from another indexer's database, or a remote worker's find not yet re-verified. Shown by default, left out of `verified:yes`. | 导入 (TBD) |
| `yield` | Yield | The share of harvested keys that became searchable (completed cohorts only). | 转化率 (TBD) |
| `in_library` | In library | Already in your download client or library. | 已在库中 (TBD) |
| `safe_restart` | Safe restart | The switch (`[dht] safe_restart`, on by default) that lets a clean restart keep each node's waiting time, so Lodestar doesn't re-ask nodes it already has samples from (CR-0d). No start waits to sample; v0.5.1 waits six hours. | 安全重启 (TBD) |
| `restart_record` | Restart record | What Lodestar writes at a clean stop so the next start can restore per-node restrictions: most of it in the data folder, and the part kept in a restart record folder outside it, which is never backed up with the data. | 重启记录 (TBD) |
| `warming_up` | Warming up | The status pill's word for a start that has stored nothing yet. Lodestar is searching and counts what it has harvested and stored; it ends with the first stored torrent, or after 15 minutes. Never a promise of how long. | 预热中 (TBD) |
| `routing_nodes` | DHT nodes | Nodes in the DHT routing table now (a snapshot, not a running total): the first thing a start finds, before any samples. | DHT 节点 (TBD) |
| `worker` | Worker | A machine that crawls for this server over the cluster port. "This server" is the built-in crawler (worker 0); others show as "Worker 3", or by name for an admin. | 工作节点 (TBD) |
| `marginal_gain` | Marginal gain ≈ | Keys a worker found that no other worker claimed while they were in flight. Always shown as an estimate ("≈"); it mostly under-counts, and the latest hours fill in as leases end. | 边际增益 (TBD) |
| `interim_mode` | Interim mode | How a pack rule runs when the version you accepted can't be read, isn't known or isn't in this build: of two versions, the stronger applies, and a version you haven't accepted holds torrents in quarantine rather than dropping them. Shown in the pack conditions notice. | 过渡模式 (TBD) |
| `crawler` | Crawler | The part that finds torrents on the DHT and the other sources, and the Settings screen for it. | 爬虫 (TBD) |
| `peer` | Peer | A computer in a torrent's swarm. In the DHT, a computer in the routing table is a node (节点), not a peer. | 对等节点 (TBD) |
| `companion` | Companion | A separate program that Lodestar can download, start and stop for you. | 配套组件 (TBD) |
| `blocklist` | Blocklist | A list of torrents and addresses to block, usually a public one that you connect. | 黑名单 (TBD) |
| `compare` | Compare | Putting torrents side by side, and showing a period beside the one before it. | 比较 (TBD) |
| `serve` | Serve | Insights' last stage: searches, and what apps ask Lodestar for. | 服务 (TBD) |

## 3. File categories and groups

Category labels (facets, file tree) and the group each colours as
(`docs/design-tokens.md` §3).

| Category key | en label | Group | zh (proposed, TBD) |
|---|---|---|---|
| `video` | Video | Video | 视频 (TBD) |
| `audio` | Audio | Audio | 音频 (TBD) |
| `image` | Image | Images | 图片 (TBD) |
| `document` | Document | Documents | 文档 (TBD) |
| `ebook` | Ebook | Documents | 电子书 (TBD) |
| `subtitle` | Subtitle | Documents | 字幕 (TBD) |
| `archive` | Archive | Archives | 压缩包 (TBD) |
| `disc` | Disc image | Archives | 光盘镜像 (TBD) |
| `software` | Software | Software | 软件 (TBD) |
| `other` | Other | Other | 其他 (TBD) |

## 4. Words not to use

| Don't write | Write |
|---|---|
| hash, item, entry (for a torrent) | torrent |
| spam, fake (for junk) | junk |
| peers (for seeders) | seeders / leechers |
| trackers (alone, for the count) | trackers reporting |
| added, created, uploaded (for discovered) | discovered |
| duplicate (for an identical payload) | clone |
| title (when it's the raw name) | raw name |
| 0 (when never scraped) | — / Never scraped |
| saved search (for an alert) | alert |
| Save search, New alert (for the action) | Create alert |

## 5. Settings labels (§10.10)

| Key | en label | Definition | zh (proposed, TBD) |
|---|---|---|---|
| `setting_default` | Default | The value Lodestar ships with; nothing overrides it. | 默认 (TBD) |
| `setting_file` | From config.toml | Set in `config.toml`; a value saved in the app overrides it. | 来自 config.toml (TBD) |
| `setting_saved` | Saved in app | Saved from Settings. Reset to default removes it. | 已在应用中保存 (TBD) |
| `setting_env` | Set by {variable} | Set by a `LODESTAR_*` environment variable. It wins over everything, so the field is locked. | 由 {variable} 设置 (TBD) |
| `setting_restart` | Applies after restart | Saved, but the running server uses the old value until it restarts. | 重启后生效 (TBD) |
| `setting_changed` | Changed from default | Any value other than the default, whatever its source. | 已更改 (TBD) |
| `setting_automatic` | Automatic | The value follows another setting; the effective value is shown next to it ("Automatic · 400 at Balanced"). | 自动 (TBD) |
| `crawl_interface` | VPN interface | The network interface crawling is limited to (`crawler.interface`, `dht.interface` in `config.toml`), such as `wg0` or `tun0`. Empty means any connection. It covers crawl traffic and the companions Lodestar runs on their direct route: they follow it or aren't started (X-vpn-companions). Not the torrent cache, the source plugins (which have their own route settings) or companions you run yourself. | VPN 网络接口 (TBD; machine-drafted) |
| `log_event` | Log event | One kind of thing that can be written to the log ("Each failed metadata fetch"), which you can turn on or off. | 日志事件 (TBD) |
| `log_data_kind` | Data in log lines | One kind of information a log line may contain (info hashes, torrent names, file names and paths…), switched per output. | 日志内容 (TBD) |
| `log_private` | Private | The default data preset: no torrent or peer identifiers in any line. | 私密 (TBD) |
| `live_log` | Live log | The page that follows new log lines as they're written (`/logs`). | 实时日志 (TBD) |
| `full_log` | Log files | The log files on disk, listed in Settings → Logging, for download. | 日志文件 (TBD) |
| `update_fix` | Fix | A release with bug and security fixes only: no data migration, no reindex, no config change. | 修复 (TBD) |
| `update_feature` | Feature | A release that may migrate data (after a snapshot) or rebuild the search index in the background. | 功能 (TBD) |
| `update_major` | Major | A release that may change config or behaviour; read its notes first. | 重大 (TBD) |
| `update_rolled_back` | Rolled back | An update that failed its health check and was undone automatically. | 已回滚 (TBD) |
| `needs_attention` | Needs attention | The Overview's list of problems, each with one action that fixes it. | 需要注意 (TBD) |
| `unverified` | Unverified | A torrent a source reported but whose metadata Lodestar hasn't confirmed yet. Hidden from search unless "Show unverified" is on. | 未验证 (TBD) |
| `show_unverified` | Show unverified | The search option that adds unverified torrents to the results (the `verified:yes,imported,no` filter, so imports stay shown too). | 显示未验证项 (TBD) |
| `source` | Source | Where a torrent was found: the DHT, a feed, an indexer or an import. Searched with `source:`. | 来源 (TBD) |
| `found_by` | Found by | The sources that reported a torrent, listed in its details. | 发现于 (TBD) |
| `private_source` | Private source | A source whose finds aren't shared: only the signed-in admin sees it by name; everyone else sees only that some details are private. | 私有来源 (TBD) |
| `outputs` | Outputs | What other apps can take from your index: Torznab for Prowlarr, Sonarr and Radarr, and exports such as the bitmagnet file (Settings → Outputs). | 输出 (TBD) |
| `torznab_key` | Torznab key | An API key with the `torznab` scope, one per app and named for it ("Sonarr"); the safe choice is that scope alone. Its secret is shown once, when it's created or regenerated; Lodestar keeps only a hash. | Torznab 密钥 (TBD) |
| `bitmagnet_export` | bitmagnet export | A download of your torrents in the format bitmagnet's import reads. Never includes private, hidden, unverified or blocklisted torrents; Adult only when "Include adult torrents" is on. Write "bitmagnet" in lower case, as the project does. | bitmagnet 导出 (TBD) |

Don't write "env", "override", "custom" or "dirty" in these labels.
