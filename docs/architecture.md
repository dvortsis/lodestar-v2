# Lodestar 2 — A From-Scratch DHT Crawler & Torrent Search Engine

> Working name "Lodestar". It's a ground-up replacement for bitmagnet + the Lodestar frontend. It lives in a **new repo** you'll create and attach; the first commit puts this plan in as `docs/architecture.md`.
> Decisions so far: **Rust single binary**, **Svelte 5 UI (smallest/fastest first) governed by `dvortsis/skills/ui-design-skills`, applied by spirit where a skill assumes React/Tremor**, **crawler-first with an optional one-time bitmagnet import (M2 add-on)**, **external enrichment as opt-in plugins**.

---

## 1. Context

Lodestar (github.com/dvortsis/lodestar) is a Next.js + Apollo frontend on top of bitmagnet's PostgreSQL. It added PGroonga indexes, two "sidecar" tables and a cron "janitor" to get better search. It does have real strengths: a composition bar, staged advanced filters, file-path search, an 8-tier relevance waterfall and a dense accordion UI. But performance and search quality fell short, and the review below explains why. The cause is architectural, not cosmetic: the search system was bolted onto a database designed for a different purpose.

The goal is to build the whole pipeline from scratch (crawler → metadata → storage → search → UI). Every layer should be designed for:
1. **Pinpoint search over ambiguously named torrents.** Search by file contents, file types, size, dates/times, swarm health and tracker count.
2. **Maximum metadata capture** from each torrent.
3. **Performance and a small database.**
4. **First-class UX.**
5. **Easy deployment** as a Docker container, an Unraid CA app, or natively on Windows.

## 2. What the Lodestar review found (and how this design fixes it)

| # | Problem in Lodestar / bitmagnet stack | Consequence | Fix in new design |
|---|---|---|---|
| 1 | `torrent_search_indexes.search_text` concatenates name + **every file path**. It's indexed 3× (PGroonga bigram on name, PGroonga bigram on `search_text`, and an English tsvector GIN that the service never uses). | Large duplicated storage; bigram on long text = huge, noisy index | One purpose-built inverted index (Tantivy). File paths are indexed once in a compact positional field (with a gap between files), and per-file precision (size/ext per file) goes in a separate "smart" file index. |
| 2 | Ranking runs `strpos`/`ILIKE` over up to 500 KB of `search_text` for **every candidate** across 8 CASE tiers, plus lateral word-count joins | CPU cost grows with hit count, so common words are slow | Per-field BM25 with boosts + phrase/proximity bonuses, scored inside the index with block-max WAND. Quality priors (seeders, freshness) are applied as a **second-phase re-rank of the top ~1,000** so they don't defeat WAND pruning. Top-k cost grows with the candidate window, not the hit count (§8). |
| 3 | A separate `COUNT(*)` re-runs the whole PGroonga match | Double work on every search | No second query. Counts are exact up to a cap and estimated above it, and facets load in a separate, cancellable request (§8), so broad queries never block the first result paint. |
| 4 | Composition filters are correlated subqueries per row; percentages computed at query time; size-based % silently dropped | Unindexed filters; slow; a feature was lost | Per-category **count, bytes and percent precomputed** as columnar fast fields; count- and size-based thresholds both supported |
| 5 | Category maps disagree (`janitor.js` `get_custom_category` vs `fix-db.js`: `img`/`doc` vs `image`/`document`, missing `webm`, `iso` counted as archive, etc.) | Inconsistent filtering | One versioned extension → category registry (Rust, ~600 extensions) used everywhere; re-categorization is a background re-derive |
| 6 | Janitor is an anti-join batch poll; compositions use `ON CONFLICT DO NOTHING` | Index goes stale; compositions can be wrong forever | An event-driven in-process pipeline: a torrent becomes searchable within seconds of its metadata arriving, and every derived field is recomputable |
| 7 | Mutates bitmagnet's schema (drops triggers/columns, adds columns) | Breaks on upstream upgrades | We own the schema end to end, with migrations |
| 8 | Next.js route → Apollo client → own GraphQL route → pg; `/api/stats` has a hard-coded `setTimeout(5000)`; full SQL logged per request | Extra hops, artificial latency, log spam | Rust HTTP API serves JSON directly; the SPA is embedded in the binary; structured, levelled logs |
| 9 | OFFSET pagination capped at 100 pages | Deep pages slow or unreachable | Cursor (`search_after`) pagination; infinite scroll |
| 10 | Only one time axis (discovered); no tracker data; seeders only from stale bitmagnet sources | Can't filter by tracker count or real swarm health | Multiple time axes + an active swarm-health subsystem (DHT scrape + UDP tracker scrape) with a **trackers-reporting count** |
| 11 | No facets, saved searches, alerts or live updates | Discovery is manual | Facet counts on every search, saved searches with alerts (percolation), and a live SSE feed |

**Keep from Lodestar:** the composition bar, the dense accordion/card layout, the file tree with lazy loading, the synthesized single-file entry (native in our model), exact info-hash lookup, the boolean/phrase/prefix/proximity/regex syntax, title-beats-files ranking with capped file contributions, alternate titles, and i18n (en + zh).

## 3. Goals, non-goals, budgets

**Non-goals:** downloading torrent *content* (we only fetch the info dict via BEP 9), so there's no real mediainfo, duration or screenshots. No multi-node clustering in v1. No public-facing hosting features.

**Hard truths about DHT-sourced metadata (UX must be honest about these):**
- BEP 9 delivers only the **info dictionary**. `announce`/`announce-list` (trackers), `creation date`, `comment`, `created by` and `url-list` are **outside** the info dict and are therefore unavailable for DHT-discovered torrents.
- "Number of trackers" is therefore defined as **trackers that report this hash when scraped** (from a configurable tracker list). We also track the DHT swarm estimate (BEP 33). Real announce lists, creation dates and comments are captured when a `.torrent` is imported (folder watch / upload / opt-in importers).

**Performance targets** (measured on a synthetic 10M-torrent / 300M-file dataset, 4 cores, NVMe; enforced as CI benchmark gates):
| Operation | p95 target |
|---|---|
| Typeahead / suggest | < 15 ms |
| Keyword search, top 50 (count exact ≤ 100k hits, "≈" above; since 2026-12-28 it's exact above too) | < 30 ms |
| Facets for the same query (separate request; sampled above 1M hits) | < 100 ms |
| Filter-only browse over the whole corpus (cached per index generation) | < 50 ms |
| File-level query joined to torrents | < 150 ms |
| Full-name regex (trigram prefilter + verify) | < 500 ms |
| New torrent → searchable | < 5 s |
| Web UI first load | LCP < 1 s (LAN) / < 2.5 s (4G phone); ≤ 100 KB gzipped total first load (JS ≤ 45 KB); INP < 100 ms (§10.1) |
| Insights overview / stage-page queries (rollups only) | < 50 ms |
| **Reporting overhead** with Insights open and the digest job running | search p95 +≤ 5%; ingest throughput −≤ 2%; rollup storage ≤ 50 MB/year |
| **Coordinator ingest** with remote workers (commit + index, §19) | ≥ 1,000 new verified torrents/s sustained; grant latency p95 < 50 ms (LAN) |
| **Worker** (§19) | RSS ≤ 256 MB at defaults; ≤ 3 KB per torrent on the wire (median) |

**Size budget** (targets to verify in M0/M2 benchmarks, at a 30-file average):
- Canonical store + torrent index: **≤ 1.5 KB per torrent**.
- File index in "smart" mode (default; §8): **≤ 0.8 KB per torrent**. In "all files" mode it's about 40–60 B per file, which can double the total. The settings UI shows the projected size before you switch modes.
- Raw info-dict archive: **off by default.** If enabled, it stores the info dict **minus the `pieces` field**, at roughly +0.3–1 KB per torrent. A full info dict is dominated by `pieces`: 20 incompressible bytes per piece, often 10–60 KB per torrent, which would mean hundreds of GB at 10M torrents. `pieces` carries no searchable metadata, so it's never stored; we keep only the piece count and length.
- **Honest all-in figure: about 2.3 KB per torrent by default (≈ 23 GB per 10M torrents).** That's a target, not a promise, and the M0 benchmarks will confirm or revise it.
- **Allocation:** of the 1.5 KB, the canonical store (the whole SQLite file) gets **≤ 976 B** and the torrent index **≤ 560 B** (the runner's re-split for RX-1's trigrams, 2026-11-23, under owner-decisions §2.26; M0 had 1.0 KB and 0.5 KB). Within the store, file-tree blobs get **≤ 0.6 KB** mean. CI enforces both store figures with `size-report --gate` on 50k synthetic torrents. M0 measured, on 100k synthetic torrents averaging 31.3 files: **344 B** blob mean and **565 B** SQLite file per torrent (§16).

Steady-state memory **< 1 GB** at 10M torrents with default caches. **The limit counts Lodestar's own memory only** (`RssAnon` and `RssShmem`; owner, 2026-12-29, `docs/owner-decisions.md` §2.146). The library and index files that the system also keeps loaded, and takes back when other programs need the room, are measured and reported, not limited. A **low-resource mode** (for N100/ARM/HDD-backed Unraid boxes) turns off the trigram field and the file index and shrinks caches and merge threads. Its proposed limit, < 512 MB (plan RQ8), is counted the same way (the runner's reading).

**Cold-start reality (fresh crawler):** a rough expectation, to be measured in M1, is hundreds of thousands to a few million hashes harvested per day, of which only a minority yield metadata (many hashes are dead swarms). The index grows over weeks, not hours. The dashboard projects growth, and the first-run wizard sets this expectation and offers the **bitmagnet import** (M2) as a shortcut.

## 4. Topology

One process, one binary (`lodestar`), with one data directory. Internally it's a set of async services connected by bounded channels, so backpressure is natural and nothing polls. **Optional remote workers** (§19) run the same binary in worker mode on other machines and add crawling, fetching and processing capacity. This single process becomes the **coordinator** and keeps the database, index and UI.

```
             UDP :6881 (DHT, v4+v6)              TCP/uTP :6881 (peer wire)
                    │                                     ▲
 ┌──────────────────▼───────────────┐   infohash+peers    │
 │ dht: routing table, KRPC, BEP 5/ │──────────────────►┌─┴──────────────────────┐
 │ 32/42/51 harvest, passive listen │  (dedup: cuckoo   │ fetch: BEP 3/10/9      │
 │ BEP 33 scrape                    │   filter + LRU)   │ metadata exchange, v1/ │
 └──────────────────────────────────┘                   │ v2 hash verify         │
                                                        └──────────┬─────────────┘
                                            raw info dict (bytes)  │
 ┌─────────────────────────────────────────────────────────────────▼────────────┐
 │ enrich (rayon CPU pool): metainfo parse → file tree → categories/composition  │
 │ → release-name parser (name + dominant files) → content type → junk score     │
 │ → grouping keys/file signatures → (opt-in plugins: TMDB, MusicBrainz…)        │
 └───────────────┬──────────────────────────────────────────────────────────────┘
                 │ batches (≤500 ms / 1k rows)
 ┌───────────────▼──────────────┐   ┌──────────────────────────┐  ┌─────────────┐
 │ store: SQLite (WAL, single   │──►│ index: Tantivy torrent + │─►│ percolator  │─► SSE / alerts
 │ writer task), zstd-dict file │   │ file indexes, NRT commit │  │ saved search│
 │ blobs, hot-column mmap arrays│   └──────────────────────────┘  └─────────────┘
 └───────────────▲──────────────┘
                 │ swarm stats
 ┌───────────────┴──────────────┐   ┌──────────────────────────────────────────┐
 │ health: scheduler, UDP/HTTP  │   │ api (axum): REST /api/v1, SSE, Torznab,   │
 │ tracker scrape (BEP 15/48),  │   │ OpenAPI, /metrics, embedded SPA (Svelte)  │
 │ DHT scrape, decay schedule   │   └──────────────────────────────────────────┘
 └──────────────────────────────┘
```

Data dir layout: `data/lodestar.db` (SQLite), `data/index/torrents/`, `data/index/files/`, `data/hot/*.col` (hot-column snapshots), `data/dht/state.bin` (routing table + node IDs), `config.toml`.

## 5. DHT crawler

The Mainline DHT crawler is **source plugin #1**. Every other discovery source, importer and network tier plugs into the same plugin API and crawl scheduler (§18).

**CR-0 implementation (2026-10-25):** sample dispatch reserves bounded endpoint ownership and retains every unexpired cooldown. Each production start suppresses sampling for six hours plus query timeout; passive service and peer finding continue. Eight-byte transaction tokens never wrap in a process. Public outbound DHT and metadata endpoints share canonicalization and destination checks, with explicit local-fixture overrides. Socket-buffer grants and lookup/sampler ownership are observable. See [CR-0 decisions](decisions/2026-10-25-CR-0.md) for bounds, restart tradeoffs and exception semantics.

- **Stack:** tokio and our own zero-copy bencode/KRPC codec. Spike reuse of `librqbit` crates (dht, peer-protocol, bencode) in M1; adopt them only if they support BEP 51 traversal and high fan-out without forking.
- **BEPs:** 5 (DHT), 32 (IPv6), 42 (secure node IDs), 43 (read-only flag respected), **51 (`sample_infohashes`) as the primary, polite harvester**, 33 (DHT scrape bloom filters → seed/peer estimates).
- **Harvest strategies** (each toggleable, with metrics per strategy):
  1. BEP 51 traversal: walk the keyspace, sample infohashes and honour each node's `interval`.
  2. Passive: answer `get_peers`/`announce_peer` and record hashes. `announce_peer` comes with a live peer, so it's the fastest path to metadata.
  3. Active `get_peers` lookups to find peers for hashes that have no peer yet.
- **Virtual node IDs:** 1–16 BEP 42-compliant IDs on one socket to widen keyspace coverage (default 4). BEP 42 allows only **8 id prefixes per external IP**, so beyond that, coverage grows with **more public IPs**, i.e. remote workers on other networks or VPN exits (§19.1). Use "Low / Balanced / Aggressive" presets that cap packets/sec, bandwidth and concurrent fetches. Be a good DHT citizen by default.
- **Dedup:** a persistent "have" cuckoo filter (~1.5–2 bytes per stored hash), a time-rotated "seen" filter (see *Bounded memory* below), an in-flight set, and a failure LRU with exponential backoff (retry later when new peers appear).
- **Routing table** persisted on shutdown for a warm restart. Bootstrap from the standard routers plus the last-known good nodes.
- **Optional UPnP / NAT-PMP** port mapping (off in Docker by default, on for Windows). The dashboard shows whether the node is reachable.
- **External IP discovery** from the `ip` key in KRPC responses (BEP 42), so the virtual IDs stay valid behind NAT and VPNs.
- **Home-router protection:** DHT fan-out can exhaust consumer-router/NAT **conntrack tables** and knock the household offline. Defaults are conservative, there's a global outstanding-UDP-query cap, and the dashboard warns if the reply ratio collapses (a symptom of NAT saturation).
- **VPN-first deployment:** bind to a chosen interface/IP, an optional kill-switch (refuse to crawl unless bound to the VPN interface), and documented `network_mode: service:gluetun` + VPN port-forward setups. Many Unraid users will run it this way.
- **Rediscovery is a free liveness signal:** when a known hash shows up again in the DHT, bump `last_seen` (hot column, no disk write beyond the mmap) and raise its scrape priority. Swarm health then follows real activity instead of blind sweeps.
- **Proxying:** an outbound SOCKS5 option for peer-wire TCP. DHT UDP needs UDP ASSOCIATE, which most VPN SOCKS endpoints don't support, so DHT stays on the bound interface. In v1.x, evaluate an **embedded userspace WireGuard tunnel** (boringtun) so crawler traffic goes through the VPN while the UI/Torznab stay on the LAN, with no gluetun container needed (especially valuable on Windows).
- **Bounded memory:** the "seen" filter is time-rotated (two generations), so it can't grow without limit from the flood of dead hashes BEP 51 returns. A persistent "have" filter covers stored torrents. The pending-metadata queue is persisted (capped, priority-ordered) so restarts don't drop work.

## 6. Metadata fetch & capture ("grab everything")

- **Peer wire:** BEP 3 handshake with the extension bit → BEP 10 extended handshake → BEP 9 `ut_metadata` piece requests → SHA-1 verify (v1) / SHA-256 (v2 `btmh`). **TCP first (M1), uTP (BEP 29) in M7.** The UI shows the success rate so the uTP gain is measurable.
- **MSE/PE (Message Stream Encryption)** handshake with plaintext fallback. Many peers run "require encryption", and without MSE those fetches simply fail. This ships in M1, not later.
- Concurrency budget (default 400 sockets), per-IP limits, 8 s timeouts, and tries multiple peers per hash. Peers for a hash are refreshed via `get_peers` before retrying.
- **Peer finding beyond the DHT** (accelerator plugins, §18): when `get_peers` returns nobody, ask a few public UDP trackers for peers (BEP 15 announce, rate-limited, only when the DHT is empty). During a fetch, use **PEX (BEP 11)** to learn more peers from the one we're connected to. Both raise the metadata success rate, especially for keys from scrapes, dumps and Nostr.
  - **A tracker announce publishes our IP in that swarm's peer list.** That's what copyright monitors collect, so it changes the legal exposure the way the micro-piece prober does (§6). Tracker-announce peer finding is therefore **off by default**, behind a consent screen (class *Restricted*, §18.7), and always uses `event=stopped` semantics where trackers allow it. PEX only reads peers a connected peer sends us, so it stays on.
  - **Private keys never use public peer finding.** Keys flagged `private_source` (§18.7) are never sent to public DHT lookups, public tracker announces or PEX. BEP 27 forbids DHT and PEX for private torrents, and a lookup would leak the hash to strangers.
- **Hostile-input limits:** the metadata size cap is 16 MB, configurable, and anything larger is recorded as "oversize" with hash and size only. There are limits on bencode depth and list length, file count, and path length. Fuzzing (`cargo fuzz`) covers bencode, KRPC and the metainfo parser.
- **Encodings:** use `name.utf-8`/`path.utf-8` when present; otherwise detect legacy charsets (GBK, Big5, Shift-JIS, CP1251) with `chardetng` + `encoding_rs`. The raw bytes are kept so decoding can be redone.
- **v2/hybrid identity:** DHT announces v2 swarms under the *truncated* 32→20-byte hash. Both forms map to one torrent id, so hybrid torrents never appear twice.
- **Re-derivation without the raw dict:** the file-tree blob plus `torrent_extra` (unknown keys) plus the raw name/path bytes already allow every derived field to be recomputed when parsers improve. Archiving the info dict minus `pieces` is an opt-in setting with a size readout (§3). `pieces` is never stored.

**Captured per torrent:**
| Group | Fields |
|---|---|
| Identity | info_hash v1 (20 B), info_hash v2 (32 B, hybrid/v2), meta version, hybrid flag |
| Info dict | name (+ `name.utf-8`), piece length, piece count, total size, private flag, `source` field, any **unknown/extra keys** (e.g. `x_cross_seed`, `publisher`, `publisher-url`) kept as a small bencode blob, info-dict size |
| Files | path segments, size, BEP 47 attrs (padding/hidden/exec/symlink + target), per-file `pieces root` (v2 → exact file identity), file order |
| Derived | per-category count/bytes/percent, dominant category, largest file (name/size), directory depth, distinct extensions, padding ratio |
| Parsed release | title, alt titles, year, season/episode (ranges, absolute, date-based), resolution, source (REMUX/BluRay/WEB-DL…), video codec, bit depth, HDR/DV, audio codec + channels, languages, subtitles, edition, release group, container, pack/complete flag; music (artist/album/format/bitrate), software (version/platform/arch), books (author/format), games (platform/repack) |
| Classification | media category (`ContentType`, incl. **Adult** with `adult_kind`, §20.9) + confidence, junk score + reasons, grouping key, file-set signature |
| Time | discovered_at, metadata_at, first_peer_seen_at, last_seen_at (DHT activity), last_scraped_at — all at second precision, UTC. Plus an **`age_confidence`** flag: torrents first seen during the crawler's warm-up window (default the first 30 days) are marked "backfill". Their discovered date only means "when *we* first saw it", and date filters/UI say so. An **estimated release year** comes from the parser year or the `.torrent` creation date. A coarse **age hint** comes from tracker `completed` counts. Both are separate fields from discovered_at. |
| Swarm | seeders/leechers/completed (max & per tracker), **trackers_reporting count**, DHT seed/peer estimate (BEP 33), history (downsampled), trend |
| From `.torrent` imports only | announce list (count + URLs), creation date, created by, comment, url-list/web seeds |
| User | favorite, hidden, labels, notes, collections, "sent to client" timestamp |

**Ambiguous names are the core use case.** The release parser runs on the torrent name **and** on the dominant file(s) and top folder, and picks the most informative result as the *effective title*. For example, a torrent named `a8f3x.zip.part` whose files are `Show.Name.S02E05.2160p.WEB-DL.mkv` becomes searchable as that show. Both raw and effective titles are indexed and displayed.

**Junk/spam score** (0–100, with human-readable reasons): executables or `.lnk`/`.scr`/`.url` files in a media torrent, `password.txt`/"visit www…" lure files, a name that doesn't match the content, tiny "video" files, known malware filename patterns, padding-only torrents. Results above the threshold are hidden by default, with a "show N hidden" toggle and a "why" tooltip.

**Grouping/dedup:** the grouping key (normalized title + year + S/E) plus a MinHash over the major file sizes give "N other versions of this" clusters. There's also an **exact payload signature** (`payload_sig` u64 = hash of the sorted vector of non-padding file sizes) as a fast field, so "identical payload under a different name" is one term lookup (`sig:` / "Identical clones" panel). Exact per-file identity comes from a v2 `pieces root` **or the optional v1 per-file `md5sum`/`sha1`/`ed2k` keys** that some creators embed (captured whenever present).

**Structural fingerprints** (from the file tree alone, no content download): BDMV/`BDMV/STREAM` (Blu-ray), `VIDEO_TS` (DVD), cue+flac/ape (image rips), `.sfv`/`.par2` sets (scene/Usenet style), multi-part `.rNN`/`.partN.rar`, Steam depot/`*.vpk`, game repack layouts (`setup.exe` + `.bin` parts), `Sample/`/`Subs/`/`Proof/` folders, comic `.cbz` sets, photo sets (EXIF-style names). They feed content type, the junk score and `has:` filters.

**Ambiguity flag:** when the raw name is uninformative (hash-like, `New Folder (2)`, `Complete Season`, generic), the torrent gets `ambiguous=true`. The result records **how it was resolved** (dominant file / folder / structure / plugin) plus a confidence score. The UI shows the resolved title next to the raw name with a "resolved via …" tooltip, and power users can filter `ambiguous:yes`.

**Opt-in enrichment plugins** (off by default, rate-limited, cached; full ranked list and roadmap in §18.2–18.3): srrDB, the torrent cache (real `creation date` / `announce-list` for a hash), Wikidata, TMDB/TVDB, AniDB/AniList, MusicBrainz, PreDB, OpenLibrary, IGDB, Discogs, Steam, and debrid cache status. They add name hints, canonical titles, IDs, multilingual alternative titles and genres, each with provenance and confidence. They run through the same plugin API and scheduler (§18).

**Opt-in micro-piece prober (v1.x, off by default, explicit consent screen):** for torrents still ambiguous after file-tree analysis, request just the blocks covering a small text file (`.nfo`/`.diz`/`.sfv`/`.cue`, ≤ 64 KB). Scene NFOs often contain a full mediainfo dump and an IMDb ID. A second, separately consented tier fetches container headers: MKV EBML/Tracks, FLAC STREAMINFO, MP4 `moov` (only when it's at the file start). Caveats the consent screen must state plainly:
1. This **downloads content fragments and makes the crawler a swarm participant**, which changes the legal exposure in many jurisdictions. Never on by default; strongly advised only behind a VPN.
2. Peers rarely unchoke a non-seeding stranger, so expect a low success rate.
3. Block-level data can't be hash-verified without the whole piece, so probed facts are labelled **"unverified"** and down-weighted. Verification would need `pieces`, which is kept only in memory during the probe and never stored.

Text extracted from NFOs is indexed into an `nfo_text` field (boost ~2).

**Safety:** content filtering is a rule engine (§20): the always-on, editable **child-safety core**, rule packs on by default and reviewed in the wizard (owner §2.39), and your own rules and exceptions, with graduated actions (flag / demote / hide / quarantine / drop), live preview, review, and effect warnings with password confirmation for risky changes (no audit log). Hash lists are one kind of rule, and everything runs **before** storage.

## 7. Storage (SQLite = source of truth)

**Why SQLite:** a single file, zero ops, native on Windows, online backup API and fast reads. The write load (tens of torrents/s plus batched scrape updates) is trivial for one writer task with batched transactions. Tantivy indexes and hot columns can always be **rebuilt from SQLite** (`lodestar reindex`).

**Pragmas:** WAL, `synchronous=NORMAL`, `page_size=16384`, `mmap_size` sized to RAM, `auto_vacuum=INCREMENTAL`, STRICT tables. Reads go through a pool of read-only connections.

**Schema sketch** (integer surrogate `id` everywhere; the 20-byte hash appears only once). Ids are **monotonic and never reused** (`AUTOINCREMENT`). Hot-column slots, Tantivy docs and the percolator's "new docs = id > watermark" logic all depend on a deleted id never coming back with stale data. Plain SQLite rowids can be reused after deletes.
- `torrents(id INTEGER PK, info_hash BLOB UNIQUE, info_hash_v2 BLOB, name TEXT, name_raw BLOB, name_enc INT /*raw bytes + encoding id, only when the name isn't plain UTF-8*/, size INT, info_size INT, piece_len INT, piece_count INT, file_count INT, flags INT /*bitset: private,v2,hybrid,padding,symlinks,imported…*/, discovered_at INT, metadata_at INT, last_seen_at INT, content_type INT, junk_score INT, group_key INT, comp BLOB /*packed per-category count+bytes*/)`
- `torrent_parsed(torrent_id PK, parser_ver INT, data BLOB /*msgpack of parsed fields*/)`. The hot fields (year, resolution, …) are also flattened into the index.
- `torrent_files(torrent_id PK, codec INT, dict_id INT, data BLOB)`: **one compressed blob per torrent**, never one row per file (bitmagnet's per-file rows are its biggest table). Format: an interned directory table + entries `(parent varint, name, size varint, attrs, pieces_root?)`, then **zstd with a trained dictionary** (versioned dictionaries in `zstd_dicts`).
- `torrent_raw(torrent_id PK, data BLOB)`: the info dict minus `pieces` (opt-in, off by default).
- `torrent_extra(torrent_id PK, data BLOB)`: unknown info keys + `.torrent`-only fields.
- `swarm(torrent_id PK, seeders, leechers, completed, trackers_reporting, dht_seeds, dht_peers, last_scrape_at, next_scrape_at)` plus `swarm_trackers(torrent_id PK, data BLOB)` for the per-tracker detail, packed as `(tracker_id u16, s, l, c, at)` and only for torrents with non-zero results.
- `swarm_history(torrent_id PK, data BLOB)`: a **fixed-size ring buffer** per torrent (e.g. 14 daily + 26 weekly samples of seeders and leechers as `u16` ≈ 160 B), stored **only for torrents with a non-zero swarm or a user interest** (favorited/viewed/saved-search hit). A naive daily-row table would reach billions of rows within a year.
- **Sources and provenance (§18.5):** `torrents.sources` (u64 bitset) + `first_source` (u8); `sources` (plugin registry and state); `torrent_claims(torrent_id, source_id, data BLOB)`; `unverified_items(id, network, key, source_id, claims BLOB, first_at, last_at)` for keys with claims but no verified metadata yet. Overlay networks (§18.6) keep their own item tables but share the one monotonic id sequence.
- **Content filtering (§20.7):** `filter_rules`, `filter_overrides`, `filter_fixtures`, `filter_hits`, `tombstones`, `quarantine` (sealed names). There's no audit log of filtering changes (§20.11). These replace the M1 `blocklist` config files.
- `trackers`, `saved_searches`, `alerts`, `user_items` (fav/hidden/labels/notes), `collections`, `settings`, `zstd_dicts`, `schema_migrations`.

**Hot columns:** seeders, leechers, trackers, DHT estimate, last seen and flags (the swarm-suspect bit now, user flags from M5) are in-memory atomic arrays indexed by torrent id, so there are no locks between the scraper and searchers. They're snapshotted to `data/hot/*.col` on a clean shutdown (§16, M4 plan: not mmap'd, because the workspace forbids `unsafe`). Seeders/trackers use a sentinel for **"never scraped"**, so the UI shows "—" rather than a misleading 0. Swarm stats change constantly; putting them in Tantivy would force delete+reinsert of whole documents. Instead, search collectors read these arrays (a nanosecond lookup) for filtering, sorting and ranking. SQLite stays authoritative, and the arrays are rebuilt on startup if they are inconsistent.

**Insights rollups (reporting without touching raw data):** every number on Insights (§10.9) comes from small pre-aggregated tables. They're maintained incrementally by the pipeline, so reports never scan `torrents` or the search index.
- **Tables:**
  - `rollup_hour(hour INT, metric INT, dim INT, key INT, value INT, PRIMARY KEY(hour, metric, dim, key)) WITHOUT ROWID`: event-time counters and gauges. Examples: keys harvested by source, strategy, network and IP family; unique finds per source; scheduler shares and auto-balance moves; fetch outcomes; newly searchable by category, content type and resolution method; scrape results; searches, zero results and sends. Latency histograms are stored as log buckets (`key` = bucket).
  - `cohort_hour(cohort INT, stage INT, reason INT, count INT, PRIMARY KEY(cohort, stage, reason)) WITHOUT ROWID`: the discovery-cohort funnel. `stage` ∈ harvested / peer found / metadata fetched / stored / searchable, plus terminal loss `reason`s.
  - `rollup_day` / `cohort_day`: the same shapes at daily grain.
  - `events(at INT, kind INT, detail TEXT)`: trend annotations (restart, upgrade, config/intensity change, import, reindex, pause).
- **Cohort attribution:**
  - Each in-flight hash carries its `cohort` hour (u32) and harvest strategy (u8) in the pending-queue record (§5), so later fetch outcomes are credited to the right cohort.
  - Stored torrents derive their cohort from `discovered_at`.
  - A hash that leaves the queue without metadata is recorded once with its terminal loss reason, including **evicted** (dropped from the capped queue) and **gave up** (retry horizon passed with no peers).
  - **Harvested means new to us:** a hash enters a cohort only when it's neither stored (have-filter) nor already in flight. Rediscoveries of stored torrents only bump `last_seen` (§5).
- **Write path:**
  - Pipeline stages increment **in-memory per-hour accumulators** (lock-free counters, a few hundred keys).
  - The writer flushes them as `INSERT … ON CONFLICT DO UPDATE SET value = value + excluded.value` **inside its existing batched transaction**, at most every 5 s. If no batch has committed for 5 s while counters are dirty (cold start, a run of failed fetches, a paused fetcher with the DHT still harvesting), the writer commits a small counters-only transaction instead, so the flush cadence and the "stale" signal never depend on ingest.
  - There are no extra fsyncs or transactions; the per-torrent cost is a few counter increments.
  - **Searchable time without a per-torrent column:** the index commits in id order under the shared watermark (§8), so recording the highest id made searchable each hour is enough: `index_watermark_hour(hour INT PRIMARY KEY, last_id INT)`, about 9k rows a year. A torrent's searchable hour is the first hour whose `last_id` ≥ its id. A background rebuild (§8) doesn't touch it, because the old index keeps serving.
  - A crash loses at most ~5 s of pre-storage (Discover/Fetch) counts. Stored counts (from `torrents`) and searchable counts (from `torrents` joined to `index_watermark_hour`) can be recomputed exactly, at hourly grain, with `lodestar rollup --repair`. It also runs automatically after an unclean shutdown.
- **Compaction:** hourly rows older than 30 days are folded into daily rows by a nightly job, in short chunked transactions (no long read transactions, so the WAL checkpoint is never starved). Expected size: **≤ 50 MB/year** (hundreds of keys per hour).
- **Read path:** the Insights queries are indexed range scans over the rollup tables (**≤ 50 ms p95**, independent of corpus size), cached per (query, last flush). Heavy exports run as background jobs that stream in chunks with I/O throttling and report progress.

**Retention policies** (settings UI, each with a size preview): drop junk ≥ X, drop torrents never seen in N days with 0 seeders, drop categories, cap file-index coverage. Run with incremental vacuum.

## 8. Search engine (Tantivy)

**Torrent index** (one doc per torrent; only `name` is stored, and all other display data comes from SQLite by id; `hash:` is resolved by SQLite too, so the index holds no info hashes since schema v10; the current schema is v11):
- Text: `name` (positions, boost 3, also **stored** in the LZ4 docstore, which holds nothing else, for regex verification and snippets without SQLite round-trips), `title` (the effective title and each alternative title, positions; a word found there adds a boost of 2 on top of the name's 3 in phase 2), `title_stem` (light stems of the title words, each once, words only, for the plurals fallback), `path_tokens` (each distinct directory name once, then every file name; **words only, without positions**, boost 1. Phrase/NEAR within one file name runs on the file index, whose `name` keeps positions. Positions here measured 372 B per torrent, over the whole index budget; see §16), `name_trigram` (for substring/infix and the regex prefilter; turned off in low-resource mode).
- Keyword/fast fields: `ext[]`, `flag[]`, and `tag[]`, one field of `key:value` terms for `type`, `res`, `hdr`, `codec`, `audio`, `lang`, `group`, `has` and `resolved` (§16).
- Multi-valued numbers in the inverted index: `year`, `season`, `episode` (every number of a span, so `s:2` finds an `S01-S03` pack).
- Numeric fast fields: `size` and `file_count` (and `filter_size` and `filter_files`, the content files' total and count, only where they differ: a filter rule's own `size:` and `files:` read them), `largest_file`, `piece_len`, `junk`, `cat_{count,bytes}_{video,audio,image,document,ebook,archive,disc,software,subtitle,other}` (percentages, written only when non-zero), and later `depth` and `group_key`.
- Dates: `discovered_at`, `metadata_at`.
- From hot columns (not indexed): `seeders`, `leechers`, `trackers`, `last_seen`, user flags.

**File index** (one doc per file; modes: *off* / **smart (default)** / *all*. Smart indexes every file in torrents with ≤ 1,000 files, plus files ≥ 5 MB or in a non-"other" category in larger packs. What counts as padding (the classifier's one rule) and `.nfo`/`.txt`/thumbs junk in big packs are skipped; every other file is content and is indexed, BEP 47 hidden files included (schema v10, X-index-bytes). Torrent-level `path_tokens` still covers everything that's skipped.) `torrent_id` (indexed, fast), `index` (the file's position, fast), `name` (positions), `dir_tokens`, `ext`, `size` (fast); `category` and `pieces_root` arrive with "same file" (M7). A file-level clause (`file:(…)`) runs here and produces the set of torrent ids with a matching file, cached per segment, which filters the torrent query. Each hit returns **"matched files"** for the UI. The API lists at most 20 of their positions (`matched_files`) and gives the exact number of indexed files that match as `matched_file_count`, so "Matched in N files" is right however many are listed. The off and all modes arrive with the settings UI; M3 builds smart (§16).

**Tokenizer chain** (the most important quality lever): split on whitespace, `. _ - [ ] ( ) { } + ,` and camelCase/digit boundaries while **also emitting compound tokens** (`S01E02`, `x265`, `5.1`, `DD+`, `WEB-DL`, `24-96`). Then lowercase → ASCII/diacritic folding → CJK segmentation (Lindera/jieba, matching Lodestar's zh support). There's no stemming on names; a light English stemmer (plurals and possessives, §16) runs on a parallel `title_stem` field for "plurals and suffixes" matching (Lodestar's tier 2). It's a **fallback**: when a query finds fewer than 10 torrents, each word may also match by its stem in the title, and stem-only matches rank after exact ones.

**Query language** (hand-written parser → AST → Tantivy query; the AST JSON is shared with the UI builder for lossless round-tripping):
```
dark knight                      all terms (AND), ranked
"dark knight"                    phrase          dark NEAR/5 knight   proximity
batman | joker   batman OR joker (a | b) AND c   -cam  NOT cam        grouping & negation
comput*   ~knigth (fuzzy, edit distance 1–2)    /S0[1-9]E\d+/ (regex on full name)
name:  title:  file:  path:  group:  lang:       field scoping
ext:mkv,mp4   type:movie,tv,music,software,…    cat:video>=80%   cat:software=0   bytes:video>90%
size:>4GB  size:700MB..1.5GB   files:>=10   largest:>2GB  piece:16MB
res:2160p  hdr:dv  codec:x265  audio:atmos  year:2019..2021  s:2 e:5
seeders:>=5  trackers:>=3  dht:>100  junk:<20  private:no  v2:yes
discovered:<7d  discovered:2026-01-01..2026-03-31  seen:<24h  time:22:00..02:00 (time-of-day, user TZ)
file:(ext:flac size:>50MB)      a file matching ALL inner clauses
has:nfo  has:subs  has:cue  has:sample  has:sfv   structural presence filters
ambiguous:yes   resolved:files,folder,structure,plugin   sig:7a9f3c12 (identical payload)
!ext:exe (alias of -ext:exe)   age:<6h (alias of discovered:<6h)
hash:abc123…  (or a bare 40-hex / magnet link pasted into the box)
```
Units and relative dates are parsed. Unknown fields trigger a helpful error, not a silent ignore. Regex compiles to a trigram prefilter (the Google Code Search / zoekt technique) and then verifies against the name, with a hard time budget.

**Ranking** is two-phase. Phase 1 is BM25 on the combined name-and-paths field, giving the top candidates (a window of 200; §16 explains why it isn't block-max WAND over ~1,000). Phase 2 re-ranks those candidates with the full feature set, which avoids scoring every match just to apply seeder and freshness priors. Paging past the window fetches the next phase-1 window and re-ranks it, so order is exact within each window and approximate only at window boundaries. The features: a phrase/proximity bonus, an exact-name bonus, and a parsed-title match bonus (title hits always outrank file-only hits via a capped file contribution, as Lodestar intended). It's then multiplied by quality priors: `log(1+seeders)`, a freshness decay, a junk penalty and a trackers-reporting nudge. A **swarm-consistency check** also feeds the junk score: one tracker reporting tens of thousands of seeders while the DHT estimate and every other tracker show ~0 is a classic fake-seeding signature, so it's penalized and labelled. All weights live in config, and `?explain=1` returns a per-result score breakdown. A **relevance judgment suite** (query → expected top-k) with an NDCG gate in CI keeps tuning honest.

**Results, facets and features:**
- **Counts:** exact up to 100k matches, then "≈ 2.4M" via segment-level estimation, and exact on demand. Since 2026-12-28 a search's own total is exact beyond 100k too, because the pass that finds its page counts every match (`docs/decisions/2026-12-28-X-search-one-pass.md`); counts without a page still estimate.
- **Facets** (terms on ext/category/type/resolution/lang/group, histograms on size/discovered/year, range buckets for seeders/trackers) are a **separate request** fired in parallel. Results render first, and facets fill in, typically within ~100 ms. Above 1M matches, facets are computed on a uniform sample and labelled "≈".
- **Result cache:** an LRU keyed by (normalized AST, index generation). Filter-only "browse" queries and the global facet counts are cached and reused until the next commit that affects them.
- **Cancellation:** cold file-clause compilation checks the request token before work, between segments and every 4,096 scanned documents, with checks before/after sorting; cancellation and budget expiry propagate through leases and facet recompilation. The server also checks a cancel token between segments, and the client aborts stale requests while you type (debounced ~120 ms), so fast typing never queues work.
- **File-ID cache:** file-clause/segment results have an independent 8 MiB estimated retained-allocation budget and a 4,096-entry ceiling, with least-recently-used eviction and oversized-entry bypass. Active query/lease allocations are outside that cache limit ([search decision](decisions/2026-10-26-soak-search.md)).
- **Stable pagination:** a cursor carries a **searcher lease id**, so later pages read the same index snapshot (leases expire after 10 min). NRT commits therefore can't cause duplicate or missing rows while you scroll.
- Sorts: relevance, discovered, seen, size, files, seeders, trackers, plus a secondary sort key. A sort on a hot column (e.g. seeders) for a very broad query does a full fast scan (~5–20 ns/doc), which is covered by the benchmark gates.
- Collapse-by-group option ("show best version, +N others"). The count reports both groups and torrents.
- **Index evolution:** each index directory is versioned (`index/v{schema}-t{tokenizer}`). A parser or classifier change re-derives the stored enrichment and reindexes the affected documents in place through `reindex_log` (§16). A schema or tokenizer change triggers a **background rebuild into a new directory** while the old one keeps serving, then an atomic swap, with progress shown in the dashboard. There's never downtime for a reindex.
- Suggest/typeahead comes from the term dictionaries and the parsed-title FST. "Did you mean" uses fuzzy terms.
- **Saved searches → alerts:** on each NRT commit, each saved query runs against **only the new doc range** (cheap percolation). Notifications go to the UI (SSE), webhook, ntfy, Discord, email, or an RSS feed per saved search.
- **Indexing:** one `IndexWriter` per index (torrent + file) with a 256 MB heap each; commit every 2 s or 5k docs; a log-merge policy tuned for many small commits; reader reload on commit. Both indexes commit under the same id watermark, recorded in SQLite after both succeed. A crash between the two commits is caught up idempotently from that watermark, so `file:(…)` never sees a torrent the torrent index lacks.

## 9. API

axum, JSON. `/api/v1`: `search` (GET with q + params, or POST with AST), `suggest`, `facets`, `torrents/{hash}` (detail + first 500 files), `torrents/{hash}/files?cursor=`, `torrents/{hash}/siblings`, `files/search`, `stats`, `crawler` (status/pause/intensity), `sources` (list, enable/disable, priority/agents/schedule/egress, consent, purge, health), `jobs` (importer progress, pause/resume), `insights/overview?range=&compare=`, `insights/{stage}?range=&reason=`, `insights/events`, `insights/export.csv?panel=`, `digest` (settings + preview), `filters` (rules CRUD, preview, warning, test, shadow, packs, review queue, release; §20.7), `classify` (corrections: Not adult / Is adult, Not junk), `trackers`, `saved-searches`, `alerts`, `collections`, `user-items`, `settings`, `import` (.torrent upload/folder watch), `export` (CSV/JSON/magnet list). It also serves `/events` (SSE: new torrents, crawler stats, alerts, and `insights` deltas every 30 s), `/torznab/api` (for Prowlarr/Sonarr/Radarr), `/metrics` (Prometheus), `/healthz`, `/openapi.json` (utoipa), and RSS per saved search.

The tracker list ships with a curated default. It can optionally **auto-refresh** from the community lists `ngosang/trackerslist` and `XIU2/TrackersListCollection` (an opt-in external fetch, merged, then health-checked before use).

Magnet links can **append the best-scoring trackers** from scrape data (toggle), which noticeably improves magnet start-up time. Download-client integrations: qBittorrent, Transmission, Deluge, rTorrent/ruTorrent, Aria2 (one-click send and bulk send).

## 10. UI plan (Svelte 5): the owner's decisions first, `ui-design-skills` for the gaps

### 10.0 Authority and decisions
- **Order of authority** (owner, 2026-10-22; `docs/owner-decisions.md`):
  1. the owner's decisions and this UI plan, which applies `dvortsis/skills/ui-design-skills` (15 skills) as the owner asked when it was written;
  2. the skills, only for what the plan leaves open, in their own precedence: explicit user requirements → accessibility/correctness → coherent existing product language (Lodestar) where no skill owns the decision → skill defaults → `minimalist-visual-style`.

  A skill default never overrides a decision made here.
- **Explicit user decisions:** **Svelte 5**, and the **smallest, fastest UI** is the top UI priority. Skills written for React/Tremor are applied **by concept and spirit**. In particular, `data-visualization-design` keeps its data contracts, single formatter per metric, state handling, accessible alternatives, performance rules and validation hooks, but Tremor components are replaced by tiny in-house Svelte SVG chart primitives plus uPlot (lazy-loaded) for time series. `application-interface-design`'s Tailwind + daisyUI guidance applies literally, because daisyUI is CSS-only and framework-agnostic.
- **The reader.** The UI is written for the same person as the user guide (`docs/owner-decisions.md` §2.14; applied to the UI by the runner under owner-queue item 17.1, delegated by `docs/owner-decisions.md` §2.69, UI review D1):
  - **Who they are:** someone who can install an app from the Unraid app store, follow a guide, use a torrent client and paste a magnet link. They half-know port forwarding, VPNs and what a tracker is. They don't know the DHT, the query language or Lodestar's own terms, and they don't know why a number has "≈" in front of it.
  - **What they want:** to find a thing, get it into their client, and know that Lodestar is working and safe.
  - **Plain words first, syntax second.** Every everyday task can be done with typed words and clicks. The query language, field codes and single-key shortcuts are the expert layer on top. They are never the only way to do something.
  - **Essentials first, detail on request.** Each screen leads with what this reader needs. Expert facts and controls sit one click away, under "More filters", "Technical details", "Advanced" or "Details". Nothing is removed for experts.
  - **Explain in place.** A Lodestar term or sign ("junk", "unverified", "≈", "GiB") is explained where it appears, and every screen links to its help (§10.14.1).
  - **The safe choice is the one shown** (owner decision §2.14). Every choice shows its recommended, safe answer, and an unsafe option is named plainly, with the alternative.
  - Where a later section names an audience (§10.9, §10.10), it means this reader first and an expert second.
- **Who owns which decision:**

| Subject | Owning skill | Section |
|---|---|---|
| Spacing, density | `layout-spacing` | 10.2 |
| Grid, regions, alignment | `layout-grids` | 10.2, 10.4 |
| Breakpoints, adaptation | `responsive-layout` | 10.15 |
| Fonts, scale, numerals | `typography-ui` | 10.2 |
| Radii, borders, heights, hit targets | `component-geometry` | 10.2 |
| Icons | `iconography-ui` | 10.2 |
| Motion | `motion-ui` | 10.2 |
| Navigation, forms, tables, dialogs, drawers, states | `application-interface-design` | 10.3–10.11 |
| Chart choice and chart craft | `analytics-chart-selection` | 10.5, 10.9, 10.12 |
| Insights (process-story dashboard) narrative and interactions | `dashboard-storytelling` | 10.9 |
| Chart implementation (by spirit) | `data-visualization-design` | 10.1, 10.12 |
| Numeric correctness of facets, KPIs and charts | `analytics-validation` | 10.17 |
| Onboarding explainer | `infographic-design` (spirit; no AntV dependency) | 10.10 |
| Aesthetic | `minimalist-visual-style` | below |
| Final QA | `design-review` | 10.17 |
| Colour and themes | user-owned (Riverstone + collection); contrast rules from `design-review`/`application-interface-design` | 10.18 |
| Brand assets and illustration use | user-supplied pack; usage limited by `minimalist-visual-style`, `application-interface-design`, `responsive-layout`, `motion-ui` | 10.19 |

- **Aesthetic: `minimalist-visual-style` (confirmed).** The illustrated mascot scenes are **brand expression**, which the skill allows. They're limited to full-page, empty, onboarding and error states (§10.19) and never used as decoration on working surfaces. This is effectively a new product, and Lodestar's language included things the skills prohibit: an ambient particle background (`BgEffect`, `UI_BACKGROUND_ANIMATION`) and decorative effects. The result is flat, quiet surfaces, editorial hierarchy carried by type and whitespace, no gradients, no glow or glass, and no emoji in the interface (Lodestar's emoji-style file-type SVGs are replaced by Phosphor icons). **Kept from Lodestar's language:** the composition bar and its fixed category→colour mapping, and the dense expandable result rows.
- **Colour is user-owned** (every skill). **Decided: "Riverstone" is the default and official palette**, with a **large selectable theme collection in light and dark** (§10.18). Every theme uses the same schema as Riverstone (`background`, `surface`, `text`, `primary`, `accent`, 6 `categorical`). A build-time theme compiler derives every other token and enforces the contrast gates.

### 10.1 Stack and performance budget (smallest/fastest first)
- **Stack:**
  - SvelteKit 2 + Svelte 5 runes, `adapter-static` SPA (`ssr = false`), embedded in the binary and precompressed with brotli.
  - Tailwind v4 + daisyUI 5 (CSS-only, purged to the classes actually used).
  - **Bits UI** (headless; imported per component) for Dialog, Popover, Tooltip, Select, Combobox, Slider, Tabs, Toggle Group and Menu.
  - `@tanstack/svelte-virtual` for the results list, file tree and tables.
  - Phosphor icons compiled at build time to inline SVG (`unplugin-icons`), so there's no icon runtime.
  - In-house SVG chart primitives (target ≤ 6 KB), plus **uPlot** (~20 KB gzipped) lazy-loaded only on the Insights pages and the swarm-history panel.
  - No date library (`Intl.DateTimeFormat`/`RelativeTimeFormat`), and compile-time i18n (paraglide-js, tree-shaken) for en + zh.
- **Budgets (gzipped, CI-gated with `size-limit` and Lighthouse CI):**

| Item | Budget |
|---|---|
| Search route JS (initial) | ≤ 45 KB |
| CSS | ≤ 20 KB |
| Fonts on first paint (Atkinson Hyperlegible Next variable, Latin subset) | ≤ 35 KB |
| **Total first load** | **≤ 100 KB** |
| Detail-drawer chunk | ≤ 15 KB |
| Insights chunk (incl. uPlot) | ≤ 45 KB |
| LCP | < 1.0 s on a LAN; < 2.5 s on a mid-tier phone over 4G |
| INP / CLS | < 100 ms / < 0.02 |
| Scrolling a 10k-row virtual list | 60 fps |

- **Techniques:**
  - Search-as-you-type is debounced 120 ms; `AbortController` cancels stale requests, and the server also checks a cancel token.
  - Rows have fixed heights per density, so virtualization never needs to measure them.
  - Torrent details are prefetched on hover/focus or j/k after 150 ms idle.
  - File trees with more than 2k files are built in a **Web Worker**. Lodestar built them on the main thread.
  - SSE inserts are batched per animation frame.
  - Offscreen drawer sections use `content-visibility: auto`.
  - Animation uses transform/opacity only (§10.2).
  - Asset filenames are content-hashed and served with immutable caching.
  - The query AST and its validation come from the server (`/api/v1/parse`) so the Rust parser stays the single source of truth. The client carries only a tiny tokenizer for syntax highlighting, not a WASM copy of the parser.

### 10.2 Foundations (design tokens)
- **Spacing (`layout-spacing`):**
  - Tailwind spacing tokens = the skill ramp `0, 2, 4, 6, 8, 10, 12, 16, 20, 24, 28, 32, 36, 40, 48, 52, 56`.
  - Inside a component: 4–12. Repeated patterns (row internals, facet groups): 8–16. Separation between layout regions: 24–48.
  - The query bar gets the roomiest surround because it's the focal point. Result rows and facets stay locally dense. Groups are separated by whitespace before borders are considered.
  - **Density modes** change component spacing only:
    - *Compact:* 36 px single-line rows.
    - *Comfortable* (default): 64 px two-line rows.
    - *Cards:* fixed height per breakpoint, for visual browsing.
- **Grid (`layout-grids`):**
  - The app shell is an **asymmetric column layout**: a fixed 264 px facet rail, a fluid results column (min 560 px), and a 480–640 px detail drawer (resizable, width persisted). Results get the most space because they matter most.
  - Settings, help and syntax pages use a **manuscript** column (max 720 px; prose ≤ 70 ch).
  - Insights uses a **modular 12-column** grid with unequal spans (§10.9.6).
  - Result-row columns share edges with the table-mode header, and numeric columns are right-aligned.
- **Typography (decided by you, overriding `typography-ui`'s font list as its precedence allows):**
  - **UI: Atkinson Hyperlegible Next** (Braille Institute, SIL OFL), variable weight. It's self-hosted as a woff2 Latin subset (≤ 35 KB, fetched at the first layout of text, not preloaded: a preload cost about 0.7 s of simulated LCP); a Latin-Extended subset loads on demand. Fallback: `"Atkinson Fallback"` (a local Arial / Liberation Sans / Helvetica scaled to be a little larger than Atkinson, so the font swap can only shrink text and never becomes a later LCP candidate), then `system-ui, sans-serif`. CJK falls back to system fonts (`"PingFang SC", "Microsoft YaHei", "Noto Sans CJK SC"`; installed family names, which CSS must match exactly).
  - **Mono: Atkinson Hyperlegible Mono** (OFL). Lazy-loaded, ≤ 25 KB subset, used for hashes, file paths, query field tokens, the info-dict viewer and keyboard shortcuts. Fallback: `ui-monospace, monospace`.
  - Its hyperlegible letterforms (distinct I/l/1, O/0) suit hash and path reading. Use `font-variant-numeric: tabular-nums` (verified against the font's features in M5).
  - No serif in the app chrome. The logo lockups keep their own wordmark artwork.
  - Scale (6 steps, size/line-height in px):

    | Step | Size/line | Use |
    |---|---|---|
    | caption | 12/16 | badges, meta |
    | small | 13/18 | row metadata, facet labels |
    | body | 14/20 | default UI text |
    | body-lg | 16/24 | query input, drawer subtitles |
    | title | 20/26 | drawer and section headings |
    | display | 28/32, −0.02em | page headings, KPI values |

  - Weights 400/500/600 only. **Tabular numerals** for sizes, counts, seeders, trackers and times.
- **Geometry (`component-geometry`):**
  - Radii **16** for dialogs, sheets and the drawer edge; **12** for cards, banners, toasts and panels; **8** for buttons, inputs, the query bar and segmented controls; **4** for tags, badges, chips and composition-bar end caps. No pill shapes on containers or primary buttons.
  - Borders are 1 px using the `base-300` token, and only where whitespace isn't enough.
  - Control heights are 32 px (dense desktop toolbars and facets) and 40 px (default). Under `pointer: coarse`, every target grows to **≥ 44 × 44**.
  - Buttons keep their width while loading.
  - Defined once in the daisyUI theme (`--radius-box: 12px`, `--radius-field: 8px`, `--radius-selector: 4px`) plus a single override for dialog/drawer = 16, never repeated in page code.
- **Icons (`iconography-ui`):**
  - **Phosphor Bold**, with Fill only for selected/on states (favorite, active filter). Roughly 40 icons.
  - 16 px in rows, 20 px in the toolbar and navigation.
  - Icon-only buttons get an `aria-label` and a tooltip; decorative icons are `aria-hidden`.
  - Each file category has an icon, always paired with a text label where its meaning matters.
- **Motion (`motion-ui`):**
  - Hover/focus/press: 150 ms. Tooltips and popovers: 150 ms in (ease-out), 100 ms out (ease-in).
  - Drawer/sheet: **300 ms ease-out in, 200 ms ease-in out**, transform only.
  - New-results banner: 200 ms. Press feedback: `scale(0.98)`.
  - **Results and facet updates swap instantly with no animation.** Filter changes never re-animate the page.
  - The only staggered reveal is on Discover's first load (80 ms steps, at most 8 items, nothing critical withheld).
  - `prefers-reduced-motion` → immediate changes (opacity crossfades ≤ 100 ms at most).
  - No ambient or decorative motion.
- **Colour use:** status is always shown as **icon + text**, never colour alone. The category-group→slot mapping (§10.18) is identical in the composition bar, facets, legends and charts. AA contrast (4.5:1 text, 3:1 UI boundaries and data marks) is enforced per theme by the theme compiler and re-verified by axe in CI.

### 10.3 Information architecture and navigation
- **Five stable top-level destinations:** **Search** (home), **Discover**, **Alerts**, **Insights**, **Settings**.
  - **Search's empty state is the home page** (UI review D11). It answers the §10.0 reader's first questions with one line each: what's new, what their alerts found, and whether Lodestar is working (§10.4, States). Discover and Insights keep their places in the navigation, but a new user is never sent to them first.
  - The top bar holds the wordmark, navigation, a global status pill ("Crawling · 1.2k/h", icon + text, linking to Insights) and the command-palette trigger.
  - The current location is marked with an underline and `aria-current`.
  - An overflow menu holds Import, Backup, Logs (§10.10.12), Syntax guide, Help (§10.14.1) and About.
- **The URL is the state:**
  - `/search?q=…&sort=…&density=…&group=…`
  - `/t/{hash}` opens the detail as a drawer when coming from Search, or as a full page from a direct link.
  - `/compare?h=a,b,c`, `/discover`, `/alerts/{id}`, `/insights?range=7d&compare=1`, `/insights/{stage}`, `/settings/{section}`
- Narrow widths: navigation collapses into a menu button. Search stays first-class, and the status pill becomes icon-only, keeping its accessible text.

### 10.4 Search screen
The primary purpose is finding the right torrent; the dominant action is grab (copy magnet or send to client).

**Words and clicks first** (§10.0; UI review D2, accepted under owner-queue item 17.2, delegated by `docs/owner-decisions.md` §2.69). The screen is ordered by what the §10.0 reader meets:
1. words they type;
2. filters they click;
3. natural phrasing, the bridge from words to filters;
4. the query language, the expert layer.

All four share **one state, the AST**, so whatever was used, the active-filter strip reads it back in words and the query bar reads it back in syntax.

- **Layout (xx-large):** the query bar and active-filter strip run across the top. Below them, three regions: the facet rail, the results toolbar + list, and the detail drawer.
- **Query bar:**
  - 48 px tall, 16 px text, radius 8. The placeholder is a plain-words example ("Search names and files, such as nature documentary 1080p"), not syntax.
  - **Words:** plain words search torrent names and file names. Nothing else is needed to find something.
  - **Natural phrasing, the bridge:**
    - The "Natural phrasing" action converts text like "4k movies from 2020 over 10gb" into filter chips (type, year, size), previewed before they're applied.
    - It's a visible, labelled button beside the bar, not a control that appears only on focus or hover.
    - When the text reads as natural phrasing and plain search finds little, the chips are offered unasked, with **Apply**.
    - Single recognized tokens such as `2160p` are offered the same way, as chips in words ("Resolution: 2160p").
  - **Syntax, the expert layer:**
    - Syntax tokens are distinguished by **weight + mono font + colour** (field names, operators, quoted phrases, ranges).
    - Parse errors get an underline **and** a text message underneath that says what to change.
    - **Autocomplete** (combobox/listbox pattern): fields, values with counts (from the term dictionaries), units, alerts and recent queries. Tab accepts. Fields show their plain label from the field-label formatter (`web/src/lib/format/`, X-labels), with the field code as secondary text.
    - The **Builder** toggle opens an inline row builder (field / operator / value) that round-trips with the text through the server AST. Its fields also show the formatter's labels first, codes second.
    - A "Syntax" link opens the cheat-sheet popover.
- **Active-filter strip:** one removable chip per structured clause, labelled in words by the field-label formatter ("Resolution: 2160p", "Size: 10 GB or more"), plus "Clear all". The strip always explains why the results look the way they do.
- **Facet rail (clicks; global scope, applies to results):**
  - Counts are **disjunctive**: each facet's counts ignore its own selection, so you can multi-select. They're labelled "≈" when sampled.
  - **Default groups, in the order people filter by** (UI review D3 and U10):
    - Type
    - Resolution
    - Size: a log-binned histogram with brush; bins are explicit and labelled.
    - Seeders: presets ≥ 1 / ≥ 5 / ≥ 50, plus an "Include never-scraped" toggle. The presets work as plain clauses even while counts aren't available.
    - Language
    - Year
    - Discovered: a binned histogram with brush, plus presets 24 h / 7 d / 30 d / 1 y / Custom. Custom has typed From and To dates as well as the brush. A "Backfill" marker explains early-crawl dates.
  - **Junk** stays at the foot of the rail as a count, not a group: "N hidden · Show".
  - **"More filters":** **Source**, **Verified** (unverified hidden by default), Extension (top 8 plus "Show more" with search), Trackers reporting, Release group, Codecs, HDR, Season/Episode, File count, Largest file, Composition thresholds (with a count-or-bytes **parameter**), Private, v2, Has NFO / subtitles / cue, Ambiguous, Imported/backfill, In library, **Network** (default `bt` only), **Official** (§18), **Adult** subtypes (shown only when "Show adult content" is on, §20.9), **Hidden by filters** (§20.3).
  - A selected value is shown four ways: checked box, medium weight, value text and a chip in the strip.
- **Results toolbar (parameters, deliberately separate from filters):** result count ("1,284 results" or "≈ 2.4M results"), sort, "Group versions" toggle, density control, select mode, **Create alert** (§10.8), Export. All of it persists in the URL.
- **Result row (Comfortable), in two tiers** (UI review D4 and U11): the facts that help a choice are always on the row; the technical facts are a click away.
  1. **Title line:** the effective title with highlighted terms. The raw name appears as a mono subline when it differs, with "resolved via files" (or folder/structure/plugin).
  2. **Facts line (choice facts):**
     - up to 5 parsed badges (4 px tags);
     - the **composition bar** (64–120 px) with dominant-share text such as "82% video";
     - size (GiB, tabular);
     - files;
     - availability as one fact in words and number ("512 seeders"; "—" if never scraped, read out as "Never scraped"; the scrape age shows on focus/hover and in the drawer);
     - discovered (relative);
     - an "In library" badge.
  3. A **"Matched in files: …/S01E03.mkv"** line when the match came from file names.
  4. **Row actions:** Copy magnet (icon + label in Comfortable), Send, More. They show on hover/focus and **always on touch**. No information is hover-only: every value is text in the row or drawer.
  - **Technical facts** (leechers, trackers reporting "4 / 20", the backfill marker, v2 and hybrid) are not on the Comfortable row. They are columns in Table mode and facts in the drawer (§10.5).
- **Table mode:**
  - A real `<table>` with a sticky header, sortable columns, a column chooser and saved views.
  - Numbers are right-aligned with explicit units.
  - Horizontal scrolling is contained within the table at narrow widths.
- **Selection and bulk actions:** `x` or a checkbox selects rows. A bulk bar offers Copy magnets, Send, Export, and Compare (2–5 selected).
- **States** (each designed separately, per `application-interface-design`):

| State | Treatment |
|---|---|
| Empty (no query) | The home page (§10.3), one line each: whether Lodestar is working, in words ("Lodestar is working · 1,240 new in the last hour", or what needs attention, linking to it); what's new since the last visit (linking to Discover); alerts with new matches; recent searches. Two plain-words examples, one of them natural phrasing ("nature documentary 1080p", "4k movies from 2020 over 10gb"), and a quiet "Syntax guide" link. Next step: focus the search box. |
| First load | 8 skeleton rows at their final heights |
| Refining | Previous results stay. A top progress hairline and `aria-busy`, but no skeleton flash for anything under 300 ms. |
| No results | Zero-result recovery from per-clause counts ("Removing `trackers:>=3` gives 1,240"), plus "Clear all filters". When the text looks like a filter written slightly wrong (`seeders>5`), the corrected clause is offered as a one-click fix ("Did you mean `seeders:>5`?"), and natural phrasing's chips are offered too. The advice never says "try fewer words" when the user typed a filter. |
| Error | Inline banner (what happened + Retry). The last results stay visible. |
| Partial | "≈" counts and sampled facets are labelled as such |
| Index rebuilding | Banner with progress; the old index keeps serving |
| Cold start | "The index is still growing — 84,210 torrents, +2.1k/h. Older content appears over time." with a link to the bitmagnet import |
| Live | "12 new results · Show" banner. The list never reorders under you, and a throttled polite `aria-live` announces it. |

### 10.5 Torrent detail (drawer; full page at `/t/{hash}`)
- **Drawer behaviour:**
  - A drawer, not a modal, because it keeps the list visible.
  - Focus moves to the title. Esc closes it and returns focus to the row. j/k keep moving through results and update the drawer.
  - Resizable, with the width persisted.
- **Header:**
  - Effective title (20 px) and raw name (mono 13).
  - **One primary action:** "Send to qBittorrent" if a client is configured, otherwise "Copy magnet".
  - Secondary actions sit in a menu: Favorite, Hide, Labels, Open full page, Fix parse.
- **Sections in story order** (below-the-fold sections are lazy):
  1. **Summary facts:** size, files, discovered, last seen, seeders/leechers with scrape age, trackers reporting (n of m checked), "First seen during backfill" when it applies, piece size, private, v2 and hybrid, and junk score with its reasons.
  2. **Contents:**
     - The **composition** is shown as a **sorted horizontal bar list** with category, files, bytes and %. This replaces the donut from draft 1: `analytics-chart-selection` says to avoid donuts beyond a few parts and to prefer sorted bars for exact comparison.
     - The **file tree**: virtualized ARIA tree with folder sizes, a filter box, matched files highlighted, a toggle to hide padding, and per-file checkboxes for **"Send selected files"**.
  3. **Parsed metadata:** title, year, season/episode, resolution, codecs, languages, group, edition. Each shows its provenance ("from: name / files / NFO / plugin"), with a "Fix parse" action.
  4. **Swarm:**
     - A seeders/leechers line over time. Missing samples are **gaps, not zeros**. Axis units are shown, and tooltips use the full date.
     - A per-tracker **table**, because this is exact lookup.
     - The DHT estimate, labelled as an estimate.
  5. **Related:** other versions (same group), identical-payload clones, other torrents containing the same file.
  6. **Raw:** a pretty-printed info-dict viewer (lazy, mono).
  7. **Notes and labels.**

### 10.6 Compare view
- A full page, not a modal, with 2–5 aligned columns:
  - name;
  - parsed attributes (differences marked with an icon **and** the word "differs");
  - size, files, seeders, trackers, discovered;
  - composition bars on a **shared scale**;
  - a file-list diff (only in A / only in B / common).
- Each column has its own actions.
- Narrow widths re-architect it into an attribute-first list (attribute → value per torrent) instead of squeezed columns.

### 10.7 Discover
- It answers "what's new or rising?" with three sections:
  - **Newest**, with category tabs;
  - **Rising**: the top N by swarm trend, with the trend explained in text;
  - **Recently resolved**: ambiguous torrents that have just been identified.
- It reuses the result row and the facet rail (collapsed by default).

### 10.8 Alerts
- **One noun: "alert"** (`docs/ui-glossary.md`; UI review U17, accepted under owner-queue item 17.7, delegated by `docs/owner-decisions.md` §2.69). The UI never calls it a "saved search". The action that makes one is **Create alert** wherever it appears: Search's results toolbar, the Alerts page and the command palette.
- **List view:** name, query (mono), new hits since last viewed, channels, last hit time. Opening one shows its results with a "New since …" divider.
- **Creating one:** "Create alert" in the results toolbar opens a dialog with visible labels for name and notification channels.
- Pausing is a toggle with no confirmation. **Deleting asks for a specific confirmation** ("Delete '4K nature docs' and its history?").

### 10.9 Insights: the process story (`dashboard-storytelling`)
**Insights** replaces the earlier "Crawler" dashboard as a top-level destination. Its overview page tells the whole story of the process, from DHT discovery to a search result in your hands, and one drill-through page per stage holds the detail.

- **Audience and decisions:** the §10.0 reader first, then an expert diagnosing a problem. Is it working? Is it growing? **Where are torrents being lost?** Is the index good and current? Is anything about to break, and what do I do about it?
- **Type:** an exploratory, progressive dashboard (`dashboard-storytelling`). The first viewport orients you, and controlled vertical scrolling follows the story order.
- **Global context bar** (always visible, sticky):
  - time range (24 h / 7 d / 30 d / All / Custom), with the timezone shown;
  - a **"Compare to previous period"** toggle, which is a parameter, not a filter;
  - a "Last updated" time;
  - crawler **Pause/Resume** and the **intensity** control (Low / Balanced / Aggressive, with its effect explained). These affect the whole process, so they sit in the global bar.

#### 10.9.1 Orientation and status: one row of five tiles
One row across the top shows the five stages in the order a torrent takes, each with its headline number and the figures that go with it (owner, 2026-12-26; it was two rows, a stage strip and a KPI row):

| Tile | Headline number | With it |
|---|---|---|
| **Discover** | Unique hashes harvested | **End-to-end yield:** the share that became searchable (completed cohorts only) |
| **Fetch** | Metadata retrieved | **Time to searchable from first discovery,** p50 and p95. It includes finding peers and fetching, so it's hours, unlike the §3 metadata → searchable target, which the Index page shows as commit lag |
| **Understand** | Stored and classified | none |
| **Index** | **Searchable torrents** now | Its change when "Compare" is on, and **new searchable in range** |
| **Serve** | Searches answered | none |

- The tiles are figures, not charts: a process explainer in the `infographic-design` sense, not a quantitative comparison. Each names its time base.
- It doubles as section navigation: activating a tile scrolls to the section that explains it (anchor links, keyboard accessible). Discover and Fetch go to the funnel, Understand to the segments, Index to the trend, Serve to Serve.
- **A tile and its section show the same number from the same response** where they count the same thing. Fetch and Understand count by event time and the funnel by cohort (§10.9.3), so their equals are on the stage pages.
- **Health** (Running / Paused / Degraded + reason, as icon + text) stands beside Pause in the context bar.
- **Text equivalent:** the row is an ordered list of links, with the exact counts for screen readers.
- **Narrow screens:** three tiles to a row, and two under 480 px; the stage order is preserved.

#### 10.9.2 Overview story (visual inventory)
| Level | Question | Visual (`analytics-chart-selection`) | Role |
|---|---|---|---|
| 1 Status | Where are we now? | The row of five tiles (§10.9.1), with **Health** beside Pause | Primary |
| 2 Movement | How is it changing? | Line: newly searchable torrents per hour/day (by event time), with **event annotations**: restart, upgrade, intensity or config change, import, reindex, network change. A **separate, aligned** line shows unique hashes harvested; no dual axis. Shaded comparison band when "Compare" is on. | Primary |
| 3 Drivers | Where are torrents lost? | **Stage funnel by discovery cohort:** Harvested → Peer found → Metadata fetched → Stored → Searchable, showing counts and stage-to-stage conversion %. Next to each stage, a 100% stacked bar of **loss reasons**: no peers found, timed out, refused, encryption failed, oversize, invalid, blocked, evicted (queue full), gave up (retry horizon passed). | Primary |
| 4 Segments | What is arriving, from where? | Sorted horizontal bars: searchable by category group and by content type; yield by harvest strategy (BEP 51 / passive / active lookup); yield by IP family (v4 / v6); ambiguous names resolved by method (files / folder / structure / plugin) | Supporting |
| 5 Exceptions | What needs attention? | Issue list, each with icon + text + a fix action: yield below the trailing 7-day baseline, NAT saturation, ephemeral-port pressure, unreachable port, scrape bans, index lag > 30 s, parser confidence falling, disk projection < 14 days, cohort completion stalled, FUSE/network path | Primary when non-empty |
| 6 Serve | Is it useful? | KPIs + small multiples: searches per hour, zero-result rate, search latency p95 (server-measured), alerts fired, sends to download clients | Supporting |
| 7 Detail | What exactly? | Links to each stage's detail page (§10.9.5) and to the data export | Detail |

#### 10.9.3 Analytical integrity rules
- **The funnel uses discovery cohorts.** A hash belongs to the cohort of the UTC hour it was first harvested. Later stages count progress *of that cohort*, so the stages describe the same population and the conversion rates are honest.
  - Counting "seen today" against "fetched today" would mix different torrents, because fetching lags discovery by hours or days.
  - A cohort is **final** once every hash in it has reached a terminal state, or once the retry horizon (default 72 h) has passed. Cohorts that aren't final yet are **hatched and labelled "incomplete"**, and they're excluded from the yield KPI.
- **Two time bases, always labelled.** The funnel and yield use *discovery cohort*; the trend, "new searchable" and Serve use *event time*. Each chart's subtitle says which one it uses.
- **"Unique" is approximate before storage.** Harvest uniqueness comes from the time-rotated "seen" filter (§5), so a dead hash can be counted again after filter rotation. The Discover number is labelled "unique (≈)". From "Stored" onward, counts are exact.
- **Final cohorts never change.** Removals after storage (retention policies, a later junk re-score) are lifecycle events, not funnel losses: they're shown on the Index page and annotated on the trend.
- **Imported torrents** (bitmagnet import) never went through discovery, so they're excluded from the funnel. They appear as "Imported" in the Status totals and as an annotation on the trend.
- **Category filters only apply from "Understand" onward,** because hashes have no category until their metadata arrives. When the global content filter is active, the funnel greys out the earlier stages and says why.
- **Latency percentiles** come from log-bucketed histograms and are labelled approximate (bucket resolution ≤ 10%).
- **Missing data is a gap, not a zero** (e.g. while the crawler is paused); paused periods are annotated.

#### 10.9.4 Interaction map
| Source | Trigger | Action | Targets / scope | Clear |
|---|---|---|---|---|
| Context bar time range | select | global filter | every visual on Insights and its detail pages | reset to default (7 d) |
| Compare toggle | toggle | parameter | adds comparison bands and Δs to the status row, trend, Serve | toggle off |
| Trend chart | brush | sets the global time range | page | Reset chip |
| Status tile | click/Enter | navigate (scroll to section) | — | — |
| Funnel stage / loss reason | click | drill-through to that stage's detail page, pre-filtered to the reason | new page; breadcrumb back | Back |
| Category / content-type bar | click | drill-through to Search (`discovered:<range> type:<x>`) | Search | Back |
| Harvest-strategy bar | click | drill-through to the Discover detail page | page | Back |
| Exception | click | navigate to the fix (settings section or detail page) | — | — |
| Zero-result rate | click | drill-through to the Serve detail page (top zero-result queries, if logging is on) | page | Back |

- There's no chart-to-chart cross-filtering anywhere, which keeps behaviour predictable.
- Every active selection is shown as a chip in the context bar and can be reset.
- URL state: `/insights?range=7d&compare=1`, `/insights/{stage}?range=…&reason=…`.

#### 10.9.5 Stage detail pages (`/insights/{discover|fetch|understand|index|serve}`)
Each detail page follows the same pattern: three to four KPIs, one primary trend, then drivers and the detail tables. Each has a breadcrumb back to the overview with the context preserved.

- **Discover:**
  - DHT nodes and routing-table health; reply ratio (the NAT-saturation signal);
  - harvest by strategy and BEP 51 sample yield; IPv4/IPv6;
  - virtual-ID keyspace coverage;
  - the seen-filter load factor.
- **Fetch:**
  - queue depths and age; outcome breakdown over time;
  - TCP vs uTP and MSE vs plaintext success;
  - fetch latency histogram; per-IP limiter rejections;
  - ephemeral-port pressure (Windows).
- **Understand:**
  - category and content-type mix; parser confidence distribution (histogram);
  - ambiguous-name resolution rate; junk score distribution;
  - blocklist drops (counts only; blocked content is never shown);
  - recent "Fix parse" corrections.
- **Index:**
  - DB/index/file-index sizes against the §3 budget, with a growth projection;
  - NRT commit lag; segment count and merges;
  - file-index coverage (smart mode);
  - swarm data: scrape coverage and freshness, trackers reporting (per-tracker table: health, rate limit, ban state);
  - rebuild/reindex status.
- **Serve:**
  - searches per hour, latency percentiles, zero-result rate and cancel rate;
  - facet sampling rate ("≈" share);
  - alerts fired and notification delivery outcomes; sends to download clients;
  - top queries and top zero-result queries, **only when query logging is enabled** (off by default, stored locally, retained 30 days, clearable).

#### 10.9.6 Chart craft, states and layout
- **Chart craft:**
  - Bars start at zero; the funnel's widths are proportional to counts, and its labels show both the count and the conversion %.
  - Axes carry units, and tooltips are headed by the full date.
  - **One formatter per metric** (§10.12), shared by KPIs, axes, tooltips and tables.
  - Every chart has **"View as table"**, a one-sentence text summary, and **CSV export**.
- **States:**
  - **Starting up:** fewer than one completed cohort. Shows the `searching_crawling` illustration with "Your first discoveries will appear here within minutes" and live counters.
  - **Paused:** the `offline_idle` illustration plus a Resume action.
  - **Partial cohorts:** hatched and labelled "incomplete".
  - **Stale** (> 2 min since the last rollup flush): a banner with the reason.
  - **Error:** a panel-level error that keeps the rest of the page usable.
- **Layout** (`layout-grids`, modular 12-column):
  - The status row spans 12; the trend 8 + exceptions 4; the funnel 12; segments 6 + 6; Serve 12.
  - **Narrow screens:** the status row, then **exceptions**, funnel (vertical), trend, segments, Serve. Narrative order is preserved, and exceptions move up because they're actionable.
- **Live updates:** SSE `insights` deltas every 30 s (suspended while the tab is hidden). Updates never re-animate the page (`motion-ui`); numbers change in place.
- **Print layout:** the overview prints as a one-page report (range and Health, the status row, trend, funnel, exceptions), with the URL and generation time in the footer.

#### 10.9.7 Digest
- An optional **weekly or daily digest** (email / ntfy / Discord / RSS), generated from the rollups at a quiet hour (default 03:00 local).
- It contains the context line, the five KPIs with Δs, the funnel conversion summary, the top 3 segment movers, and any open exceptions, with links back to Insights.
- Plain-text plus simple HTML, with no images. It follows the copy rules (§10.14).

### 10.10 Settings and onboarding
Settings is where the §10.0 reader sets Lodestar up and fixes it without reading the docs first, and where an expert finds any setting fast. It needs to be **hard to break, easy to recover, and quick to search**. The first-run wizard (§10.10.10) uses the same field components, so a setting behaves the same everywhere.

#### 10.10.1 Principles
- **Two save models, never mixed on one screen:**
  - **Preferences** (Appearance, Keyboard, Language & region) change only how the UI looks and behaves. They **apply instantly with Undo** (§10.18), are saved per account and follow you across devices.
  - **Everything else changes how the server runs.** Edits are **staged** and saved together with **Save changes**. Nothing reaches the server until you save.
- **Always say where a value comes from and when it takes effect.** Every field shows its source (default, `config.toml`, saved in the app, or the environment) and whether it applies now or after a restart. These are B2's `source` and `restart_required`.
- **Every change can be undone, and every saved value can be reset.** Undo right after saving, Reset to default per field (B2's `null` patch), and a recovery path that works even when the UI can't be reached (§10.10.6).
- **Show the consequence before the change.** Size projections, predicted resource use, the new address after a port change, and how many items a purge removes are all shown before you commit (§10.10.7).
- **Essentials first.** Each screen shows the settings most people need, with an **Advanced** disclosure below them. Search always finds advanced settings.
- **Start here** (UI review D6 and U29). Most people set a handful of things and never need the other screens. The Overview leads with those few (§10.10.3). The full list of screens stays in the navigation, unchanged, for anyone who wants it.
- **The schema is the single source.** Generated screens render from B2's runtime JSON Schema, and search, the command palette, `config.toml` snippets and the wizard all read from it. A new server setting shows up everywhere with no UI change, as long as it has its two message keys.

#### 10.10.2 Navigation and layout
- **Screens, grouped in the navigation** (the §10.10.8 table lists what's on each):
  - **Preferences:** Appearance, Keyboard, Language & region
  - **Crawling:** Crawler, Network & VPN, Sources, Workers, Companions
  - **Library:** Storage & retention, Search & ranking, Trackers, Filters & Safety
  - **Connections:** Integrations, Notifications, Insights & digest
  - **System:** General, Updates, Logging, Security, About

  Screens whose features haven't shipped yet (Workers, Companions, and Sources before v0.6) don't appear in the navigation. They are never shown as empty placeholders.
- **`/settings` is the Overview** (§10.10.3). `/settings/{screen}` opens a screen, and `#field` deep-links to one setting. Copy link appears in every field's menu.
- **x-large and wider (≥ 1024 px):** two panes. On the left is a sticky navigation (search box, then the groups). On the right is the manuscript column (max 720 px).
- **Below 1024 px:** list, then detail. `/settings` shows the search box, Needs attention and Start here (§10.10.3), then the grouped list, with status badges. A screen opens full width with a Back link to the list. This **replaces "becomes a select on narrow screens"**, because a select can't show status badges, and 21 screens are too many to scan in one.
- **Navigation items** have an icon and a label. An item that needs attention gets an icon + text badge ("1 problem", "Restart needed"), and its accessible name says so ("Network & VPN, 1 problem"). The current screen is marked with `aria-current`. Navigation entries are links, not tabs.
- **Inside a screen:**
  - The heading and a one-sentence purpose come first.
  - Groups follow, each with a heading. Group order and field order come from the schema.
  - **Advanced** is a closed disclosure with a count ("Advanced (5)"). Its open/closed state is remembered per screen in `localStorage`.
  - A **Danger zone** sits last (§10.10.7).
  - **Show changed only** filters the screen to non-default values.
  - **View as config.toml** shows the screen's saved values as a `config.toml` snippet, next to their `LODESTAR_*` names, ready to copy into a compose file or Unraid template.

#### 10.10.3 Overview and finding a setting
- **The Overview (`/settings`) answers "is anything wrong, what should I set, and what did I change?",** in that order: Needs attention, then Start here, then Changed from default.
  - **Needs attention:** one row per problem, each with one action that goes to the fix, highest severity first. Examples:
    - "Port 6881 isn't reachable from the internet" (network check, B14)
    - "3 changes wait for a restart · Restart now"
    - "A saved value hides your `config.toml` value for `crawler.intensity`" (B2 logs this; the Overview shows it with Reset)
    - an integration failing its last test
    - a source in error, a worker offline
    - errors logged in the last hour ("12 errors in the last hour · View", opening `/logs` filtered to errors)
    - torrent details turned on in the logs, with the time remaining and Turn off now (§12.1)
    - a blocklist whose new version waits for your decision (§20.13)
    - no backup in 14 days
    - an update available, installing tonight, failed or rolled back (§12.2)
  - **Start here** (§10.10.1): the few things most people set, one row each, with the current state in words and one action:
    - **Download client:** "Not set up · Set up", or "qBittorrent · Connected" (Integrations).
    - **Notifications:** "In the app only · Get alerts on your phone" (Notifications).
    - **Updates:** "Off · Choose" (Updates, §10.10.14). Nothing is chosen for the user, because checking contacts GitHub (`docs/owner-decisions.md` §2.13).
    - **Backups:** "No backup yet · Set a schedule", or "Last backup 3 days ago" (General → backup schedule).
    - **Admin password:** "Set 2 months ago · Change" (Security).

    The list also names any first-run step the user skipped (§10.10.10), with the same one action. A row stays after it's done and shows its state, so the list doubles as a summary of the basics. Start here only links to screens; every field still lives on its own screen.
  - **Changed from default:** a count per screen, linking to that screen with Show changed only turned on.
  - When nothing needs attention, it says so in one line, then shows Start here and the changed-settings summary. There's no illustration here; this is a working surface.
- **Settings search** (the box at the top of the navigation; `/` focuses it while on a Settings page):
  - It matches each setting's label, help text, group, `config.toml` key, `LODESTAR_*` name and synonyms (`x-keywords`, e.g. "port" finds HTTP address and DHT port). Matching is case- and accent-insensitive and works on prefixes and words, in the current locale.
  - **Results show a breadcrumb** ("Crawling › Crawler › Advanced"), the current value and its source badge.
  - Choosing a result opens the screen, expands Advanced if needed, scrolls to the field, focuses it and highlights it briefly (an opacity change, or a static outline under reduced motion).
  - The index covers generated fields from the schema, plus a static registry for the hand-built screens (Appearance, Keyboard, Sources, Filters & Safety and others), so everything is findable. A CI test checks that every schema field and every registry entry can be reached by search.
  - Search is in-house (no dependency). Its index is built the first time the box is focused.
  - With no match, it says "No setting matches '…'" and offers to search the help pages for it.
- **Command palette:** the same index gives `⌘K` "Settings: …" entries that jump to the field. Toggle and enum preferences can also be changed directly from the palette ("Change theme", "Turn off single-key shortcuts").

#### 10.10.4 The field
One `SettingField` composition wraps every primitive (§10.11), so every setting looks and behaves the same:
- **Label** (always visible), with the **unit** as a suffix inside the control ("MiB", "seconds", "per hour"), never only in the help.
- **Help text** under the control: one or two sentences saying what changes for you, not how it works internally. A "Learn more" link goes to the docs when the topic needs more.
- **Status line**, icon + text, only when it applies:
  - **Applies after restart.**
  - **Set by `LODESTAR_X`:** the field is locked. The text says to change it in the container template or environment, and the variable name can be copied.
  - **Read-only:** the value can be copied (for example the data directory).
  - **From config.toml.**
- **A modified marker** (a small dot with an accessible name of "Changed from default") appears on any value that isn't the default.
- **Field menu (⋯):**
  - Reset to default, showing the default value.
  - Copy link to this setting.
  - Show `config.toml` key and environment variable.
- **Automatic values:** fields with an `x-auto` sentinel (such as `crawler.max_sockets` = 0) show an **Automatic** switch plus the effective value ("Automatic · 400 at Balanced"). Turning it off reveals the number field, pre-filled with the effective value.
- **Inline preview** for fields with `x-preview`: a one-line consequence under the field, refreshed 300 ms after the last change. Examples: "≈ +18 GiB over a year", "≈ 3 Mbit/s up, 400 sockets".
- **Secrets** (`writeOnly`) are never sent back by the server. The field shows **Set · Replace · Remove**. Replace opens an empty input. Remove asks for confirmation (§10.10.7).
- **Widgets are chosen from the schema by a single registry:**

  | Schema | Widget |
  |---|---|
  | boolean | Toggle |
  | enum, ≤ 4 values | SegmentedControl (or a Radio group when each value needs a description) |
  | enum, > 4 values | Select |
  | integer/number with bounds | RangeInput with units, or a Slider + input when `x-widget: slider` |
  | `format: socket-addr`, `host`, `url`, `duration`, `log-filter` | Input with format validation; log filters and addresses in mono |
  | array of strings | a chip list with Add |
  | `writeOnly` | the secret field above |

  A schema shape the registry doesn't know falls back to a plain JSON input, and a dev-mode warning names the field, so a new server setting is never invisible.

#### 10.10.5 Saving, validation and conflicts
- **A save bar** is pinned to the bottom of the manuscript column and appears only when something is unsaved: "2 unsaved changes · Discard · **Save changes**". `⌘/Ctrl+S` saves. The bar never covers the focused field; the column gets bottom padding while the bar is shown.
- **One save is atomic across the screen.** A screen can show fields from several API sections (Crawler shows `crawler` and `transport`). Save sends one multi-section `PATCH /settings` (§10.10.9). Either everything is saved or nothing is, and "partly saved" never happens.
- **Validation:**
  - **On the client** from the schema (type, bounds, enum, format) when a field loses focus, and for the whole screen on Save.
  - **On the server**, which has the final say. B2's `422 invalid_setting` and `field` map to the field, with the server's message.
  - **Errors go inline under the field** ("Must be between 1 and 120 seconds"). On a failed Save, an **error summary** at the top of the column lists every error as a link and takes focus. Then focus moves to the first field with an error.
  - **Save is never disabled.** Clicking it with errors shows the summary.
  - Each error says what's wrong and what to do (§10.14).
- **After saving:**
  - The bar shows "Saved" with **Undo** for 10 s, announced politely. Undo sends the previous values back in one patch, restoring a field to default where it wasn't saved before.
  - Fields that apply after a restart show "Saved · applies after restart", and the restart banner appears (§10.10.6).
- **Unsaved work is never lost silently:**
  - **Leaving a screen** with unsaved changes (another screen, another destination, Back) opens a dialog: **Save**, **Discard** or **Keep editing**. Closing or reloading the tab triggers the browser's `beforeunload` prompt.
  - **Drafts are kept in `sessionStorage`** per screen, never secrets. After a reload or crash: "You have unsaved changes from earlier · Restore · Discard".
  - **If the network fails,** the draft stays. A banner says "Couldn't reach Lodestar. Your changes are kept." with Retry.
- **Concurrent edits** (another tab, another device, or an API client):
  - Every section has a **revision**. Save sends the revisions it started from.
  - If a section changed in the meantime, the server answers `409 stale_revision` with the current values, and the client merges:
    - fields you didn't touch take the new values silently;
    - fields only you changed keep your edit;
    - fields both changed show a per-field conflict, "Changed elsewhere to Aggressive · Keep mine · Use theirs", and Save waits until each one is resolved.
  - A `settings` SSE event (§10.10.9) refreshes screens without unsaved edits in place, and shows a quiet "Updated elsewhere" note.
- **Save only sends changed fields.** A field set back to its saved value no longer counts as a change, and "2 unsaved changes" is always accurate.

#### 10.10.6 Restart, recovery and portability
- **Restart banner:** when any saved value waits for a restart (B2's `restart_required`), every Settings screen and the Overview show "3 changes apply after a restart · Review · **Restart now**".
  - The status pill (§10.3) gets a "Restart needed" state.
  - Review lists each field with its running and saved values.
- **Restart now** appears only when the server says it can restart itself (`GET /system`):
  - on Linux and macOS it re-execs in place after a graceful shutdown, so the container's PID 1 survives;
  - as a Windows service it exits for the Service Control Manager's recovery action, which the MSI configures (M6);
  - portable on Windows it starts a new copy, then exits.

  When the server can't restart itself, the banner says how ("Restart the container") and the button isn't shown.
- **The restart flow:** a confirmation dialog warns that crawling pauses for about N seconds. Then a full-page "Restarting…" state polls `/healthz` with backoff, reloads, and checks that `restart_required` is empty. If it isn't back within 2 minutes, it says what to check (container logs, `lodestar healthcheck`).
- **Lockout protection for the HTTP address** (`network.http_bind`, and trusted-proxy auth when B12 adds it):
  - Before saving, the dialog shows the exact new URL.
  - After the restart, the UI redirects there and asks **"Keep this address?"**. If nobody confirms from the new address within 5 minutes, Lodestar goes back to the previous value by itself, the way display-resolution changes work.
  - The confirmation is per change and needs a signed-in session on the new address.
- **Recovery without the UI:**
  - `LODESTAR_*` variables always win over saved values (B2).
  - `lodestar settings get|set|reset <section.field>` works on the stopped store (with M6's clap CLI). `lodestar settings reset --all` clears every saved value and leaves `config.toml` and the environment untouched.
  - Both are in `docs/operations.md` under "I can't reach the UI".
- **Export and import** (General → Backup & portability):
  - **Export** downloads saved settings as TOML in `config.toml` layout, with preferences included as an option. It **never includes secrets** or filter, floor, pack or subscription state; those belong to §20's own tools.
  - **Import** takes such a file, shows a **diff** ("7 changes · 2 unknown keys skipped · 1 set by the environment, ignored"), then applies it as one atomic patch, with Undo.
- **No settings history.** Like filtering (§1.8.8), Settings keep no audit log: Undo, Reset, export and the Overview's "Changed from default" cover recovery without keeping a record.

#### 10.10.7 Risky and destructive changes
Graded by consequence, so a confirmation always means something:

| Kind | Examples | What the UI does |
|---|---|---|
| Safe | log verbosity, intensity, timeouts | Staged, saved, Undo |
| Privacy | turning on a log data kind that identifies torrents or people (hashes, names, paths, URLs, queries, peer addresses) | A dialog says what will be recorded and where, and asks for a duration (default 1 hour). A banner shows while it's on (§10.10.12). |
| Disruptive | HTTP address, DHT port, disabling the DHT or search | Save opens a dialog that names the effect ("Lodestar will be at http://192.168.1.5:8191 after a restart"; "Search stops until you turn it back on") |
| Destructive, not undoable | Purge a source's data, clear usage data, revoke a worker, reset all settings, Remove a secret | A **Danger zone** action, run on its own (not part of Save). A confirmation dialog shows the exact count and size, and the button names the action ("Delete 1,204,331 torrents found only by Nyaa"). Focus starts on Cancel. |
| Weakens content protection | §20.11's list | §20.11's effect warning and **password, every time**, unchanged (M-filters-dialogs) |
| Security | change password, auth mode, trusted-proxy header, reveal or regenerate an API key, sign out other sessions | **Re-enter your password** in the dialog (B12's confirmation). Changing the password needs the current one. |

There are no typed confirmations ("type DELETE"); plain-language warnings and the password (§1.8.8, §20.11) are used instead.

#### 10.10.8 Screens
Generated screens render from the schema with no screen-specific code beyond grouping and order. Hand-built screens embed generated groups where they can.

| Screen | Contents | API sections | Built by |
|---|---|---|---|
| Overview | Needs attention; Start here; changed from default | `/system`, `/stats`, network check | S-settings-1 |
| Appearance | theme, mode, density, motion, illustrations (per account); **Show adult content** (`content.show_adult`, a server-wide setting from B17, with the 18+ confirmation) | `preferences`, `content` | S-appearance |
| Keyboard | single-key shortcuts on/off, remapping with conflict detection, ask before opening the torrent client (§10.13), reset | `preferences` | S-keys |
| Language & region | language, time zone (§10.12; the digest uses it too), first day of week | `preferences` | S-settings-2 |
| Crawler | intensity with a predicted-resource preview, encryption, fetch limits, transport (uTP) | `crawler`, `transport` | S-settings-1 |
| Network & VPN | HTTP address, DHT port and on/off with a **live reachability check**, egress interface or proxy, kill switch, current external IP | `network` (+ egress, §5) | S-settings-1 |
| Sources | §18.8 | `/sources` | v0.6 (E-v06-sources) |
| Workers | §19.7 | cluster API | v0.6 (E-v06-workers) |
| Companions | §18.10 | companion API | v0.6 (E-v06-companions) |
| Storage & retention | data directory (read-only), hot/cold paths, mmap, raw archive, retention policies with **size projection** (§7) | `storage` | S-settings-1 |
| Search & ranking | search on/off, index heap, file-index mode with projected size (§8), ranking priors | `search` | S-settings-1 |
| Trackers | tracker list, scrape on/off and cadence, health per tracker | `trackers` | S-settings-2 |
| Filters & Safety | §20.7 | filters API | S-filters, S-blocklists |
| Integrations | download clients, Torznab/*arr, each with **Test connection** run on the unsaved values | integrations API | S-settings-2 |
| Notifications | channels (ntfy, Discord, email, webhook), each with **Send test**, and which events go where | integrations API | S-settings-2 |
| Insights & digest | digest schedule and channels with a preview (§10.9.7), query logging and retention, clear usage data | `insights`, digest API | S-settings-2 (digest preview: S-insights-3) |
| General | backup schedule, Backup & portability (§10.10.6), Reset all | `general`, `/system` | S-settings-1 |
| Updates | status and Check now, Off / Check and notify / Install automatically (Fixes only, Fixes and features, All releases), always install security fixes, channel, wait, window, release notes, history, pause, roll back (§10.10.14, §12.2) | `updates`, updates API | S-updates |
| Logging | events (Verbosity preset, each event on/off with its rate), data kinds (Private preset by default; identifying kinds time-limited), outputs (level and data kinds per output), a live preview with volume estimate, and rotation with a size preview, log files with download, delete (§10.10.12, §12.1) | `logging`, logs API | S-logs |
| Security | password, sessions, API keys and feed tokens, trusted-proxy auth, secure cookies (read-only) | auth API (B12) | M-security-settings |
| About | version, the project's links and a support link, updates (Check now), help and community, "No telemetry, ever" with everything Lodestar connects to, diagnostics, the Legal Notice, licences and credits, technical details (§10.10.13) | `/system` | S-about |

**Test connection** and **Send test** run on the server with the values on screen (`POST /settings/test`), through the SSRF guard. They save nothing, and the result appears inline ("Connected to qBittorrent 5.0.2" or "Refused: wrong password").

#### 10.10.9 API additions (B2b and B2c, on top of B2)
- **Schema hints** on each field: `x-group`, `x-order`, `x-advanced`, `x-unit`, `x-widget`, `x-auto`, `x-preview`, `x-keywords` (a message key), `x-danger`; the `config.toml` key and `LODESTAR_*` name; `writeOnly` for secrets. These are hints only, and the server still validates everything.
- **`revision` per section** in `GET`. `PATCH` accepts `if_revision` and answers `409 stale_revision` with the current values. It's stored as a `settings.` key, so no migration is needed.
- **Multi-section `PATCH /settings`** (`{section: {field: value}}`): one transaction, one lock, then each section's `watch` channel publishes. Errors carry `section` and `field`.
- **`POST /settings/preview`** takes the same body. It runs exactly the same validation as `PATCH` without saving, and returns per field: live or restart, warnings, and estimates (size, resource use, the new URL). A property test holds that preview accepts exactly what `PATCH` accepts.
- **`POST /settings/test`** runs connection tests for integration drafts.
- **`preferences` section** per account: theme, mode, density, motion, illustrations, shortcuts (with the open-magnet answer, §10.13), language, time zone, and the dismissed "≈" and units note (§10.12). **Show adult content isn't one of them:** B17 built it as the server-wide `content` section (`content.show_adult`). Appearance shows it, and turning it on asks for the 18+ confirmation before it's saved (§20.9). It's validated like any other section.
- **A `settings` topic on the `/events` hub (B4)** (`{section, revision}`) after every save. It carries no values; clients fetch them. With `settings` and `updates` (§12.2), the hub has 7 topics, and its `u8` topic bitset has room for one more before it must widen. The live log doesn't use the hub (§12.1).
- **`GET /settings/export`** and **`POST /settings/import`** (`dry_run=true` returns the diff).
- **`GET /system`** reports the version, restart capability and pending restart fields, plus everything About shows (§10.10.13): build details (commit, date, target, Rust version, UI build id, channel), data-format versions, deployment, OS and resources, uptime, data-directory sizes, and what Lodestar connects to. About's update status comes from the update engine's signed check (`GET /updates`, `POST /updates/check`, §12.2), never from a separate request. **`POST /system/restart`** restarts. The HTTP-address keep-or-revert timer lives here as well.
- **Server-side tests:**
  - secrets never appear in `GET`, export or diagnostics;
  - export never includes §20 state;
  - import of an exported file round-trips;
  - a multi-section patch with one bad field saves nothing;
  - a stale revision is refused;
  - the HTTP-address timer reverts when nobody confirms.

#### 10.10.10 First-run wizard
The Legal Notice, the setup token and the admin password come first, in that order, on the setup screens (`/setup`; the notice first per `docs/owner-decisions.md` §2.38). Then the wizard runs nine steps, with stepped progress and one primary action per step (`web/src/lib/features/wizard/steps.ts`):
1. Network check (live port-reachability test)
2. How it works
3. Intensity
4. Storage & retention
5. Download client (optional; recommended: qBittorrent, installed or detected by the companion manager, §18.10)
6. Rule packs: every pack shown checked, for review; the user may uncheck any (`docs/owner-decisions.md` §2.39)
7. Blocklist subscriptions: off until chosen (`docs/owner-decisions.md` §2.9)
8. Updates: Off / Check and notify / Install automatically (Fixes only is labelled recommended). Nothing is preselected beyond Off, because checking contacts GitHub (§12.2).
9. Done

Import from bitmagnet is an optional step that appears once the in-app import exists (B-import-server-2). Until then, the guide covers it.

- The **Intensity**, **Storage & retention** and **Download client** steps render the same `SettingField`s, previews and **Test connection** as Settings, from the same schema. Each step saves through the multi-section patch, so validation can't drift.
- One **"How it works"** step uses a static SVG sequence (DHT → metadata → index → search) in the spirit of `infographic-design`, with no AntV dependency and a text equivalent.
- **Done** links to the Settings Overview, whose Start here list carries every step the wizard skipped (§10.10.3). The nine steps stay. The update choice, the rule-pack review and the blocklist choice (owner decisions §2.13, §2.39 and §2.9) are owner decisions that need them, so UI review U1 and D7 (three steps and a checklist) were declined (owner-queue item 17.4, delegated by `docs/owner-decisions.md` §2.69).

#### 10.10.11 Accessibility, performance and tests
- **Accessibility:**
  - Every control has a visible `<label>`. Help and errors are linked with `aria-describedby`, and errors also set `aria-invalid`.
  - The error summary takes focus. Save results and conflicts are announced in a polite live region.
  - Opening a screen moves focus to its heading.
  - Status is icon + text throughout. Targets are ≥ 44 px under coarse pointers. Layouts hold at 200% zoom.
  - `/` and `⌘/Ctrl+S` follow §10.13's rule: single-key shortcuts never fire inside inputs, and can be turned off.
- **Performance:**
  - The Settings route chunk (shell, form engine, generated screens) is **≤ 20 KB gzipped**, gated by `size-limit`.
  - Hand-built heavy screens (Filters & Safety editor, theme editor, Workers, Sources) load lazily, each with its own budget.
  - `themes.json` loads only when Appearance opens (§10.18). The search index builds on first use.
  - A Save round trip shows its result within 100 ms on a LAN (INP < 100 ms).
- **Tests:**
  - **Unit (vitest):**
    - the form store: dirty tracking, diffing, reset, Undo, the three-way merge on conflict, draft restore;
    - the widget registry for every schema shape, including the fallback;
    - the search matcher;
    - the Overview's attention ordering.
  - **Contract (CI):**
    - every schema field has en and zh message keys, a widget and a search entry;
    - the UI's fixtures match B2's golden responses.
  - **Playwright:**
    - edit, save and Undo;
    - client and server validation with the error summary;
    - the leave guard and draft restore;
    - an environment-locked field;
    - the restart banner and a mocked restart;
    - a two-context conflict;
    - search jumping to an Advanced field;
    - narrow list → detail;
    - keyboard-only flows;
    - axe on every screen in Riverstone light/dark plus the rotating theme sample (§10.17);
    - the live log: follow, pause, Jump to latest, filters, Load earlier, reconnect, and a time-limited details banner that ends on time.

#### 10.10.12 Logs: the Logging screen and the live log
**Settings → Logging** (System group) holds the options. **The live log is its own page, `/logs`**, because log lines need the full width rather than the 720 px manuscript column. It's not a sixth destination; it's linked from:
- the overflow menu ("Logs");
- Settings → Logging ("Open live log");
- the Overview's error row;
- About;
- error toasts ("View in log").

**Settings → Logging:**
- **Events: what gets a line.** It starts with the **Verbosity** preset, a SegmentedControl with plain words plus the technical term ("Normal (info)"), then the event list:
  - Events are grouped by component, each group collapsible with a count ("Fetch · 4 of 11 on").
  - Each row has:
    - a toggle;
    - a plain name ("Each torrent stored", "Each failed metadata fetch", "Each API request");
    - its level (icon + text);
    - its **current rate** ("≈ 1,200 lines/h", from the counters);
    - **badges for the data kinds it can carry** ("hash · name");
    - one line of help.
  - Required events show a lock and the reason.
  - The list has its own search and a **Show changed only** filter. **Reset to preset** puts every event back.
  - **Per-component levels** sit under Advanced. The raw filter string, which reaches only Libraries, sits under Expert. B2's `general.log_level` moves into this `logging` section in B2b.
- **Data kinds: what a line may contain.**
  - A preset SegmentedControl: **Private** (default) / Hashes / Full / Custom.
  - Below it, one toggle per kind (§12.1). Each one says which of your enabled events would carry it ("Torrent names would appear in 3 events you've turned on: Each torrent stored, …").
  - Turning on an identifying kind opens a dialog. It says exactly what will be recorded and where ("Torrent and file names will be written to the log file for 1 hour. The console and `docker logs` stay without them."), and asks for a duration (1 hour, 24 hours, until I turn it off).
  - While any identifying kind is on, a **banner with the time remaining** shows on this screen, on `/logs` and on the Overview, with **Turn off now**.
  - Turning the kinds off offers to delete the files written meanwhile (§12.1).
- **Preview:** a panel beside the choices, under them on narrow screens. It shows **example lines** for the staged events and kinds, rendered from sample data, and the **estimated volume per day** for each output. It updates as you change things, before you save.
- **Opt-in only:** a separate group under the data kinds holds **Peer activity** and **Filter change details** (§12.1, owner's decision §2.11).
  - Each is off, and turning it on opens its warning with a 1-hour or 24-hour duration.
  - Presets never touch them; "Full" leaves them off.
  - While one is on, its own banner shows, separate from the identifying-kinds banner, with Turn off now.
- **Never logged:** a short, fixed list (secrets, and sealed item names), each with its reason, so it's clear what no setting can turn on.
- **Outputs:**
  - console format (text or JSON);
  - console detail (off, or the same as the file);
  - log file on/off, folder (restart), file size, files kept, maximum age, total cap, each with a **size preview** ("≈ 130 MiB at today's rate");
  - Windows Event Log (Windows service only).
- **Log files:** a list with name, size, time range and a "Contains torrent details" badge. Each file has **Download** (text or JSON lines; "Remove torrent details" is on by default when the file has them). The list also has **Download all (zip)**, and shows the folder path with Copy. On Docker, there's a hint that the console log is also in `docker logs <container>`.
- **Danger zone:** **Delete log files** (all, or only those with torrent details), with the count and size in the dialog.

**The live log (`/logs`):**
- **On opening,** it shows the ring buffer's recent lines at once, then follows new ones over `GET /logs/stream` (§12.1; not the `/events` hub), batched per animation frame (§10.1). The toolbar's filters are sent with the stream request, so the server filters for this client.
- **The list:**
  - Virtualized (TanStack Virtual), with fixed-height one-line rows in Atkinson Hyperlegible Mono.
  - Each row shows the time, level (icon + text), component and message. A click or `Enter` expands the row's fields.
  - The client keeps at most 10,000 lines; older ones are dropped, with a note.
- **Following:**
  - **Following** is on while you're at the bottom. Scrolling up pauses it, and a "214 new lines · Jump to latest" button appears.
  - **Pause** (`Space`) freezes the view while lines keep arriving.
  - The stream is suspended while the tab is hidden, and catches up from the cursor when you return.
- **Toolbar:**
  - minimum level;
  - component chips;
  - text filter (`/`), applied on the server to the stream and to history, so filtered-out debug lines never travel;
  - time in local or UTC;
  - wrap lines;
  - **Load earlier** (pages back into the files through `GET /logs`);
  - **Copy visible** and **Download visible**;
  - **Open full log**, which opens Settings → Logging → Log files.
- **When the level hides what you need:** if the viewer's minimum level is below what's being recorded, it says "Debug lines aren't being recorded" and offers **Record detailed logs for 30 minutes**.
- **Logging status:** a status chip shows the current presets ("Normal · Private", or "Custom · Custom"), linking to Settings → Logging. While an identifying data kind is on, the chip becomes the time-remaining banner.
- **States:**
  - **Connecting** and **Reconnecting** (with backoff; no lines are lost, since the cursor resumes);
  - **Stream ended** (server restarting; it reconnects on its own);
  - **No lines match** (with "Clear filters");
  - **File logging is off** (Load earlier only reaches the ring buffer).
- **Accessibility:**
  - The list is `role="log"`, with announcements **off by default**, because a live stream read aloud is unusable. An option announces only new errors.
  - Every control is reachable by keyboard: `Space`, `/`, `End` (jump to latest), `Home`.
  - Level is shown as icon + text.
- **Performance:** a separate lazy chunk of at most 12 KB gzipped. Holding 10,000 lines and taking 200 lines/s must keep INP under 100 ms.

#### 10.10.13 About
**Settings → About** (`/settings/about`, System group) is also linked from the overflow menu (§10.3). It answers, in this order:
- **What is this, which version is it, and where does the project live?**
- **Is there a newer version?**
- **Where do I get help?**
- **What does Lodestar connect to?**

It needs a signed-in session, like the rest of Settings. Version details aren't shown to signed-out visitors, and `/healthz` doesn't carry them.

**The order (X-about-support).** The first view holds the header, the version, the links people come for and a quiet line for support. Below it, separated by hairlines and without cards: Updates, Help and community, Privacy, Diagnostics, Legal, Licences and credits, and last **Technical details** with three folded parts: Build details, This installation and Data formats. A link to a folded part, as the settings search gives, opens it.

- **Header** (§10.19):
  - the horizontal lockup, light or dark to match the theme;
  - the tagline, "Every node is a new discovery";
  - one sentence on what Lodestar is, from the brand board's description edited to §10.14, under the version.

  This is one of the few places the lockup appears. It's never decorative chrome elsewhere.
- **Version:**
  - **"Lodestar 0.5.2"** at title size, one step under the page's own title, with the **channel** (stable or nightly) and the **release date**, and **Copy version info** beside them.
  - **Build details** in mono, folded at the end of the page:
    - the commit (short hash, linked to that commit on GitHub);
    - the build date and target (`x86_64-unknown-linux-musl`);
    - the Rust version;
    - the UI build id.
  - **Copy version info** puts the version and the build details on the clipboard as plain text.
  - **Interface mismatch:** if the UI loaded in this tab came from a different build than the server is running (a tab left open across an upgrade), a banner says "This page is from an older version of Lodestar · **Reload**". The same check runs on every page load, not only on About, because a stale UI against a newer API is a common source of confusing bugs.
  - **What's new in this version:** the running release's notes, embedded in the binary at build time from `CHANGELOG.md`, so they read offline. **Release notes** links to GitHub Releases.
- **The first links:** GitHub repository, Documentation, Release notes, Report a problem and Source code for this version (all under Help and community below).
- **Support** (owner, 2026-12-25): one sentence, "Lodestar is free. If it's useful to you, you can buy its maker a coffee.", and an ordinary button, **Support on Ko-fi**, which opens `https://ko-fi.com/dvortsis` in a new tab.
  - Nothing is loaded from Ko-fi, not even its logo, and it isn't embedded.
  - It's a voluntary thank-you: it promises nothing in return. No counter, reminder or badge, and it's nowhere else in the app, except that the settings search finds it.
  - Shown only when the build's `repository` is this project's own, so a fork doesn't ask for money in the owner's name.
  - It isn't on the list of what Lodestar connects to: following a link is the reader's connection, not Lodestar's.
- **Data formats** (folded):
  - the store schema version (the last migration applied);
  - the search index schema and tokenizer versions (`v{schema}-t{tokenizer}`);
  - whether a background rebuild is running, with its progress (§8).

  These are the numbers a bug report needs, and the reason an upgrade might reindex.
- **This installation** (folded):
  - how it's deployed: Docker (image tag and digest when the image sets them), Unraid, Windows service, Windows portable, Linux tarball or systemd;
  - the OS, CPU cores, memory and time zone;
  - when it started, and the uptime;
  - the **data directory** (copyable), with sizes for the database, indexes, cold store and logs, and the free space left.
  - A FUSE or network filesystem warning (§11) also shows here, above the folded parts, so it's seen without opening one.
  - From v0.6: each worker's and companion's version, flagging any that don't match the coordinator.
- **Updates:**
  - **Status:**
    - the update setting (Off, Check and notify, Install automatically), or the last check's result;
    - **Check now**, which runs the update engine's signed check (§12.2: one request for the channel's signed manifest, through your egress settings, sending nothing about you);
    - the result: "You're up to date", or "0.5.3 is available · What's new".
  - **How to update, for this installation:**
    - Docker: the `docker pull` and recreate commands;
    - Unraid: "Apply update" on the Docker tab;
    - Windows: the MSI download link;
    - tarball: the download link and the `systemctl restart` line.

    When automatic updates are on, About shows when the next install is due. **Update settings** links to Settings → Updates (§10.10.14, §12.2).
- **Help and community:** each link opens in a new tab, with an external-link icon and "(opens in a new tab)" for screen readers, and `rel="noopener noreferrer"`. The URLs come from the build's `repository` field (`Cargo.toml`), so a fork points to its own repository. The address comes with `/system`: while the server doesn't answer, About shows the lockup, the sentence and this tab's own build id, and says that the version and the links are missing. The first five are in the first view, the rest under this heading:
  - **GitHub repository**
  - **Source code for this version:** the exact tag, or the commit for a nightly or a fork. This is the AGPL's offer of source to network users (`owner-decisions.md` §2.12).
  - **Documentation** (`docs/` in the repository, and the Syntax guide in the app)
  - **Release notes**
  - **Report a problem** goes to the report under Diagnostics first. It shows exactly what will be prefilled into a new GitHub issue: the version info and the diagnostics block, with no secrets and no torrent names (§12.1). It's sent only if you submit it on GitHub. Text too long for a URL is copied to the clipboard instead, with a note to paste it.
  - **Request a feature** and **Discussions**
  - **Report a security issue**, which links to the repository's private vulnerability reporting, not to public issues.
- **Privacy: "No telemetry, ever."** Below that, a short list of **everything Lodestar connects to**, each with its current state and a link to its setting:
  - the DHT and peers (on; paused, it still answers other nodes);
  - trackers (on, with how many are asked for seeder counts; pausing the crawler stops the lookups);
  - sources and plugins that are running and connect out (§18);
  - blocklist subscriptions (§20.13), and when one was last fetched;
  - integrations and notification channels: how many are set up, as delivery would use them;
  - updates (on or off, and when it last checked);
  - companions (§18.10): how many are installed and how many you added, all of which make connections of their own;
  - workers (§19): on while the cluster port serves, and how many have joined.

  Each row says what this server really does, from what runs and not from what is asked for ("Trackers: On · 10 enabled"). Two things on the list run without your choice: the DHT, which is what Lodestar is, and the lookups at the built-in trackers, which Settings → Trackers turns off. `crates/lodestar/tests/connections.rs` names the row of every source file that opens a connection, and fails for one that has none.
- **Diagnostics:**
  - the copyable diagnostics block: versions, OS, deployment, settings sources and which settings were changed (names only, never values of secrets), the logging presets, and recent error counts;
  - **Download diagnostics** (that block plus the last 24 h of logs, with torrent details and the opt-in kinds always removed; §12.1).
- **Licences and credits:**
  - **Lodestar's own licence**, with its full text. It's **AGPL-3.0-or-later** (owner's decision §2.12). The brand artwork has its own notice (`brand/LICENSE.md`).
  - **Open-source components:** every Rust crate and npm package in the shipped build, with its version, licence and full licence text.
    - The list is searchable and loads lazily: a content-hashed `licenses.json` generated at build time with no new dependency:
      - Rust: `cargo metadata --filter-platform <target>` for each shipped target, so platform-only crates drop out (for example `webpki-root-certs`, CDLA-Permissive-2.0, which only wasm targets use);
      - npm: the packages bundled into the UI build, taken from the Vite/Rollup build's module graph (a small build plugin that writes the bundled package list), and their licences read from `package-lock.json` and each package's files.
    - Packages with no licence field go in a reviewed overrides file (`licenses.overrides.json`) that records the licence file they ship. For example, `svelte-toolbelt` (through bits-ui) ships an MIT LICENSE.
    - CI fails the build if a **shipped** component has no licence, or one outside the allowlist (owner's decision §2.12). Dev-only and build-only tools aren't checked.
  - **Fonts:** Atkinson Hyperlegible Next and Mono, © Braille Institute, SIL Open Font License (the licence travels with the font files, as the OFL requires).
  - **Icons:** Phosphor (MIT).
  - **Brand artwork:** credited per the brand pack.
- **States:**
  - **Loading:** a skeleton of the version block. Everything else on the screen comes from the same single `GET /system`.
  - **If the update check fails,** the error says why ("GitHub didn't answer within 10 s") and how to retry. The rest of the screen stays usable.
  - **If the server is unreachable,** About still shows the UI's own build id and version from the bundle, so you can tell what you're looking at.
- **Performance:** About is part of the Settings chunk. `licenses.json` and the release notes load only when their sections are opened.

#### 10.10.14 Updates
**Settings → Updates** (`/settings/updates`, System group) sets how Lodestar updates itself (§12.2). About shows the version and links here.

- **Status card, at the top:**
  - "Lodestar 0.5.2 · up to date · checked 2 h ago", with **Check now**;
  - or "0.5.3 available (Fix, security) · installs tonight at 03:00 · **Install now** · Skip this version";
  - or an install in progress, with its steps (downloading → verifying → installing → restarting → checking health) from the `updates` SSE topic.

  After a rollback, the card says what failed, what was restored, and what to do next.
- **How to update:** a radio group with one line of consequence each:
  - **Off:** Lodestar never contacts GitHub. Check now still works when you press it.
  - **Check and notify:** "You'll be told about new releases. Nothing installs without you, unless you turn on Always install security fixes."
  - **Install automatically.** On Docker and Unraid there's a fourth choice, **Container image updates**: "Use this if Unraid's auto-update or Watchtower updates the image".

  Choosing automatic opens the level choice directly under it:
  - **Fixes only** (recommended): "Bug and security fixes. No data migrations."
  - **Fixes and features:** "May migrate data, with a snapshot first, or rebuild the search index in the background."
  - **All releases:** "Includes major releases. Releases that need manual steps still wait for you."
- **Always install security fixes:** a toggle with its consequence.
  - Under **Install automatically**, it's on by default.
  - Under **Check and notify**, it's off by default, and its label says it installs security releases without asking.
  - It's hidden under Container image updates and Off.
- **Advanced** (closed by default): channel (Stable / Beta / Nightly; changing it opens a dialog), wait after a release, install window, allow index rebuilds, and what to be notified about.
- **Release notes:** each available release with its level badges (Fix, Feature, Major, Security, Manual steps), its date and its notes. "Read on GitHub" opens in a new tab.
- **History:** the last updates as a table (version, level, date, result: installed / rolled back / skipped, with the reason).
- **Roll back to 0.5.2** sits in the Danger zone (§10.10.7), with what it restores and how many torrents would be lost. If it doesn't happen, the screen says so in those words, with the reason and what to do; it never reads as a failed install. One that Windows has to finish shows a notice until then.
- **Notices** at the top of the screen, also shown in the Overview's Needs attention:
  - **"Installed under a revoked signing key"**, with Install now;
  - **"Your system clock looks wrong"**, saying in which direction, because update checks depend on it;
  - **"Update trust data is damaged"**, which blocks new installs until it's fixed (§12.2).
- **Pause automatic updates** for 1, 7 or 30 days. While paused, a status line shows with Resume.
- **When this installation can't update itself** (a `noexec` volume, a read-only install, or a package manager), the automatic options are disabled. The reason is shown in text next to them ("Your data volume is mounted noexec"), with the fix.
- **Elsewhere:**
  - the Overview's Needs attention shows available, failed and rolled-back updates, plus a pending install with its time;
  - the status pill shows "Updating…" during an install;
  - the restart overlay (§10.10.6) is reused for the restart step.

### 10.11 Component inventory (one canonical primitive per role)
- **Controls and fields:** Button (primary / secondary / quiet / danger × dense / default, with a loading state), IconButton, Field (Input, Select, Combobox, Textarea, Checkbox, Radio, Toggle, Slider, RangeInput with units), SegmentedControl.
- **Labels:** Tag/Badge, Chip (removable), Kbd, Mono (identifier text), RelativeTime (with an absolute-time tooltip and text).
- **Overlays:** Tooltip, Popover, Menu, Dialog, Drawer/Sheet.
- **Help:** HelpLink (a screen's link to its guide chapter) and TermHelp (the "What's this?" control and its popover), §10.14.1.
- **Feedback:** Toast, Banner (info / success / warning / error, icon + text), Skeleton, EmptyState.
- **Lists and tables:** Table (sortable, sticky, column chooser), VirtualList, Tree (virtual, ARIA).
- **Data display:** KPI, CategoryBar (composition), HBarList, Histogram (+ brush), Sparkline, LineChart (uPlot wrapper), DataTableAlternative.

Rules (`application-interface-design`):
- Shared primitives live in `web/src/lib/ui`; feature compositions live in `web/src/lib/features/*`; dependencies only point one way.
- Variant names are semantic, and geometry comes from tokens.
- Each shared primitive gets keyboard and state tests.
- Promote a new primitive only after the same pattern appears in two places.

### 10.12 Data display contracts (`data-visualization-design` spirit; `analytics-chart-selection` craft)
- **Metric contracts** live in `docs/metrics.md`:
  - seeders = max across sources within the freshness window;
  - trackers reporting = trackers with s + l + c > 0 out of m checked;
  - size = bytes, displayed in **IEC units (KiB/MiB/GiB)**, labelled consistently;
  - ingest rate = new stored torrents per hour, not harvested hashes.
- **One formatter per metric** (`Intl.NumberFormat`), used in facets, rows, the drawer, tooltips, tables and KPIs.
- **Sizes the user types keep the unit they typed** (UI review U12, accepted under owner-queue item 17.6, delegated by `docs/owner-decisions.md` §2.69, rather than a units preference):
  - Lodestar shows sizes in IEC units, as above.
  - A size the user types now, in the query bar, a facet's typed value or natural phrasing, means what was typed. `10gb` and "over 10 GB" mean 10 GB (10 × 1000³ bytes), and `10GiB` means 10 × 1024³. This covers `size:` and `largest:`. `piece:` stays 1,024-based, because piece lengths are powers of two (`piece:16MB` is 16 MiB).
  - **Only the user's own text echoes the typed unit.** The active-filter chip and the `/search?q=` URL repeat what the user typed ("Size: 10 GB or more", `size:>=10GB`). That echo is the user's text, not a measured size, so it doesn't pass through `formatBytes`. Every measured size stays IEC (`docs/metrics.md`, "never SI").
  - **Stored query text is always canonical.** Anything the server stores is written by the printer in bytes or IEC units, which every release reads the same way: §20 filter rules and their `unless` queries, allow entries, and alerts (already stored as AST JSON in bytes). So `size:<1GB` is stored as `size:<1000000000`, and a rollback to an older release reads the same set. No content-safety rule can widen or narrow when the user changes releases. The single-letter forms (`1.5G`) follow the same rule.
  - **Two readings, chosen by where the text comes from.**
    - The **typed-unit reading**, where `KB/MB/GB/TB` count in 1,000s, applies only to text the user types now: the query bar, typed facet values, natural phrasing and `/search?q=` URLs.
    - Stored query text is always parsed with the **stored-text reading**, where `KB/MB/GB/TB` stay 1,024-based, as before.
    - Before FX-6-I9 (#350), the printer wrote `KB/MB/GB/TB` into stored filter rules, `unless` queries, classification rules, allow entries and override scopes. That text keeps its match set, with no migration.
    - A rollback is safe too, because the new printer writes only bytes or IEC units.
  - **X-units-typed's scope:**
    - the parser accepts the typed units;
    - the printer writes canonical stored text;
    - the UI and URL echo the typed unit;
    - a test checks that a rule saved after the change matches the same set when the previous parser reads it.
    - a test checks that a stored rule `size:<1GB` still matches under 1 GiB after the change.

    It owns `docs/query-language.md`'s grammar and changes the rule `docs/decisions/2026-11-01-FX-6-I9.md` states, "every parser version reads both spellings as 1024-based", for typed input only. A hand-written `/search?q=` link or API call that uses GB reads about 7% smaller after the change. That is an ordinary search, not a stored rule.
- **Null ≠ zero:** never scraped → "—"; a real 0 → "0"; estimates → "≈"; sampled → "≈" + a note.
- **"≈" and binary units are explained once** (UI review D10):
  - The first time an account sees an estimate or a GiB size, a one-line note explains it, with **Got it**: "≈ means an estimate. GiB counts in 1,024s, so 1 GiB is about 7% more than 1 GB."
  - Dismissing it is saved per account, like a preference (§10.10.1).
  - After that, the sign carries a "What's this?" popover (§10.14.1).
- **Dates:** relative in rows, absolute in the drawer and in tooltips. The timezone is a setting, and the dashboard shows which one is in use.
- **Histograms:** explicit, consistent bins (size uses log bins with labelled edges), zero baselines, and empty bins shown as empty.
- **Validation hooks:** `data-testid` on counts, KPIs and chart containers; deterministic ordering; filter state held in the AST; stale responses can't overwrite newer ones.

### 10.13 Accessibility (WCAG 2.2 AA)
- **Structure:** landmarks, a heading hierarchy, and a "Skip to results" link.
- **Widget patterns:**
  - Results are a listbox/grid with roving tabindex.
  - The query box follows the combobox pattern, and the file tree follows the tree pattern.
  - Dialogs trap focus and restore it on close; nothing else traps focus.
  - Focus is always visible.
- **Announcements:** result counts and new results go to a polite, throttled `aria-live` region.
- **Shortcuts:** single-key shortcuts (`j/k/o/c/s/x`) only fire when focus is outside text inputs, and can be **turned off or remapped in Settings** (WCAG 2.1.4).
- **A key that launches another program asks first** (UI review U33, accepted under owner-queue item 17.8, delegated by `docs/owner-decisions.md` §2.69, rather than turning single-key actions off by default):
  - Today only the Open magnet action does this, `o` by default or whatever key it's remapped to. It hands the magnet to whatever desktop app handles magnet links.
  - Its first use asks: "Open this magnet in your torrent client? The `o` key hands magnet links to the app your system uses for them." The choices are **Open, and don't ask again** and **Cancel**. Cancel does nothing.
  - The answer is saved per account. Settings → Keyboard can turn the question back on.
  - Keys that stay inside Lodestar (`/`, `j`, `k`, `c`, `x`) never ask. `s` doesn't ask either: it sends to a client the user has already set up.
- Supports 200% zoom and text-spacing overrides, 44 px targets on touch, and reduced motion.
- **Not colour alone:** the composition bar has an accessible text summary and visible dominant-share text, and status uses icon + text.
- axe-core runs in CI on every screen and in every theme.

### 10.14 UX writing
- **Labels:** outcome-oriented ("Copy magnet", "Send to qBittorrent", "Create alert", "Show 12 new results").
- **Truthful states:** "Never scraped", "Seen 3 h ago", "≈ 2.4M", "Reported by 4 of 20 trackers checked", "First seen during backfill".
- **Errors:** what happened, then what to do.
- **Empty states** offer one next step.
- No AI-copy clichés and no placeholder names.
- **Glossary** in `docs/ui-glossary.md`, used consistently: torrent, file, resolved title, raw name, discovered, last seen, seeders, trackers reporting, junk, version group, clone, alert.

#### 10.14.1 Help in the app
UI review D8, U30 and U31. The plan above covers labels and errors. This section covers teaching: the §10.0 reader learns a term where they meet it and never has to leave the app to search the web.
- **Every screen links to its help.** The page header carries a "Help" link that opens that screen's chapter in the in-app `/help`, which fetches nothing. The chapters follow the guide (`docs/user/`, written under owner decision §2.14 and the `user-docs` skill). Settings fields keep their "Learn more" links (§10.10.4), which point into the same chapters.
- **`/help`** is the help landing inside the app:
  - a search box over the help topics and the term explanations (`help.term.*`, below);
  - the guide's chapters by task: getting started, finding and downloading, alerts, "Is it working?", settings and safety, and "Something's wrong";
  - the keyboard and syntax guides.

  It's a lazy route with its own chunk, outside the Search budget (§10.1). HelpLink and TermHelp sit on Search too, so they count against its budget and stay small. It's in the overflow menu (§10.3) and the command palette ("Help: …"). Settings search offers it when nothing matches (§10.10.3).
- **Links from `/help` into the full guide on GitHub** open in a new tab, the way About's links do (§10.10.13), and take their address from the build's `repository` field, so a fork points to its own guide. Nothing is fetched until the user follows one, so the system stays offline by default (`docs/owner-decisions.md` §1.2.3).
- **"What's this?"** (TermHelp, §10.11):
  - The first use of a glossary term on each screen carries a small "What's this?" control: junk, unverified, backfill, composition, trackers reporting, clone, "≈" and the like.
  - It opens a popover with a plain one- or two-sentence explanation and a link to the term's help topic.
  - It works by click, tap and keyboard, never hover only.
  - It appears once per screen, so dense rows and tables aren't dotted with it.
  - The text is a message key per glossary term (`help.term.<key>`, the key from `docs/ui-glossary.md`). It's written for the §10.0 reader under the `user-docs` skill, not copied from the glossary's definitions, which are written for the people building the app.
- **Help text follows `user-docs`:** plain and matter of fact, why before how, and the safe choice first.

### 10.15 Responsive behaviour (`responsive-layout`; Fluent reference ranges, switching where the composition actually needs to change)

| Range | Composition | Techniques |
|---|---|---|
| xxx-large ≥ 1920 / xx-large 1366–1919 | Rail + results + persistent drawer (3 regions); results get extra width, and prose stays capped | Resize |
| x-large 1024–1365 | Rail + results; the drawer **overlays** the results (560 px) and keeps the list visible | Reposition |
| large 640–1023 | Rail collapses into a "Filters (3)" button that opens a left sheet; drawer overlay is 480 px or full width | Show/hide, re-architect |
| medium 480–639 / small 320–479 | One column with a sticky query bar. **Filters open in a bottom sheet with staged "Show 1,284 results"** (the live count is on the button). Detail opens as a full-screen view with Back. Table density falls back to Compact. Bulk actions move to a bottom bar. | Re-architect, reflow |

- Container queries let the result row and drawer adapt to their own width.
- **Test widths:** 320, 390, 768, 1024, 1366, 1920, 2560. Also check long names, CJK text, 200% zoom, an empty index and 50k-file trees.

### 10.16 Keyboard map
| Key | Action |
|---|---|
| `/` | Focus search |
| `j` / `k` | Move selection |
| `Enter` | Open detail |
| `o` | Open magnet in the torrent client (asks on first use, §10.13) |
| `c` | Copy magnet |
| `s` | Send to client |
| `x` | Select row |
| `Esc` | Close / clear |
| `⌘K` | Command palette |
| `?` | Shortcut sheet |

Single-key shortcuts can be turned off or remapped (§10.13).

### 10.17 Review and validation process
- **`design-review`** runs at the end of each UI milestone, with findings reported as blocking / important / polish. Blocking findings gate the milestone.
- **`analytics-validation` matrix** against a fixed fixture dataset:
  - result count = sum of disjunctive-facet expectations, computed independently from SQL and Tantivy;
  - histogram bins reconcile to source counts;
  - **Insights reconciliation** (metric contracts in `docs/metrics.md`):
    - per-hour/day "stored" and "searchable" rollups equal independent `COUNT(*)` over `torrents` (by `discovered_at` for stored; by the first `index_watermark_hour` row covering each id for searchable);
    - "Searchable torrents" equals the Tantivy document count at the last commit;
    - funnel stages never increase from one stage to the next within a cohort;
    - per-cohort harvested = Σ(terminal reasons) + in-progress;
    - event-time totals equal Σ hourly rows after daily compaction (compaction loses nothing);
    - Discover/Fetch counters equal the Prometheus `/metrics` counters within one flush interval;
    - `rollup --repair` restores exact stored/searchable counts after a simulated crash;
    - each drill-through from Insights lands on a page (Search or a stage page) whose counts match the clicked mark;
  - filter, brush and reset sequences restore the baseline.
- **Playwright tests:**
  - visual snapshots for each breakpoint × theme × density;
  - keyboard-only end-to-end flows (search → open → send; save alert; first-run wizard);
  - a reduced-motion run.
- **Gates:** axe-core, `size-limit` budgets, and Lighthouse CI (LCP/INP/CLS).
- **Brand asset gates:**
  - `SHA256SUMS.txt` verifies the source pack;
  - the pipeline fails if any processed scene is over 45 KB (AVIF 540w) or any image lacks `width`/`height`;
  - a size-limit check confirms no brand raster is in the first-load bundle;
  - a visual snapshot of every illustrated state in light/dark at each breakpoint;
  - a check that illustrations are hidden when "Show illustrations" is off or `Save-Data` is set.
- **Theme gates:** the theme compiler's contrast and ΔE checks for all 48 themes; Playwright snapshots of the key screens in Riverstone light/dark plus a rotating sample of 6 other themes per CI run (all 48 nightly); axe run per theme nightly; a test that the pre-paint script causes no flash of the wrong theme.

### 10.18 Colour and theming

**Default/official palette: Riverstone** (as supplied)

| Token | Light | Dark |
|---|---|---|
| background | `#F3F6F5` | `#141F25` |
| surface | `#FFFFFF` | `#22313A` |
| text | `#243C44` | `#E5EEED` |
| primary | `#527F91` | `#85AFC0` |
| accent | `#829F8A` | `#A0C3A7` |

Categorical (official, as amended): `#527F91` `#829F8A` `#C4A765` `#BF8173` `#8C9BA7` **`#9381B6`**. Seafoam `#92A9A0` was replaced by a muted plum. You suggested `#9C8AA5`; it fixes normal vision but nearly matches slate under deuteranopia (ΔE_ok 0.9). `#9381B6` (OKLCH 0.64 / 0.08 / 300°) keeps every pair at ΔE_ok ≥ 5 under normal vision (weakest: sage vs slate, 5.1) and is ≥ 3:1 on both surfaces (no light-mode data variant needed). **Correction (2026-10-22):** the earlier claim of ≥ 5.5 under deuteranopia and protanopia was wrong. Measured in the palette work (PR #37), the weakest pair falls to about 3.3–3.6 under deuteranopia. The owner kept the palette as chosen; the non-colour cues below carry the difference. The brand files `tokens/colors.json`/`theme.css` get the same update.

**Contrast audit of the supplied values (WCAG 2.x):**
- **Dark mode passes everywhere it's used.** Text 14.2:1 on background; primary 7.1:1; accent 8.7:1; every categorical colour ≥ 3.06:1 on surface.
- **Light-mode text passes:** 10.7:1 on background, 11.6:1 on surface.
- **Light-mode `primary` (`#527F91`) is just short for normal-size text:** 4.02:1 on background and 4.37:1 on surface. White text on a primary button is 4.37:1. All of these need 4.5:1.
- **Light-mode `accent` (`#829F8A`) is 2.65–2.89:1.** That fails text (4.5:1) and UI boundaries (3:1). It's fine as a fill behind `text` (4.03:1, which passes for large or bold labels) or as decoration.
- **4 of the 6 categorical colours are under 3:1 on the light surface:** `#829F8A` 2.89, `#C4A765` 2.32, `#8C9BA7` 2.85, `#92A9A0` 2.50.
- **Originally, two categorical colours were near-duplicates:** sage `#829F8A` vs seafoam `#92A9A0` (ΔE_ok ≈ 1.9; ≈ 1.5 under colour-vision deficiency). This is now **resolved** by the plum replacement above. The remaining weakest pair under normal vision is sage vs slate (ΔE_ok ≈ 5.1). Under deuteranopia the weakest pair is sage vs terracotta at about 3.3–3.6 (PR #37's measurements). The owner kept the palette (2026-10-22), and the non-colour cues below carry the difference.

**Resolution: keep the official values as the brand values; derive role tokens for anything that must pass.** Text, buttons and data marks use **ink/data variants** that keep each hue and only shift its lightness in OKLCH.

| Derived token | Riverstone light | Riverstone dark | Rule |
|---|---|---|---|
| `primary-ink` (links, primary buttons, focus ring) | `#4A7789` (4.5:1 on bg; white on it 4.89:1) | `#85AFC0` (as supplied) | ≥ 4.5:1 on bg and surface |
| `primary-content` (text on primary) | `#FFFFFF` | `#141F25` (7.1:1) | higher-contrast of surface/background |
| `accent-ink` (accent text/icons) | `#5B7763` (4.53:1) | `#A0C3A7` (as supplied) | ≥ 4.5:1 |
| `accent` fill (selected chips, tints) | `#829F8A` with `text` on it | `#A0C3A7` with `background` on it | label contrast ≥ 4.5:1 or large/bold |
| `muted-text` (meta, captions) | `#567079` (4.84:1 bg / 5.26:1 surface). The brand `muted` `#61787D` is only 4.30:1 on background, so it's used on surfaces only. | **`#B2C3C5`** (brand token; 9.19:1 / 7.34:1) | ≥ 4.5:1 on both |
| `field-border` (inputs, essential boundaries) | `#82909C` (3.01:1 bg / 3.27:1 surface) | `#8C9BA7` (5.88:1 / 4.69:1) | ≥ 3:1 on bg and surface; a grey in every theme: the slate, or the text's hue when the theme's slate is a colour |
| `divider` (decorative separation only) | **`#DCE4E1`** (brand `border`) | **`#354851`** (brand `border`) | no minimum; never the only cue |
| `brand-star` (logo/compass star only, never a UI state colour) | `#D49A4A` | `#E0A95F` | brand-only; not used for meaning |
| `hover` / `selected` tint | `#F1F5F6` / `#E7EDF0` | `#2A3B45` / `#30434D` | text on top ≥ 4.5:1 (8.7–10.6:1) |
| `info` | = `primary-ink` | = `primary` | always icon + text; the first categorical colour's ink in a theme whose primary is within ΔE_ok 8 of its warning, if that is further from it |
| `success` | = `accent-ink` | `#A0C3A7` | always icon + text |
| `warning` | `#896D2A` (from `#C4A765`) | `#C4A765` (5.78:1) | ≥ 4.5:1 |
| `error` | `#B45253` (terracotta shifted ~12° redder, more chroma) | `#DC8080` (4.75:1 surface) | ≥ 4.5:1; distinct from the software-category colour |
| data marks (light) | `#527F91` `#7E9B86` `#AE9150` `#BF8173` `#8796A2` `#9381B6` | supplied values (`#9381B6` for slot 6) | ≥ 3:1 on surface |

**daisyUI 5 mapping:** `base-200` = background (the page), `base-100` = surface (panels, rows, drawer), `base-300` = divider, `base-content` = text, `primary` = `primary-ink`, `primary-content`, `accent`/`accent-content`, `neutral` = `#8C9BA7`-family, and `info`/`success`/`warning`/`error` from the derived tokens. Charts read `--data-1 … --data-6` and `--data-other`.

**Category → colour mapping (6 slots for 10 categories):** facets and filters keep all 10 categories. Colour encodes **6 groups plus a neutral "Other"**, which also keeps the composition bar easy to read.

| Slot | Colour (light data variant) | Group (categories) |
|---|---|---|
| 1 | `#527F91` blue | Video |
| 2 | `#C4A765` → `#AE9150` ochre | Audio |
| 3 | `#BF8173` terracotta | Software & executables |
| 4 | `#8C9BA7` → `#8796A2` slate | Documents (document, ebook, subtitle) |
| 5 | `#829F8A` → `#7E9B86` sage | Images |
| 6 | `#9381B6` plum | Archives & disc images |
| — | `muted-text` grey | Other |

With the plum swap, all six colours are distinct under normal vision. Under colour-vision deficiency some pairs come closer (see above), so colour is never the only cue:
- a **2 px surface-coloured gap** between segments;
- **fixed segment order** (Video, Audio, Images, Documents, Archives, Software, Other);
- visible dominant-share text ("82% video");
- an accessible text summary;
- the sorted bar list with names in the drawer;
- a **"High-legibility data" option** that adds subtle patterns to segments.

**Theme collection: 24 families × light + dark = 48 themes.** All use Riverstone's schema and are compiled and gated identically. Families based on community palettes keep their original licences (MIT/open) and credit them in `docs/themes.md`.

| Group | Families |
|---|---|
| Official | **Riverstone** (default) |
| Accessibility | High Contrast (AAA 7:1 text), Okabe-Ito (colour-vision-safe categorical set), Paper & Ink (near-monochrome) |
| Community-inspired | Nord, Solarized, Gruvbox, Catppuccin (Latte/Mocha), Rosé Pine (Dawn/Main), Tokyo Night (Day/Night), Everforest, Kanagawa (Lotus/Wave), Dracula (Alucard/Dracula), One (Light/Dark), Ayu |
| Originals (muted, Riverstone-adjacent) | Tidewater (cool blues), Sandstone (warm neutrals), Moss (greens), Ember (rust/clay), Lavender Field (dusty purples), Graphite (cool greys, minimal accent), Sepia (low-blue reading), Midnight OLED (true-black dark / "Daylight" light), Rosewood (dusty rose; the 24th family, owner-approved 2026-10-22) |

**Theme compiler** (`web/scripts/themes.ts`, runs at build time):
- **Input:** `themes/*.json` in the exact Riverstone schema.
- **Derivation:** OKLCH lightness shifts, so hues are preserved, with two exceptions: the field border of a theme whose slate is a colour, and info in a theme whose primary is close to its warning (both in the table above). Inks for primary/accent/status, muted text, field border, divider, tints, primary-content, light/dark data variants, and the error hue shift.
- **Gates (the build fails on any):**
  - text ≥ 4.5:1 on background and surface (High Contrast requires ≥ 7:1);
  - every `*-ink` ≥ 4.5:1, and info, warning and error too;
  - field border and focus ring ≥ 3:1 on background and surface;
  - every data colour ≥ 3:1 on surface;
  - info against warning ΔE_ok ≥ 8: a warning in a custom theme's report, and a unit test for our own themes;
  - categorical minimum pairwise ΔE_ok ≥ 5 under normal vision. Below that it's a warning, plus a deuteranopia/protanopia simulation report. Riverstone is grandfathered with the mitigations above.
- **Output:**
  - Riverstone light + dark go into the **critical CSS** (~1.5 KB).
  - All other themes go into **`themes.json`** (~5 KB gzipped), fetched lazily the first time you open Appearance or switch themes, then applied as CSS custom properties on `:root`. It doesn't count toward the 20 KB CSS budget.

**Theme selection UX (Settings → Appearance, plus a command-palette action "Change theme"):**
- **Mode:** System / Light / Dark. System follows `prefers-color-scheme` and switches live. Choosing the family and the mode are independent, and there's an advanced option to pick different families for light and dark.
- **Picker:** a radio group of preview cards, each showing a mini result row, chips, a composition bar and a button drawn with that theme's tokens. It's keyboard-navigable, the name is text (not only a swatch), and there's a "Contrast: AA / AAA" badge. Selecting a card applies it instantly, previewing the whole UI; Undo is available.
- **Filters** for the picker: All, Light-first, Dark-first, Accessibility, Originals, Community.
- **No flash on load:** a tiny inline pre-paint script (< 1 KB) reads the theme id and cached variables from `localStorage` and sets them before first paint. The choice is also saved to the server settings so it follows the account across devices.
- **Custom theme:** duplicate any theme or start from the schema. You edit the 5 base colours + 6 categorical colours, with a **live contrast report** (pass/fail per derived token, colour-blind simulation), and can import/export JSON in the Riverstone schema. Saving a theme that fails AA needs an explicit "Use anyway" and shows a persistent warning badge on the picker card.

### 10.19 Brand assets (`Lodestar_Final_Assets`)
**Pack contents** (all 63 files verified against `SHA256SUMS.txt`):
- **Tagline:** "Every node is a new discovery".
- **`brand/`:** brand board (reference) and the mascot master (1254² transparent PNG).
- **`logos/`:** horizontal, stacked and wordmark lockups in light/dark (transparent PNG).
- **`icons/`:**
  - compass symbol as **SVG (509 B each, light/dark)** plus PNG 64–512;
  - mascot app icons in light/dark (256/512/1024) and full mascot (256/512/1024).
- **`favicons/`:** `.ico`, PNG 16–512 (the compass on a dark disc), apple-touch, android-chrome, `site.webmanifest`.
- **`tokens/`:** Riverstone `colors.json` and `theme.css`.
- **`visuals/`:** 14 opaque **724×1086 portrait PNGs (~1.0–1.25 MB each)** covering 9 states in light and dark. Aliases are intentional (`found_nodes` → `searching_crawling`, `offline_idle` → `welcome_onboarding`).

**Repository placement:**
- Originals go in `brand/source/`, committed as plain files (under GitHub limits; LFS is blocked by the cloud proxy), with `SHA256SUMS.txt` kept and checked in CI.
- Processed outputs are generated into `web/static/brand/` and embedded in the binary.
- Brand tokens go in `web/src/lib/theme/riverstone.json`, which also seeds the theme compiler.

**Asset pipeline** (`web/scripts/assets.ts`, uses `sharp`, runs at build time and is cached):
- **State scenes:** AVIF and WebP at 360 / 540 / 724 px wide, served via `<picture>` + `srcset` with explicit `width`/`height` (no layout shift), `loading="lazy"` and `decoding="async"`.
  - Target ≤ 45 KB per AVIF at 540w.
  - All 14 originals (~15 MB) become ≈ 1–1.5 MB of variants in the binary.
  - **Never part of the 100 KB first load.**
- **Logo lockups** (raster today): trimmed and converted to AVIF/WebP at 1× and 2× of their display sizes (e.g. a 240 px wordmark → ~5 KB). **Request:** vector SVG versions of the wordmark, horizontal/stacked lockups and the mascot. When they arrive they replace the rasters automatically, giving sharper output and smaller files.
- **Compass SVG:** minified and converted so its fills read CSS variables (`--brand-surface`, `--brand-primary`, `--brand-accent`, `--brand-star`), with the Riverstone values as fallbacks. One inline mark then adapts to all 48 themes, at ~0.5 KB.
- **Icons for packaging:**
  - Windows: a multi-resolution `.ico` (16–256) made from `mascot_app_dark_256`, used for the MSI, service, tray and Start-menu shortcut.
  - macOS `.icns` for later.
  - The 256 px PNG for the Unraid CA template `<Icon>` (served from the repo's raw URL).
  - The README header uses the horizontal lockup in light/dark via `<picture>` + `prefers-color-scheme`.
- **Favicons and PWA:**
  - The compass **SVG favicon** (with a `prefers-color-scheme` swap), the `.ico` fallback and the apple-touch icon go in `<head>`.
  - `site.webmanifest` is kept. Its icon paths are fixed to the served `/brand/favicons/…` location, and `theme-color` is set per theme with `<meta name="theme-color" media=…>`.
  - **Request:** a maskable (safe-zone) 512 px icon for Android installs.

**Where each asset is used** (`minimalist-visual-style`: imagery only where it supports comprehension or brand expression; `application-interface-design`: empty and error states explain the situation and offer one next step):

| Asset/state | Used in | Not used in |
|---|---|---|
| Compass mark (inline SVG) | Top-bar logo mark + product name in UI text; favicon; loading splash on very first boot | — |
| Horizontal / stacked lockup | First-run welcome, sign-in/setup-token screen, About, README, docs | App chrome, while working |
| Wordmark + tagline | Welcome and About screens | Search UI |
| Mascot app icon | Windows installer/tray, Unraid CA, PWA install, README badge | In-app UI |
| `welcome_onboarding` | First-run wizard step 1; `offline_idle` = crawler paused/idle full state | — |
| `searching_crawling` / `found_nodes` | Empty-index cold start (Search "The index is still growing" full-state version, when < 1k torrents); Insights "Starting up" state | Banners and rows |
| `indexing` | Index rebuild screen, bitmagnet import progress, first index build | — |
| `no_results` | Zero-result state, placed **after** the recovery suggestions in reading order | Partial/"≈" states |
| `connection_error` | API unreachable / server restarting full-page state; wizard network-check failure | Inline errors (banners stay text-only) |
| `updating_repair` | Upgrade/migration in progress, reindex blue/green swap, rollback, maintenance | — |
| `empty_state_explore` | Search idle with no query (alongside stats and recent searches), empty Discover/Alerts/Collections | — |

**Illustration rules:**
- **Copy and the primary action come first** in DOM and reading order. Illustrations are decorative (`alt=""`) because the message is always in the text next to them.
- **Framing:** a 12 px radius frame, no shadow or border glow, no animation (`motion-ui`), and never full-bleed page backgrounds (minimalist: no decorative backgrounds).
- **The variant follows the active theme's mode** (light/dark), not the OS setting. Non-Riverstone themes show the same Riverstone-toned art inside a neutral surface frame.
- **Responsive** (`responsive-layout`):
  - ≥ x-large: asymmetric two-column (art 5 / text 7 of 12 columns, vertically centred).
  - large: art 240 px tall above the text.
  - medium/small: art 160 px tall, and **hidden when viewport height < 600 px** (show/hide), so the next step stays above the fold.
- **"Show illustrations"** toggle in Appearance. It's off automatically in low-resource mode and when `Save-Data` is on.
- **Brand gold** (`brand-star`) appears only in the logo, compass and art. It's never used for status or data, so it can't be confused with the ochre "Audio" colour or warnings.
- **Typography:** in-app text uses Atkinson Hyperlegible Next/Mono. The lockups keep the wordmark as artwork, so brand fidelity holds where the logo appears.

**Tagline and copy:** "Every node is a new discovery" appears on Welcome, About, README and the empty-index state, not in working chrome. The brand board's description ("a DHT crawler and client that explores the distributed hash table…") seeds the README/About copy, edited for UX-writing rules.

## 11. Deployment

- **Allocator & size:** use **mimalloc** in all builds (musl's allocator is a severe bottleneck for multithreaded Rust). CJK segmentation dictionaries are an optional download on first enable, not embedded, so the base image stays at about 30 MB instead of 100+ MB.
- **Docker:** a multi-arch (amd64/arm64) image, static musl build on `distroless/static`. One container, with `/data` as a volume. Ports: `8090/tcp` (web) and `6881/udp+tcp` (DHT/peers). It supports `PUID`/`PGID`/`TZ`, and the `HEALTHCHECK` runs `lodestar healthcheck`. A `docker-compose.yml` example is included. The docs cover bridge networking with UDP mapping vs `network_mode: host` for better DHT reachability, plus IPv6.
- **Unraid:** a Community Applications template (`packaging/unraid/lodestar.xml`) with icon, WebUI `http://[IP]:[PORT:8090]`, `/mnt/cache/appdata/lodestar` → `/data`, and port mappings. Appdata belongs on the cache SSD/NVMe pool, not the array, because index I/O is random. The template uses the **pool path (`/mnt/cache/...` or the named pool), not `/mnt/user/...`**: `/mnt/user` goes through Unraid's FUSE `shfs` layer, which is slow for mmap-heavy workloads and risky for SQLite WAL. The app detects a FUSE/network filesystem at startup and warns. There's also an optional gluetun/VPN variant of the template. Defaults are `PUID=99`/`PGID=100` (nobody:users). Optional **split paths**: `/data/hot` (indexes + hot columns, must be on SSD/NVMe) and `/data/cold` (an attached `cold.db` holding file-tree blobs and the optional raw archive). Caveat: cold data is written continuously as torrents arrive, so putting it on the parity array keeps disks spinning and slows writes. The recommended layout is both on the cache pool, with only backups going to the array.
- **Windows:** an `x86_64-pc-windows-msvc` build. The **MSI** (cargo-wix) installs to Program Files, puts data in `%ProgramData%\Lodestar`, and registers a **Windows Service** (windows-service crate). It also adds firewall rules for the DHT port and a Start-menu shortcut that opens the UI. A portable zip with an optional tray icon covers non-service use, and a winget manifest is planned. **Code-signing** would avoid SmartScreen and Defender friction; it is deferred, so builds ship unsigned for now and the user guide explains the SmartScreen warning (`docs/owner-decisions.md` §2.23). The installer offers (opt-in, explained) a **Defender exclusion for the data directory**: real-time scanning of index segment and WAL writes can cut throughput several-fold. **Ephemeral-port exhaustion:** hundreds of short-lived outbound TCP metadata connections pile up in TIME_WAIT. The defaults (dynamic range 49152–65535, 120 s TIME_WAIT) cap sustained churn at roughly 130 new connections/s. Mitigations: a connection-rate limiter sized to the OS range, `SO_LINGER(0)` aborts for failed handshakes, and connection reuse where peers allow it. The dashboard shows a warning, with the `netsh int ipv4 set dynamicport` remedy documented. The service runs at **below-normal process priority** so desktop use stays smooth. Windows mmap semantics prevent deleting files that are still mapped, so segment garbage collection must retry deletes. CI includes a Windows soak test for merge/GC and hot-column remapping.
- Also: Linux/macOS tarballs and a systemd unit. One `config.toml` with environment-variable overrides (`LODESTAR_*`); most settings are editable in the UI and persisted in the DB.
- **CLI subcommands:** `serve` (default), `reindex`, `backup` (SQLite online backup; indexes are rebuildable), `import <dir|.torrent>`, `vacuum`, `healthcheck`, `stats`, `companion <list|install|remove|compose>` (§18.10; `compose` prints the Docker service for a companion), `worker --join <url> --token <t>` (§19: run as a remote worker).
- **Worker mode** (§19): the same image and binary. Docker: `lodestar worker` with `LODESTAR_JOIN`/`LODESTAR_TOKEN`; Unraid: a "Lodestar Worker" template variant; Windows: the installer's "Join an existing Lodestar" option, installed as a service. The coordinator's cluster port (default `8091/tcp`, mTLS only) is the only thing workers need to reach; the UI/API port stays private.
- **Companions** (§18.10): managed child processes on Windows and bare-metal Linux; on Docker/Unraid, generated compose services or pre-filled CA templates, plus auto-detection and auto-configuration. Managed-container mode via a restricted Docker socket proxy is advanced and off by default.

## 12. Security & operations

- First-run setup requires a **one-time setup token printed to the logs/console** (the Jupyter/Portainer pattern), so nobody else on the LAN can claim a fresh headless instance. It then creates an admin password (argon2). Session cookies. API keys for Torznab and integrations. Optional trusted reverse-proxy header auth. CSP and security headers. Rate limiting on the API.
- **Upgrades:** an automatic SQLite snapshot before any schema migration, with `lodestar rollback`. Store V12 records deleted swarm hashes, with when, in a journal independent of temporary filter holds. Each row is matched only in snapshots taken up to a day after it, and dropped after 91 days (the 90-day window plus that day), so the journal stays bounded. A pass that scrubs every snapshot it can purge drops the rows it read early; a failed purge or unlink keeps them, a snapshot of an unknown schema doesn't. A snapshot whose modification time can't be read is deleted as expired, and one dated ahead of the clock is redated to now ([retention decision](decisions/2026-10-26-soak-retention.md)). Docker tags: `x.y.z`, `x.y`, `latest`, `nightly`. Updates are off until you choose Check and notify or Install automatically. Automatic installs are graded by release level, signed, health-checked and rolled back on failure (§12.2). No telemetry, ever.
- **Cluster security** (§19.6): mutual TLS with a cluster CA created on first use; one-time join tokens (15-minute expiry); per-worker certificates with immediate revocation; workers receive only the have-filter, assignments, sealed credentials and leases; 0.5% re-verification sampling with quarantine and purge-by-worker.
- **Companion supply chain** (§18.10): a signed catalogue pinned per release, with SHA-256 and upstream signatures verified before anything runs. Every install needs confirmation; companions run with the least privilege, bound to localhost or the internal network; credentials are random and encrypted at rest.
- **Content safety (§20):** the child-safety core is **always on**, on every source, network and worker. Its **locked floor** (CS-1a/1b, CS-8a: torrents you confirmed or imported, plus their exact reposts) can't be removed, and CS-0a (too large to judge) is locked too. Every other core rule is **editable and can be switched off** behind guardrails: intent fixtures, protective-only actions, overrides over signed base rules, and, for any change that weakens protection, a plain-language effect warning (§20.11) and your password. No audit log is kept. Your **CSX-5 override list** can override everything except the locked rules, always after a mandatory **impact preview**. Hash-list matches are dropped; pattern matches are quarantined (hash + sealed name) for review. Nothing else is stored or indexed.
- Observability: `tracing` structured logs with torrent details off by default, a log file, a live log in the UI (§12.1), Prometheus metrics for every pipeline stage, and the built-in dashboard.
- Graceful shutdown flushes batches, commits the index and persists the DHT state. Crash-safe: SQLite is the source of truth, and the index catches up on startup from a `last_indexed_id` watermark.

### 12.1 Logging
Logs exist to diagnose Lodestar, not to record what it found. **You decide what gets logged, event by event and kind of data by kind of data. By default, logs contain no torrent specifics.** Identifying detail is a deliberate, time-limited choice. Logs leave the machine only when you download them.

- **You control what's logged at three levels.** Each is a preset you can refine:
  - **Events: what happens that gets a line.** Every line Lodestar writes is a **catalogued event** with a stable id (`dht.key_harvested`, `fetch.failed`, `api.request`, `auth.sign_in_failed`, `filters.rule_set_updated`, and so on). Each event has:
    - a component and a level;
    - a label and help (message keys);
    - whether it's on by default;
    - **the kinds of data it can carry** (below).

    Each event can be turned on or off.
    - **Verbosity is a preset over events:** Errors only / Warnings / **Normal** (info, the default) / Detailed (debug) / Everything (trace). It turns on every event at or above that level. Changing any single event makes the preset "Custom", and "Reset to preset" undoes that.
    - **Per-component levels** remain as a middle step: DHT, Fetch, Pipeline, Search, API, Sources, Filters, Integrations, Workers, Companions, Auth, and Libraries (third-party crates).
    - The **raw `tracing` filter string** stays as the expert option. It only reaches Libraries, because first-party lines are all catalogued events.
    - **A few events are required** and can't be turned off: start and stop, crashes, the setup token (§12), settings saved (field names only, never values) and restarts, disk-full and log-rotation failures, and the switch that turns data kinds on or off. Without them, a log can't explain itself. They carry no torrent data.
  - **Data kinds: what a line may contain.** Each kind is its own switch:

    | Kind | Default |
    |---|---|
    | info hashes | off |
    | torrent names | off |
    | file names and paths | off |
    | tracker and source URLs (passkeys always removed) | off |
    | search queries | off |
    | sign-in and API client addresses | **on**, since these are the admin's own and are useful for security |
    | peer addresses (connection-level only) | off |
    | sizes and counts | on, since they aren't identifying |
    | **peer activity** (a peer address with a torrent) | off; **opt-in only**, never set by a preset (below) |

    - **Presets set the switches:** **Private** (the default: only the two kinds marked on), **Hashes** (adds info hashes), **Full** (everything), and **Custom**.
    - A kind that's off is never written. Torrents appear as references (below), and other kinds as `[hidden]`.
  - **Outputs: where each line may go.** Each output (console, file, live log, Windows Event Log) has its own minimum level and its own data kinds, chosen as "Private" or "same as the file".
- **Turning on a kind that identifies torrents or people is time-limited.** That's hashes, names, paths, URLs, queries and peer addresses. You choose how long: **1 hour** (default), 24 hours, or until turned off. When the time runs out, those kinds turn off again and a required event records the switch. Temporary verbosity works the same way: "Detailed for 30 minutes" is the one-click choice in the live log (§10.10.12).
  - Turning the kinds off again offers **"Also delete log files that contain torrent details"**. Lodestar tracks which files were written while any identifying kind was on.
- **You can see the effect before saving.** The Logging screen shows **example lines** rendered from sample data (never real torrents) for the staged choices. It also shows an **estimated volume** ("≈ 40 MiB a day at today's rate"), from per-event counters that count even events that are off. The counters are atomics, so this costs nothing.
- **References, not identifiers.** With info hashes off, a line names a torrent as `ref:7f3a2c9e`. That's a keyed hash of its info hash under a random key made at each start and never written down. Lines from one run can be followed together, but a reference can't be turned back into a hash or matched against a public hash list. A restart starts new references.
- **Never logged, at any setting:**
  - **Passwords, API keys, feed tokens, cookies, secrets and sealed values.** The setup token is the one exception: it's printed at start until setup completes, and stops working after that (§12).
  - **The names or paths of quarantined, dropped or hash-listed items.** They stay sealed (§20.11: revealing one takes the warning and the password). Lines carry the rule id and a reference only.
- **Logged only when you opt in** (owner's decision §2.11): two things are off by default and stay out of the log unless you turn them on. They're stricter than the other data kinds:
  - **Peer activity:** a data kind that lets a line pair a peer address with a torrent ("peer 203.0.113.7:51413 had 7f3a… · fetch failed"). With it off, "No profiles of people" (§18.7) holds in the log as everywhere else, and connection-level lines may show an address only if peer addresses are on, never with what that peer has.
  - **Filter change details:** an event, `filters.change_detail`, that records which rule, term, exception, pack or list changed, and how (before and after). With it off, lines say only "filters: rule set updated (revision 42)", following the no-audit-log decisions (§1.8.8, §1.8.9). Even with it on, the items a change released are never named, because they're sealed (above).
  - **Both are opt-in for a limited time only:**
    - they're off by default in every preset, Full included;
    - turning one on shows a plain-language warning (below) and a duration of 1 hour (default) or 24 hours. There's no "until I turn it off";
    - a banner shows while either is on, with **Turn off now**.
  - **The warnings:**
    - **Peer activity:** "Lodestar normally never keeps which peer had which torrent. For the next hour, the log file will record it: a list of people's addresses next to what they share."
    - **Filter change details:** "Lodestar normally keeps no record of filtering changes. For the next hour, the log file will record each change you make to rules, terms, exceptions and lists."
  - **Where they go:** only the log file and the live log. They never go to the console, the journal or the Windows Event Log, because Lodestar can't delete those. A worker's peer activity stays in that worker's own log (§19: peer addresses never leave a worker).
  - **Files that contain them** carry a badge. **Download diagnostics** never includes them, and `redact=true` strips them like any identifying kind. Turning one off offers to delete the files written meanwhile.
- **Enforced where the line is written, not scrubbed afterwards:**
  - First-party code logs only through `log_event!(EVENT_ID, …)`.
    - Each crate declares its events in a static catalogue. The binary gathers the catalogues; there's no registry dependency.
    - Before formatting anything, an event checks one atomic bitset (its on/off) and bumps its counter. An event that's off costs a load and an increment.
    - A CI check refuses plain `tracing` macros outside tests in first-party crates, and refuses events that use fields they didn't declare.
  - Torrent hashes, names, paths, peer addresses, URLs and queries reach an event only through typed wrappers (`log::Torrent`, `log::Name`, `log::Path`, `log::Peer`, `log::Url`, `log::Query`).
    - Each wrapper renders according to its kind's switch for that output.
    - Each wrapper marks its field with its kind in the structured record.
  - Third-party crates (HTTP, TLS, Tantivy) are capped at warnings by default. URLs in their messages have query strings and passkeys removed.
  - **A canary test** runs the pipeline over fixtures with every event on and the **Private** preset. It fails if any fixture's hash (hex or base32), name, path, tracker passkey or peer address appears in any output: console, file, ring buffer, live stream or download.
    - **A second run** turns on one kind at a time and checks that only that kind appears.
    - **A third run checks the two opt-ins:**
      - peer-with-torrent and filter-change detail appear only while their opt-in is on, and only in the file and live log;
      - they're gone from every output once the opt-in's time runs out.
    - **A fourth run** turns on **Full plus both opt-ins**. It fails if any fixture secret (password, API key, feed token, cookie, tracker passkey, setup token after setup) or any sealed name appears in any output.
  - **The CI check also refuses:**
    - `#[instrument]` without `skip_all`, or a `skip(..)` that names every argument. `fields(x)` alone still records every argument;
    - **every** `%e` or `?e` field, checked by syntax, whatever the error type. Errors reach a log line only through the typed error wrapper (`log::Error`), which renders the error kind, and the message only when the error type is marked as free of names and paths.
  - **Turning an identifying kind or an opt-in off** (by hand, or when its time runs out) also purges or redacts the records in the ring buffer that carry it, so the live log stops showing them at once.
- **Where logs go:**
  - **Console (stderr):** always on, so `docker logs`, the systemd journal and Unraid's log viewer work. Text by default, JSON as an option. **The console stays on the Private data kinds even when the file has more turned on**, unless you choose "same as the file". Lodestar can't delete what the container runtime or journal keeps.
  - **Log file:** on by default, at `<data>/logs/lodestar.jsonl`, as structured JSON lines with sensitive fields marked.
    - Rotation by size: 16 MiB per file by default. Rotated files are gzip-compressed. Lodestar keeps 7 of them, for at most 14 days, and the logs folder never goes over a total cap (default 256 MiB).
    - All of these are settings. The folder is configurable, and applies after a restart.
    - A disk-full condition stops file logging with a console warning, rather than stopping Lodestar.
  - **Windows service:** the file is the main log. Nothing goes to the Windows Event Log (Legal Notice §5; `docs/decisions/2026-11-07-X-win-refusal-ux.md`); a refusal to start is written to `%SystemRoot%\Temp\lodestar-service.log`.
  - **In-memory ring buffer:** the last 5,000 records (at most 4 MiB). It feeds the live log (`GET /logs/stream`) the moment it opens.
- **Floods:** a burst of repeated lines (same target, level and message) is folded into one "repeated 1,204 times in 10 s" line in every output. A noisy failure can't fill the disk or swamp the live stream.
- **Metrics:** `lodestar_log_records_total{level}`. The Settings Overview uses it for "12 errors in the last hour · View" (§10.10.3).
- **API** (admin session only; API keys and feed tokens can't read logs):
  - **`GET /logs`:** history, newest first, with a cursor. Filters: level, component, text, time range. It reads the ring buffer, then the files.
  - **`GET /logs/stream`:** the live log, separate from the `/events` hub (B4).
    - B4's hub shares one 512-event replay ring and one 256-event lag buffer across all topics, renders each frame once for every client, and admits any session. At 200 lines/s, logs would flush the other topics' replay in seconds and force resyncs.
    - The log stream instead has its own cursor over the 5,000-record ring (`Last-Event-ID`, resuming without gaps while the record is still in the ring).
    - It applies **per-client filters** on the server (minimum level, components, text), so filtered-out lines never travel.
    - It sits behind the **admin guard** and reuses B4's conventions: heartbeats, ending with the session, and closing on shutdown.
    - **Its caps are its own:** at most 2 log streams per session and 8 in all, separate from B4's 4 and 64, so an open log viewer never uses up the hub's slots.
    - **Each client has a bounded queue of 256 records.** A client that falls behind gets one `resync` marker, "N lines skipped, reload to catch up", like B4's `resync`. Then it continues from the newest records, while the skipped ones stay readable through `GET /logs`.
  - **`GET /logs/catalog`:** every event (id, component, level, label and help keys, default, current, data kinds, required, rate per hour) and every data kind with its current switch per output. The Logging screen renders from it, so a new event appears with no UI change.
  - **`GET /logs/files`:** name, size, time range, and whether the file contains torrent details.
  - **`GET /logs/files/{name}?format=text|jsonl&redact=true|false`** and **`GET /logs/archive.zip`**. `redact=true` strips the fields marked as sensitive, so a log written with identifying kinds on can still be shared safely. It's the default whenever a file contains details.
  - **`DELETE /logs/files`:** delete log files, all of them or only those containing details.

### 12.2 Updates and auto-update
**The owner's decision (§2.13): updating should be easy, automatic if you want it, and optional at each release level.** Auto-update is **off until you choose it**, because Lodestar is offline by default (§1.2.3) and checking for updates contacts GitHub. Once on, an update must never leave you worse off. Every artifact is verified before it runs. Every install is checked afterwards, and rolled back on its own if it fails.

- **Release levels.** Every release's signed manifest (below) declares its level. The level is set by the release process, not guessed from the version number, so 0.x releases are graded honestly too:
  - **Fix:** bug and security fixes. No schema migration, no reindex, no config change.
  - **Feature:** may migrate the store (with the automatic snapshot, §12) or start a background reindex (§8; search keeps serving). Never needs manual steps.
  - **Major:** may change config or behaviour in ways you should read about first.

  The manifest also says whether a release is a **security** release, whether it needs **manual steps**, the **oldest version it upgrades from**, and whether it has been **withdrawn**.
- **Channels:** **Stable** (version tags, the default), **Beta** (`-beta.N` pre-releases, which also receive stable releases), **Nightly** (built every day from `main`; for testing only). Moving to a less stable channel warns that it may need a restore from snapshot. Moving back waits for the next release on the chosen channel; it never downgrades.
- **Your choices** (Settings → Updates, §10.10.14). Each is a setting, and a `LODESTAR_UPDATES_*` variable can lock it:

  | Setting | Options | Default |
  |---|---|---|
  | Updates | **Off** · **Check and notify** · **Install automatically** · **Container image updates** (Docker and Unraid: notify only, for Unraid's auto-update or Watchtower) | Off; the first-run wizard asks (§10.10.10). `LODESTAR_UPDATES` = `off`, `notify`, `auto` or `image` locks it. |
  | Install automatically | **Fixes only** · **Fixes and features** · **All releases** | Fixes only |
  | Always install security fixes | on / off. Under **Install automatically** it installs a security release even when the chosen level wouldn't, without the wait. Under **Check and notify** it's the one thing that can install without you, and its label says so. It never applies under **Container image updates** or Off. | **on** under Install automatically; **off** under Check and notify |
  | Channel | Stable · Beta · Nightly | Stable |
  | Wait after a release | 0–14 days before auto-installing, so a bad release can be withdrawn first; doesn't apply to security fixes | 3 days |
  | Install window | a daily time range, local time | 03:00–05:00 |
  | Allow updates that rebuild the search index | on / off | on |
  | Notify me | before an install, after it, and on failure, through any notification channel (§10.10.8) | after and on failure |

  Releases that need manual steps are **never** auto-installed, at any level. They're announced with their notes and a guided **Install now**.
- **Checking:**
  - at most every 6 hours, at a random minute;
  - one request for the signed manifest of the chosen channel, from GitHub Releases, through the egress settings (§5) and the SSRF guard, with a fixed `User-Agent: Lodestar-Updater` that carries no version;
  - **no identifier, version or other data about you is sent** beyond what any download reveals (your IP, to GitHub). The "No telemetry, ever" promise (§12, About) stands.
  - **This is the only update check.** About's **Check now**, the Overview and the status pill all use it (`POST /updates/check`). Nothing reads GitHub's unsigned releases API, so two checks can never disagree.
- **Verification. Nothing runs that isn't signed:**
  - The **manifest** is signed with the current release key (Ed25519, minisign format).
    - It names its **channel** inside the signed body, and a manifest for a different channel than the one chosen is refused.
    - **Every manifest published after a key rotation carries the key statements** that chain its key back to the recovery key, and every freshness statement after a freshness-key rotation carries them too. A client that was offline across the rotation can still verify.
  - Each **artifact** (binary, MSI) is pinned in the manifest by SHA-256 and size, and checked after download. Windows artifacts carry no Authenticode signature until the owner gets a certificate (`docs/owner-decisions.md` §2.23); the engine checks Authenticode only on artifacts that carry one, so the manifest pins stay the trust anchor.
  - **Built-in keys** (`packaging/keys/`, embedded at build; roles per `owner-decisions.md` §2.21):
    - the **release key** (`02910813433E81E0`), the first key generation, signs stable and beta manifests (both built from `v*` tags);
    - the **nightly key** signs nightly manifests and is trusted only on the Nightly channel;
    - the **freshness key** signs only freshness statements (channel, manifest hash, timestamp, expiry) for manifests already signed by the release or nightly key, never new content;
    - the release, nightly and freshness keys are all changed the same way, by a recovery-signed key statement;
    - the **recovery key** (`67922DDF005FD310`) is kept offline by the owner and signs nothing but key changes.
  - **Key changes need the recovery key:**
    - A key-change statement names the **role** (release, nightly or freshness) and the new key, and carries a **sequence number** one higher than the last one published (one sequence for all roles).
    - It's accepted only with a valid **recovery-key signature**. The current key of that role may co-sign, but its signature alone is never enough.
    - Accepting a statement **revokes the previous key of that role only**, for new installs.
    - A statement whose sequence number isn't higher than the last one accepted is refused.
    - So a leaked key can do its role's job until the owner rotates it, but it can never rotate to an attacker's key, and the rotation shuts it out.
  - **The recovery key itself is an accepted risk.** It's offline and password-protected, and there's no protocol to rotate it.
    - If it's ever lost or compromised, the remedy is a new build with a new embedded key, which users install **by hand** once.
    - No rotation statement is designed (`owner-decisions.md` §2.21).
  - **Time limits on manifests and freshness statements:**
    - Versions only go up.
    - A manifest and a freshness statement each get the same checks: refused if dated more than **1 day ahead** of the local clock, and an expiry at most **30 days** after its own timestamp.
    - A manifest is **current** while it, or its newest accepted freshness statement, hasn't expired. A manifest that isn't current is refused for new installs.
    - A **freshness statement** is accepted only if the current freshness key signed it, its channel and manifest hash match the manifest, and the manifest itself verifies under a non-revoked key allowed on that channel. It extends expiry only. The **freshness mark** is the newest freshness timestamp accepted; an older statement is refused.
    - The **high-water mark** stays on the manifest's own signed timestamp (per channel), and older manifests are refused. A freshness statement for a manifest older than the mark is refused, so the freshness key can freeze updates but never roll them back.
    - A release or nightly key rotation resets the high-water mark of the channels that key signs to the statement's date; a freshness-key rotation resets only the freshness mark. A leaked key that signs a manifest dated 2099 is therefore refused as being in the future; and anything it got accepted before the rotation stops counting once the rotation lands.
    - **If the local clock looks wrong in either direction,** the Updates screen says so instead of failing silently. That's when genuine manifests keep arriving from more than a day in the future, or when the clock is past the newest manifest's expiry while checks still succeed.
  - **Trust state lives outside the store.** `<data>/bin/trust.json` holds:
    - the accepted key statements (in full, with their signatures);
    - the current sequence number;
    - the revoked keys;
    - the per-channel high-water marks and the freshness mark.

    It's written by temporary file, fsync, rename, and an fsync of the directory. It's in no store snapshot or backup, so **no rollback can undo a revocation.**
    - **"Forward only"** means the pair (sequence number, high-water mark) never decreases. A new state replaces the old only if its sequence number is higher, or equal with a later high-water mark.
  - **The trust floor: what deleting `trust.json` can't undo.**
    - **Each build embeds the key statements known when it was built.** The floor is the newest of:
      - those embedded statements;
      - `trust.json`;
      - the statements from the installed versions' manifests, each signed by the recovery key.
    - **A missing `trust.json`** is rebuilt from that floor. Its high-water mark is the timestamp of the newest verified overlay manifest.
    - **A corrupt `trust.json`** blocks new installs. The running version keeps running, and a notice says so.
  - **Key statements get the same time check:** a statement dated more than 1 day ahead of the local clock is refused.
  - **Re-signing:** a scheduled workflow issues a fresh freshness statement for every channel's current manifest weekly, signed by the freshness key, with a fresh timestamp and an expiry within 30 days; the manifest itself isn't re-signed. An installation that checks always finds a valid one without a new release. A lapsed manifest only blocks new installs; it never stops an installed version from starting (below).
  - **Release engineering** (M6 `release.yml`) keeps each key in its own GitHub Actions environment (`owner-decisions.md` §2.21): `RELEASE_SIGNING_KEY` in `release`, which only `v*` tags may use, with the owner as required reviewer; the nightly key in `nightly` (main only); the freshness key in `freshness` (the scheduled re-sign on main only). A workflow edited on a feature branch can't read any of them, and the private keys never enter the repository. The owner created the release and recovery key pairs on 2026-10-22, and creates the nightly and freshness pairs.
- **Before installing:**
  - **Where the installation can update itself:** `noexec` data volumes, a read-only binary location with no data-directory fallback, and package-managed installs fall back to Check and notify, with the reason.
  - **Free space:** enough for the store snapshot, the new binary, and the manifest's reindex estimate.
  - **Not busy:** no background rebuild, import or backup running. Otherwise it defers to the next window.
  - **The upgrade path:** if the installed version is older than the release's oldest supported version, Lodestar installs the intermediate releases in order.
- **How it installs, per deployment:**
  - **Docker, Unraid, and the Linux tarball or systemd unit (an overlay with a supervisor):**
    - **Each overlay is self-contained.** The binary goes to `<data>/bin/<version>/lodestar`, beside the **full signed manifest** and the **key statements** that chain its key to the recovery key. `<data>/bin/active` names the version to run. It's written by temporary file, fsync, rename, and an fsync of the directory.
    - **At install time,** the downloaded artifact is verified again against the current trust state, just before it's moved into place.
    - **`lodestar serve` (the image's binary, or the unit's `ExecStart`) is the supervisor.** It starts as PID 1 in a container, or as the unit's process, and acts as a minimal init: it forwards signals and reaps processes. It reads `active` and runs that version as its **child**.
      - With no `active`, or one older than itself, it runs its own code, so a newer image wins, and it removes the older overlays.
      - An overlay never replaces the supervisor. The supervisor changes only with the image or package, and costs a few MB of memory.
    - **Before starting an overlay,** the supervisor verifies it **from the built-in recovery key alone**: the key statements, then the manifest's signature, then the binary's SHA-256 and size. It never reads the store for this, so an older supervisor can start an overlay signed by a newer key.
      - **It doesn't check the manifest's expiry.** An installed version must keep starting offline, above all after it has migrated the store, which the image's older binary may not be able to open.
      - **An overlay signed by a key that the supervisor's own embedded statements revoke is refused,** and the supervisor runs its own code instead.
      - **An overlay installed under a key revoked later, as learnt from `trust.json`,** keeps starting, because refusing it could strand a migrated store. It starts with a notice in the Overview and on the Updates screen: "Installed under a revoked signing key. Install the current release." Its **Install now** skips the level and wait rules.
      - **Residual risk, accepted like the recovery key's:** with an image built before a rotation, someone who can write to `<data>` and holds the leaked, rotated key can plant an overlay that runs. Writing to `<data>` already means full control of the installation's data, and a current image closes the gap.
    - **Outside probation,** when the child exits, the supervisor exits with the child's status. Docker's or systemd's restart policy then decides what happens, as it would without the supervisor.
    - About shows "Image 0.5.2 · running 0.5.3 (updated in place)".
    - **If you'd rather update the image yourself** (Unraid's auto-update plugin, Watchtower, a pinned tag), choose **Container image updates**. Lodestar then only notifies, so two updaters don't fight, and **Always install security fixes** doesn't apply. `LODESTAR_UPDATES=image` in the template locks this mode. It's distinct from `notify` (Check and notify), where the security-fix option still exists.
    - Lodestar never writes to `/usr/local/bin` or anywhere outside the data directory.
  - **Windows service (MSI):** a small detached helper (`lodestar update-helper`) verifies the MSI the same way, runs `msiexec` quietly, and supervises the restarted service through the probation below.
    - Windows Installer handles files, the service and the firewall rules.
    - **For rollback,** the previous MSI is kept in `<data>\updates\`, and the WiX package allows the downgrade that reinstalls it. *(M6 note: cache the MSI and allow that downgrade in WiX.)*
    - **Probation survives a reboot or a helper crash.** The `pending` and `rollback` files drive it. The service's recovery action, and a one-shot `lodestar update-helper --resume` run at boot, pick it up again. The helper stops the service before any restore.
  - **Windows portable:** the running `.exe` is renamed aside and the new one put in place. The same helper supervises probation, and renames the old `.exe` back on rollback.
  - **Workers (v0.6):** the coordinator updates first, then offers each worker the same signed release over the cluster channel (§19.6). Workers drain, update and rejoin one at a time, within the protocol's version window.
- **After installing: probation and automatic rollback.** The supervisor (or the Windows helper) runs both, not the new version.
  - **Probation:**
    - **Before starting a new version,** the supervisor writes `<data>/bin/pending`: the version, an attempt count and the start time. If `pending` can't be written (a full disk, for example), the new version isn't started, and the current one keeps running with a notice.
    - **The new version clears `pending`** only after passing its self-test:
      - the store opens and its migrations are complete;
      - the search index answers a query;
      - the HTTP port is bound, and the DHT port too unless the DHT is turned off;
      - `/healthz` is green.
    - **The 5-minute timer starts once migrations finish.** While a migration runs, the new version reports its progress. Probation fails only if that progress stalls for 5 minutes.
    - **Restarts aren't failures.** A child that exits after a stop signal the supervisor forwarded (`docker restart`, an Unraid backup stopping containers, a reboot) uses no attempt. Probation resumes from `pending` at the next start, with the same attempt count.
  - **Failure:** if the child exits on its own, or hasn't cleared `pending` in time, the supervisor restarts it, up to **3 attempts**. Then it rolls back, **at most one level, and once per failed version**.
  - **The rollback is journaled and crash-safe.** Each step is idempotent. At every start, the supervisor first completes any rollback journal it finds, before it runs anything.
    - **No process opens the store mid-rollback.** Every process that would (`serve`, every CLI subcommand) refuses while `<data>/bin/rollback.json` exists, and exits with a message saying a rollback is in progress.
    - **On Windows,** the helper sets the service's start type to manual for the rollback, and restores it as its last step. A reboot mid-rollback then can't start the failed version against the restored store.
    1. **Stop the child:** SIGTERM, a 30-second grace period, then SIGKILL, then wait for it to exit.
    2. **Write the journal** `<data>/bin/rollback.json`: the failed and previous versions, the snapshot, and the steps done so far. It's fsynced, and updated after each step.
    3. **Record the outcome outside the store**, in `<data>/bin/history.json` (below): the reason, and how many torrents the restore will lose (stored since the snapshot, counted before restoring). A snapshot restore replaces the store, and keeps only the choices in `settings` (`crates/store/src/settings_class.rs`), so nothing here may live in it.
    4. **Restore the store** if the failed version ran a migration, **by renaming, not copying**, so a restore needs no free space:
       - The pre-update snapshot is written in the store's own directory, so the rename is atomic. The journal records its SHA-256 before the step starts.
       - Delete `-wal` and `-shm`, rename the snapshot over `lodestar.db`, then fsync the directory.
       - Deleting the WAL first is safe because no process holds the store during a rollback (above). It ensures a stale WAL is never applied to the restored file.
       - **On a repeat,** a snapshot that's already gone is checked against the recorded SHA-256. If the store matches it, the step counts as done.
       - **If the restore fails,** the partial state is cleaned up and the journal stays. Neither version starts, and a console error says what failed and where the snapshot is.
    5. **Remove the failed version's newer-format search index directories** (§8: `index/v{schema}-t{tokenizer}`). The new version keeps the previous version's index directory until probation passes, so the previous version finds its own index intact. If that index is ever missing, the previous version rebuilds it in the background while serving from the store.
    6. **Repoint `active`** at the previous version, and add the failed version to `<data>/bin/skipped`, which the supervisor and the updater both read.
    7. **Delete the failed overlay**, then the journal.
    8. **Start the previous version.** It shows the rollback notice from `history.json`.

    If the previous version then also fails to start, the supervisor **stops** with a clear console error naming both versions and pointing to the recovery steps in `docs/operations.md`. It doesn't roll back further.
  - **A withdrawn release** (the manifest says so) is never installed. If it's already running, Lodestar offers **Roll back to 0.5.2**. It doesn't roll back silently, because the data may have moved on.
  - **Manual rollback** is always there: **Roll back** in Settings → Updates (the previous version, while its snapshot is kept), and `lodestar rollback` (§12). Both go through the same journal.
- **Update history:** the last 20 updates (version, level, when, result, and any rollback with its reason and loss count).
  - It's kept in `<data>/bin/history.json`, outside the store, so a restore can't erase it.
  - This is about software, not torrents, so the owner's no-audit-log decisions don't apply. **Clear history** is there anyway.
- **API:**
  - `GET /updates`: status, available releases with notes and levels, the next window, and history;
  - `POST /updates/check`;
  - `POST /updates/install {version}`: now, or at the next window;
  - `POST /updates/skip {version}`;
  - `POST /updates/pause {days}`;
  - `POST /updates/rollback`.

  An `updates` SSE topic carries progress (downloading, verifying, waiting for the window, installing, restarting, checking health, done or rolled back).
- **B-update must resolve** (design questions left to the slice and its `/security-review`, one line each):
  - a control channel between child and supervisor (an inherited fd or a reserved exit code) for switch, rollback and restart;
  - which process writes `active`, and when;
  - an exclusive lock on `<data>/bin` held by the supervisor or helper, and by the updater while it installs;
  - `serve --child` as a distinct run mode, so a child never supervises;
  - the lost-torrent count recorded by the child before the restore, or "unknown" when it can't be;
  - the snapshot integrity sequence:
    - write to a temporary file, fsync, rename;
    - set a "migrating" marker;
    - then migrate;
    - restore only when the marker exists and the snapshot verifies;
  - attempt accounting:
    - charge an attempt before each start, and refund it only for a recorded forwarded stop;
    - a cumulative probation deadline;
    - an overall cap on migration time;
  - a stop signal during a rollback leaves the journal in place and never starts the previous version. Note that Docker's default stop timeout is 10 s, against the 30 s grace;
  - overlay retention: keep the active and previous overlays, and say what happens when the active one fails verification at start.
- **Tests:**
  - a fake release server with signed fixture manifests: good, bad signature, wrong hash, downgrade, replay, expired, withdrawn, needs-manual, a skipped-version chain;
  - per-deployment installs in CI: the Docker overlay, Linux, and the Windows MSI on the Windows runner;
  - key changes:
    - a statement with the recovery signature is accepted, and the old key's manifests are refused afterwards;
    - a release-key-only statement is refused;
    - a lower sequence number is refused;
  - an older but validly signed manifest is refused, and a manifest for another channel is refused;
  - the supervisor: a binary that crashes on start, one that hangs without confirming, and one that fails its self-test must each end with the snapshot and the previous version restored, the overlay deleted and the version skipped;
  - an installed overlay keeps starting with no network after its manifest has expired;
  - trust state survives a rollback: after a rotation shipped in a release that fails probation, the restored store doesn't bring back the revoked key, and the high-water mark stays;
  - a manifest dated more than a day ahead is refused, and so is an expiry more than 30 days after its timestamp; a key statement resets the high-water mark;
  - an older supervisor starts an overlay signed by a newer key from its stored manifest and statements alone;
  - crash-safety: a kill at every rollback step, followed by a restart, must finish the rollback with the store intact and the WAL never applied to the wrong file;
  - a restart during probation (a forwarded stop) doesn't use an attempt, and a migration longer than 5 minutes that keeps progressing passes;
  - a full disk prevents `pending`, so the new version doesn't start;
  - with `trust.json` deleted, the floor (embedded statements, then verified overlays) still refuses a revoked key; and a corrupt `trust.json` blocks installs;
  - while `rollback.json` exists, `serve` and every CLI subcommand refuse to open the store;
  - the previous version also failing stops with the console error instead of looping;
  - a `noexec` volume that must fall back to notify;
  - an install window that holds while a rebuild runs.

  The supply-chain path gets `/security-review`.

## 13. Repo layout (Cargo workspace)

```
crates/
  bencode/          zero-copy decoder/encoder (+ proptest fuzz)
  dht/              KRPC, routing table, BEP 5/32/42/43/51/33, harvest strategies
  peer-wire/        BEP 3/10/9 metadata exchange; uTP (BEP 29) later
  metainfo/         v1/v2/hybrid info-dict model, file tree, extras, .torrent parsing
  tracker-scrape/   UDP (BEP 15) + HTTP (BEP 48) batch scrape
  release-parser/   name parser + golden corpus tests
  classify/         extension registry, composition, content type (incl. Adult + adult_kind), junk score, grouping/MinHash
  filter/           rule engine: query-AST rules, normalization, compiled matchers (hash set, Aho-Corasick, RegexSet), scoring,
                    actions, fixtures, child-safety core + overrides, packs, tombstones/quarantine, re-evaluation jobs
  store/            SQLite schema & migrations, blob codecs, zstd dicts, hot columns
  search/           Tantivy schemas, tokenizers, query language, ranking, facets, percolator, regex prefilter
  pipeline/         crawler → fetch → enrich → store → index orchestration, backpressure
  api/              axum REST/SSE/Torznab/OpenAPI, auth
  integrations/     download clients, notifications
  sources/          plugin API (manifest, SourceCtx, events) + crawl scheduler (budgets, DRR, auto-balance)
  sources-*/        one crate per plugin family: importers (incl. defunct-site dumps), torznab (Prowlarr/Jackett, usenet),
                    feeds (nyaa/animetosho/nostr/lemmy/json-apis), irc (predb, private announces), clients (your download clients),
                    archive (IA/academic), enrich (srrdb/dat/predb/wikidata/tmdb/anidb/…), outputs (torznab/stremio/export), i2p, ed2k, ipfs
  cluster/          coordinator ↔ worker protocol (postcard over mTLS WebSocket), leases + fencing, have-filter replication,
                    placement, politeness token leases, spool; the built-in local worker uses the same interfaces
  companions/       companion manager: signed catalogue, verify/install/supervise (native), compose/CA templates, detection, API adapters
  lodestar/         binary: config, CLI, Windows service, embeds web/build
web/                SvelteKit 2 + Svelte 5 SPA, Tailwind v4 + daisyUI 5, Bits UI, TanStack Virtual, uPlot (lazy), Phosphor (compiled);
                    src/lib/ui (shared primitives) · src/lib/features/* · src/lib/charts (SVG primitives); vitest + Playwright + axe + size-limit
docs/               … + metrics.md (metric contracts), ui-glossary.md, design-tokens.md
packaging/          docker/, unraid/, windows/ (wix), systemd/  (icons generated from brand/); companion compose snippets and CA template links (i2pd, qBittorrent, Prowlarr, SABnzbd, aMule, Kubo, gluetun)
brand/source/       Lodestar_Final_Assets originals + SHA256SUMS.txt; processed by web/scripts/assets.ts
bench/              synthetic dataset generator (10M torrents), criterion benches, size reports
docs/               architecture.md (this plan), query-language.md, operations.md, relevance.md
.github/workflows/  ci (fmt, clippy, test on linux/windows), macos-nightly (macOS tests), bench gates, release (multi-arch docker, MSI, tarballs)
```

## 14. Milestones

| M | Deliverable | Exit criteria |
|---|---|---|
| 0 | Workspace, CI, `bencode`, `metainfo`, `store` schema + file-blob codec, synthetic data generator | Size benchmark shows ≤ budget for blobs; round-trip property tests pass |
| 1 | **Source plugin API + crawl scheduler v1 + provenance (§18)**, with the DHT node as plugin #1 (BEP 5/42/51 + passive), tracker-announce peer finding + PEX, TCP + MSE metadata fetch, hostile-input limits + fuzzing, persistence, metrics, **Insights rollup/cohort/event counters emitted from the start** (§7), a basic status page | Sustained new-torrent ingest on a home connection at "Balanced" without router/NAT saturation; no unbounded memory over 24 h; measured harvest and metadata success rates replace §3's rough cold-start estimate |
| 2 | Tantivy torrent index, tokenizer, query language v1, REST search, minimal UI. **Add-on: `lodestar import-bitmagnet <postgres-url>`**, a read-only, resumable, batched import of `torrents`, `torrent_files`, `torrent_contents`/`content` titles, `torrents_torrent_sources` and dates. bitmagnet keeps no file rows for torrents over its `save_files_threshold` (default 100), so those are flagged `files_partial` and queued for background DHT metadata re-fetch. Imported torrents keep bitmagnet's `created_at` as `discovered_at`, with `age_confidence=imported`. | p95 targets met on the 10M synthetic set; NRT < 5 s; importer round-trips a sample bitmagnet DB with counts reconciled and no writes to the source |
| 3 | Enrichment: extension registry, composition, release parser, effective title, content type, junk score, file index | Parser golden corpus ≥ 95% field accuracy; `file:(…)` queries work |
| 4 | Swarm health: BEP 33, UDP/HTTP tracker scrape scheduler, hot columns, trackers count, history; scrape and Serve rollups | Seeders/trackers filters and sorts within targets |
| 5 | Full UI per §10: tokens/theme, primitives, Search (facets, builder, chips, states), detail drawer + file tree, Compare, Discover, Alerts, **Insights** (overview story, 5 stage pages, digest, exports, print layout), Settings + first-run wizard, keyboard, SSE live | `design-review` has no blocking findings; `analytics-validation` matrix (incl. Insights reconciliation) passes on the fixture set; reporting overhead within the §3 budget; Playwright (breakpoints × themes × densities, keyboard-only, reduced motion) green; axe clean; `size-limit` and Lighthouse budgets met |
| 6 | Packaging: Docker multi-arch, Unraid template, Windows MSI + service, first-run wizard | Clean install → crawling → search on all three targets in CI/smoke tests |
| 7 | Torznab, download clients, notifications, grouping/"same file", regex prefilter, uTP, `.torrent` import, opt-in plugins | Feature tests; uTP raises metadata success rate (measured) |
| 8 | Hardening: relevance suite + NDCG gate, perf/size gates, docs, 1.0 | All gates green; docs complete |

**Build plan:** the order of work from M5 to 1.0, the PR slices and which ones helper agents take are in `docs/build-plan.md`.

**MVP cut line:** this scope is large for a small team. **v0.5 = M0–M3 + the minimum of M5 + Docker**: a crawler with MSE, search with the query language, effective titles and composition, and the core UI. Swarm health (M4), Windows MSI, Unraid CA, Torznab, plugins, uTP, compare and grouping follow in v0.6–1.0. Each milestone ships something usable.

**v0.5 also includes the importer framework** (M2 add-on): the bitmagnet importer plus Rutracker dumps, MagnetDB (if access is granted), RARBG/magnetico/bitmagnet exports and DMM hashlists, so the cold start is skipped.

**Content filtering and the Adult category (§20):**
- **Next (M4 add-on):** the rule engine, the child-safety core with guardrails, quarantine and tombstones, and `ContentType::Adult` (code 11) with `adult_kind` and detection. It replaces the hash-only blocklist in prepare and commit.
- **M5:** Settings → Filters & Safety (editor, preview, effect warnings, review queue, override list), "Block this…", the Show adult preference, Adult facets.
- **v0.6:** curated rule packs; adult enrichment plugins (ThePornDB, StashDB).

**Remote workers (§19):**
- **M3:** the **worker boundary**: prepare/commit split, claim/grant leases, and the coordinator's built-in local worker. It lands before enrichment so all processing runs on the worker side from the start, and single-machine behaviour is unchanged.
- **v0.6:** **remote workers v1**: join/mTLS, have-filter replication, DHT (`sharded(keyspace)`), fetch and processing on workers, Settings → Workers, per-worker Insights. It shares the signed-update machinery with the companion manager.
- **v0.8:** placement for singleton, account and overlay plugins on workers, and companions hosted on workers.

**Sources roadmap:** the full ranked source roadmap, from v0.5 through the overlay networks (I2P v1.1, eD2k/Kad v1.2, IPFS v1.3), is in §18.3.

**Later (v1.x):** Saved search → auto-send rules (opt-in). The micro-piece prober. Embedded WireGuard.

## 15. Risks & mitigations

- **uTP maturity in Rust:** ship TCP-only first and add uTP behind a flag; measure the gain.
- **Mutable stats vs immutable index segments:** use hot-column arrays (§7) and never reindex for swarm changes.
- **Release parser accuracy:** a golden corpus with a test for every regression (sourcing below).
- **DHT etiquette, ISP throttling, legal exposure:** polite defaults, intensity caps, metadata only, blocklists before storage, clear docs.
- **Windows:** UDP throughput and AV false positives → signed binaries (deferred: unsigned for now, `docs/owner-decisions.md` §2.23), Windows CI runner, service-mode tests.
- **Single SQLite writer:** a dedicated writer task with batched transactions; WAL readers never block it; benchmark scrape-update bursts.
- **Index rebuild time at 50M docs:** parallel segment building in `reindex`; measure it in M2. Blue/green directories mean it never causes downtime.
- **Tracker scrape cost & bans:** a full sweep of 10M hashes × 20 trackers is about 2.7M UDP requests per pass, enough to get banned. Scraping is **prioritized and budgeted**: new torrents once; viewed, favorited, saved-search-hit and recently searched torrents often; everything else on a slow decay schedule, all within per-tracker rate limits. A tracker that returns zeros for unknown hashes (opentracker) counts as "reporting" only when s+l+c > 0. So the trackers count is a *sampled, aging* signal, and the UI shows its age.
- **Release-parser training data:** our crawl is unlabeled. Seed the corpus from permissively licensed test suites (check guessit/PTN licenses before copying) plus hand-labelled samples, and grow it from user corrections ("fix parse" in the detail view writes a local override and an optional exportable test case).
- **"Discovered" ≠ release date:** handled by the backfill flag and the estimated-year field (§6), but it's the most likely source of user confusion. The copy and docs must be explicit.
- **Reporting slowing the core system:** Insights reads only rollups. Exports and compaction run in chunked, throttled background jobs, and the overhead budget (§3) is benchmark-gated. The failure mode to watch is a long-running read transaction starving WAL checkpoints; reads are kept short and chunked by design, and a test checks the WAL size stays bounded during an export.
- **Misleading process numbers:** funnels computed by event time would show false conversion rates. The cohort design, "incomplete" labelling and "unique (≈)" disclosure (§10.9.3) are mandatory, and reconciliation tests (§10.17) guard them.
- **Plugin sprawl:** 30+ plugins could swamp one maintainer. Mitigations: one plugin API, contract tests with recorded fixtures, per-family crates, the roadmap order (§18.3), and a rule that a plugin which stays broken for a release gets disabled by default with its health shown, rather than blocking the release.
- **Legal exposure from restricted and overlay sources:** off by default, with consent classes, VPN egress, isolated tiers, one-click purge and the non-negotiable CSAM blocklist (§18.7). Private-tracker results never leave the instance.
- **Scheduler starvation or unfairness:** deficit round robin with min shares, hard caps, importer write-share limits, property tests (§18.9) and Insights visibility of shares and auto-balance moves.
- **False positives in filtering:** graduated actions with quarantine as the default for pattern rules, live preview, shadow mode, per-rule fixtures, a precision corpus in CI, a review queue whose corrections become fixtures, and reversible tombstones (§20).
- **Weakening the child-safety core:** because heuristic pattern rules carry false-positive risks such as ambiguous wording and legal adult role-play marketing, the core uses a minimal locked floor, **switchable non-floor core rules**, and a CSX-5 override list whose patterns and keywords can override every filter that isn't locked (the floor and CS-0a). A keyword override also bypasses other evidence in the same torrent, which is why the **Neutralize term** strength and side-by-side preview exist. Mitigations: a **mandatory impact preview** with a 30-day replay and an exposure summary, a **plain-language effect warning** that spells out what will get through (§20.11), your **password** for every such change, optional shadow mode, the floor (your confirmed abuse hashes) never overridable, intent fixtures on core edits, and Undo. **No audit log is kept** (owner's decision).
- **Distributed-systems bugs** (double counting, lost keys, split brain): the coordinator is the single source of truth (no consensus protocol), leases carry fencing tokens, results are idempotent by batch id, the local worker shares the remote code path, and the multi-worker chaos tests (§19.8) gate releases.
- **A rogue or compromised worker:** mTLS, least data, re-verification sampling, quarantine, purge-by-worker, and an authoritative blocklist check at commit.
- **Scope/maintainability:** a large Rust codebase for one maintainer. Mitigate with strict crate boundaries, the MVP cut line, and reusing mature crates (tantivy, axum, rusqlite, tokio, encoding_rs, mimalloc, utoipa) wherever they aren't on the critical path.

## 16. Self-review log (issues found in draft 1, now folded in above)

> **New decisions go in [`docs/decisions/`](decisions/README.md), one file per PR** (from 2026-10-22). This section keeps everything recorded before then; read both together.

| Sev | Area | Issue in draft 1 | Resolution |
|---|---|---|---|
| High | Perf | Claimed exact counts + facets "in one pass" **and** "cost grows with the page size, not the hit count". These contradict each other; a broad query (e.g. `1080p`, 5M hits) would blow the 30 ms budget. | Counts capped/estimated, facets in a separate cancellable request, sampled at > 1M hits, result cache (§8) |
| High | Perf | Seeder/freshness priors inside the score break WAND pruning, so every match gets scored | Two-phase ranking: re-rank the top ~1k (§8) |
| High | Crawler | No MSE/PE encryption, so a large share of peers would refuse metadata | MSE in M1 (§6) |
| High | Size | The size budget left out the file index; `swarm_history` daily rows would reach billions | Honest ~2.3 KB/torrent all-in; "smart" file index; ring-buffer history only for active/interesting torrents (§3, §7, §8) |
| High | Data truth | A fresh crawler makes "discovered" date filters misleading for old content | Backfill flag + estimated release year + explicit labels (§6, §10) |
| High | Ops | DHT fan-out can saturate home-router NAT tables; no VPN story | Conntrack-safe defaults and warnings; interface binding, kill-switch, gluetun docs (§5, §11) |
| Med | Search | Cursor pagination over NRT commits → duplicate/missing rows; no stale-request cancellation | Searcher leases; server cancel tokens + client abort (§8) |
| Med | Search | Phrase over concatenated paths could match across two file names; regex verification needed per-candidate SQLite reads | Position gap between files; name stored in the docstore (§8) |
| Med | Search | A tokenizer/parser change forces a full reindex with downtime | Versioned index directories, background rebuild, atomic swap (§8) |
| Med | Swarm | Tracker scrape sweeps get you banned; "trackers count" semantics fuzzy; "0" vs unknown | Budgeted, prioritized scraping; s+l+c > 0 rule; "never scraped" sentinel; age shown (§7, §15) |
| Med | Metadata | Legacy charsets, oversize/hostile info dicts, duplicate v2-truncated hashes | encoding_rs detection, hard limits + fuzzing, unified v1/v2 identity (§6) |
| Med | Deploy | Unraid `/mnt/user` FUSE + mmap/WAL; Windows Defender + mmap deletion; musl malloc; embedded CJK dicts bloat the image | `/mnt/cache` default + FUSE detection; opt-in Defender exclusion + GC retry + soak test; mimalloc; dicts on demand (§11) |
| Med | Security | Headless first-run could be claimed by anyone on the LAN; no pre-migration backup | One-time setup token; auto snapshot + rollback (§12) |
| Med | UX | Query language power was locked behind syntax; dead-end empty states; no version comparison; live updates could reorder the list | Smart chips, natural-phrasing parse, zero-result recovery, compare view, in-library badges, stable live feed, freshness labels, mobile staged filters (§10) |
| Low | Scope | No MVP line for a very large scope | v0.5 cut line + v1.x backlog (§14) |
| Low | Accuracy | "BM25F" wording (Tantivy sums per-field BM25) | Corrected (§8) |

**Final-pass findings (draft 2 → 3):**
| Sev | Area | Issue | Resolution |
|---|---|---|---|
| High | Size | The raw info-dict archive was "kept by default" at an estimated 0.5–1.5 KB. But `pieces` makes real info dicts 10–60 KB, i.e. hundreds of GB at 10M torrents. | Never store `pieces`; the archive is opt-in and `pieces`-stripped; re-derivation uses the file blob + extras (§3, §6, §7) |
| High | Correctness | SQLite rowids can be reused after deletes, which would hand stale hot-column stats and index docs to a new torrent and break the percolator watermark | Monotonic `AUTOINCREMENT` ids (§7) |
| Med | Correctness | Torrent and file indexes commit separately, so a crash could make `file:(…)` reference unindexed torrents | Shared id watermark, idempotent catch-up (§8) |
| Low | Consistency | Contradictions: "only `id` stored" vs name stored; file paths "without positions" vs positional gap field; Unraid path given as both `/mnt/user` and `/mnt/cache`; auth details had drifted into the content-safety bullet; MSE missing from the M1 row; history-size arithmetic (80 → 160 B); completed counts presented as a release-year source; unsourced cold-start percentages | All reconciled in place |

**Cross-check against the Gemini blueprint (draft 3 → 4):** it independently arrived at the same core design (Rust single binary, Tantivy, zstd-dictionary file trees, mmap swarm array, cuckoo dedup), which is useful confirmation.

*Adopted:* the opt-in NFO/header micro-piece prober (with consent + "unverified" labelling); structural fingerprints; `ambiguous` flag + resolution source; exact `payload_sig` + v1 per-file md5/sha1/ed2k identity; `has:`/`sig:`/`!`/`age:` syntax; the swarm-consistency fake-seeder signal; rediscovery-driven scrape priority; community tracker-list auto-refresh; SOCKS5 + embedded WireGuard (v1.x); Windows ephemeral-port exhaustion handling + below-normal priority; Unraid PUID 99/PGID 100 and optional hot/cold path split.

*Rejected or corrected:*
- **Factually wrong:** it extracts `creation_date`, `created_by`, `comment`, `encoding`, `announce-list` and web seeds from DHT-fetched torrents, and builds filters on them (`created:`, `embedded_trackers:`). BEP 9 returns only the info dictionary, and all of those keys live outside it. The BEP 10 handshake carries the *peer's* client name, not the torrent's `created by`. These fields exist only for imported `.torrent` files (§3).
- **Unmeasured numbers:** 5–22 ms p99 at 50M, 14.8 GB vs 118 GB, "87% smaller", 25k infohashes/s, 20k swarm updates/s and the 7-week timeline aren't measurements. 25k hashes/s would also be abusive DHT behaviour. Our budgets stay targets gated by benchmarks.
- **Mechanism errors:**
  - Tantivy doesn't run "SIMD intersections over Roaring Bitmaps" on postings; it uses its own block-compressed posting lists.
  - A "single monotonic score inside a custom collector" that includes swarm priors defeats block-max WAND, so our two-phase re-rank stays.
  - An MPHF can't index a growing hash set; an in-RAM SwissTable costs about 1.4 GB at 50M torrents. The SQLite unique index stays.
- **Fjall LSM instead of SQLite:** it gains write throughput we don't need. It loses SQL, mature backup tools and a home for relational user state, which would mean a second store anyway. Not adopted. (rkyv zero-copy is moot behind zstd; rejected.)
- **Tauri tray app + WebView2 UI:** a second app build to maintain for little gain over a tray icon that opens the browser. Deferred.
- **Decided:** keep **Svelte 5** (not React; Lodestar's components are reference designs, not ported code). **Bring back the bitmagnet importer** as an M2 add-on (§14).

**Reassessment against `ui-design-skills` (draft 4 → 5):** §10 was rewritten into a full UI plan. Changes to earlier decisions:

| Earlier plan | Skill | Change |
|---|---|---|
| Composition donut in the detail view | `analytics-chart-selection` (donut only for a few parts; sorted bars for exact comparison) | Sorted horizontal bar list with files/bytes/%; the compact category bar stays in rows |
| Bundle "< 200 KB" | user priority (smallest/fastest) + `data-visualization-design` performance spirit | ≤ 100 KB first load, ≤ 45 KB route JS; charts lazy-loaded |
| Unspecified fonts, icons, radii, motion and spacing | `typography-ui` (fonts overridden by user: Atkinson Hyperlegible Next/Mono), `iconography-ui`, `component-geometry`, `motion-ui`, `layout-spacing` | Atkinson Hyperlegible Next/Mono, Phosphor Bold, 16/12/8/4 radii, 150–250/300–500 ms motion, Fluent spacing ramp |
| Lodestar particle background and decorative effects | `motion-ui` (no ambient motion), `minimalist-visual-style` | Removed |
| Single-key shortcuts always on | `application-interface-design` accessibility + WCAG 2.1.4 | Disable/remap setting; inactive while typing |
| Facet counts | `analytics-validation` | Disjunctive facets with independent reconciliation tests; "≈" when sampled |
| Crawler dashboard as a list of metrics | `dashboard-storytelling` | Status → movement → drivers → segments → exceptions → detail, with an interaction map and drill-through to Search |
| Instant filters everywhere | `responsive-layout` (re-architect) | Desktop instant; phone bottom sheet with staged Apply and a live count |
| Charts depend on hover | `analytics-chart-selection` / `data-visualization-design` | Every chart gets "View as table" + a text summary; missing data shown as gaps |

**Colour decided (draft 5 → 6):** **Riverstone** is the default/official palette, with 24 families × light/dark selectable (§10.18).
- The contrast audit found that light-mode `primary` (4.0–4.4:1), `accent` (2.7–2.9:1) and 4 of the 6 categorical colours (2.3–2.9:1) fall short of AA in their text/graphic roles. Fixed with hue-preserving derived ink/data tokens; the brand values are unchanged.
- Sage and seafoam are near-duplicates (ΔE_ok ≈ 1.9), mitigated with gaps, fixed order, text and patterns.
- 10 categories collapse into 6 colour groups + a neutral Other for colour encoding only.

**Decided (draft 6 → 7):** `minimalist-visual-style` adopted. Seafoam replaced by plum `#9381B6` (tuned from the suggested `#9C8AA5` for colour-blind separation). The brand asset pack is integrated (§10.19). From the brand tokens, adopted: `border` as the divider, dark `muted`, and `brand-star`. The brand board's older swatches (Stone/Slate/Teal/…) are superseded by `tokens/colors.json`.

**Insights process-story dashboard (draft 7 → 8):** "Crawler" became **Insights**, a progressive dashboard telling the whole story **Discover → Fetch → Understand → Index → Serve** (§10.9), with five stage drill-through pages, a weekly/daily digest, CSV export and a print layout.
- It reads only incremental **rollup and discovery-cohort tables** (§7): ≤ 50 ms queries regardless of corpus size, ≤ 50 MB/year of storage, and an overhead budget of search p95 +≤ 5% and ingest −≤ 2% (§3).
- The funnel uses discovery cohorts rather than event-time counts, so conversion rates are honest. Unfinished cohorts are labelled "incomplete", and pre-storage uniqueness is labelled approximate.
- Counters are emitted from M1, so history exists when the UI lands in M5.
- The Insights chunk budget is 45 KB, up from the crawler dashboard's 40 KB, for the funnel and stage pages (§10.1).
- Review follow-ups: counters-only flushes while ingest is idle; an hourly index watermark so searchable counts can be rebuilt exactly; post-storage removals kept out of the funnel so final cohorts never change; evicted/gave-up loss reasons and a "new to us" definition of harvested, so cohort conservation holds.

**Sources, plugins and network tiers (draft 8 → 9):** every source is now an on/off **plugin** under one API and crawl scheduler (§18).
- **Ranking:** sources are ranked by 0.4 × rarity/breadth + 0.3 × volume + 0.3 × ease, with risk deciding default state and consent class.
- **Roadmap:** importers in v0.5; Prowlarr, Nyaa, BEP 48, Internet Archive and official lists in v0.6; enrichment and outputs (including a Stremio addon) in v0.7; Nostr and Lemmy in v0.8 (~~Anna's Archive~~ *superseded 2026-11-04, owner §2.38: no Anna's Archive or LibGen plugins*); then I2P (v1.1), eD2k/Kad (v1.2) and IPFS (v1.3).
- **Priority and agents** are shares of one global budget (deficit round robin, min/max shares, hard politeness caps, optional auto-balance by marginal utility including unique finds), not raw thread counts, because sources share the same bottlenecks.
- **Data model:** provenance bitset, claims, an unverified tier and network tiers.
- **Safety:** CSAM blocklist universal and non-disableable; private-tracker results local-only.
- **Rejected:**
  - BiglyBT DHT, Tribler/Rats gossip, LAN discovery and BEP 44/46 sniffing: low yield or no standard protocol;
  - Soulseek and DC++: community rules ban crawlers;
  - Telegram: ToS, account required, mostly direct files;
  - Tor onion indexes and BitTorrent over Tor: IP leaks, harm to Tor, CSAM prevalence;
  - Freenet/Hyphanet: same problems.
- **Gemini corrections recorded:** Nostr uses secp256k1 Schnorr, not Ed25519; BEP 48 full scrapes are HTTP-only and often disabled; PreDB carries no info hashes.
- **Review follow-ups:**
  - Tracker-announce peer finding is consent-gated and off by default, because an announce lists our IP in the swarm.
  - `private_source` keys never reach public DHT lookups, public trackers or PEX (BEP 27).
  - The shared id sequence is an explicit `id_seq` allocator, and promoted items keep their ids.
  - Budgets are per torrent at a given corpus size, with importers previewed.
  - Scheduler v1's M1 scope is pinned down: fetch-pool DRR, hard caps and user-interest priority.
- **More sources, live connections and the companion manager (draft 9 → 10):**
  - **Catalogue grew to 22 ranked sources, each with a Mode (live / poll / import):**
    - Usenet NZB indexers (a new `usenet` tier);
    - Archive Team copies of defunct torrent sites;
    - adult trackers / Sukebei (hidden by default);
    - private-tracker IRC announces;
    - AnimeTosho;
    - direct JSON APIs (YTS, EZTV, apibay);
    - your own download clients.
  - **Enrichment** gained No-Intro/Redump/TOSEC DATs and a live PreDB IRC feed.
  - **Public indexers** are reached through Prowlarr rather than scraped directly.
  - **New rejections:** DDL warez blogs, Japanese P2P networks, Chinese closed ecosystems, Matrix rooms, WebTorrent WSS trackers, peer co-membership inference, and source directories (useful by hand only).
  - **Live connections:** eD2k shared-file browsing (files kept, sharers discarded) and IPNI gossipsub.
  - **New universal rule, "No profiles of people":** peer addresses are never stored with what they share.
  - **Companion manager (§18.10):** fully managed installs on native platforms from a signed, pinned catalogue; on Docker/Unraid, guided compose/CA templates with auto-detection and auto-configuration, because a self-installing container would need the Docker socket, which is effectively root. Managed-container mode is advanced and off by default.

**Content filtering and the Adult category (draft 11 → 12, §20):**
- **Filtering becomes a rule engine:** rules are saved queries plus graduated actions, with live preview, shadow mode, tombstones and fixtures. The child-safety core is **always on, and its non-floor rules are editable and individually switchable** (owner's decision) behind guardrails: intent fixtures, protective-only actions, overrides over signed base rules, and effect warnings with password confirmation.
- **Core control (owner's decisions):**
  - The core is split into sub-rules (CS-1a to CS-9a).
  - **Minimal locked floor:** CS-1a/1b, CS-8a, i.e. torrents you confirmed or imported, plus their exact reposts.
  - Other core rules can be promoted, or switched off (see below).
  - CS-1 is populated only by your confirmations, reports and imports; no third-party list ships, and nothing is crowdsourced. A manual hotline link is offered.
  - Built-in exceptions CSX-1 to CSX-4 **cancel specific evidence** rather than skipping rules.
  - **CSX-5, an editable override list, overrides every filter except the floor,** including by keyword or pattern, behind a **mandatory impact preview** (§20.10). Keyword entries choose between **Override** (default) and **Neutralize term**.
  - **Every core rule is on by default; every non-floor rule can be switched off** (impact preview, effect warning, password), because heuristic pattern matches can produce false positives including ambiguous wording and legal adult role-play marketing.
  - **No audit log of filtering changes** (owner's decision): risky changes show a plain-language effect warning and require the password instead (§20.11).
- **Adult becomes a media category:** `ContentType` code 11 with `adult_kind`, detection scored for precision, and a visibility preference (off by default, 18+ confirmation). Adult sources use the normal consent classes.

**Remote workers (draft 10 → 11, §19):** "split roles" (v1.x) is replaced by a coordinator plus any number of remote workers running the same binary.
- **What runs where:** workers run crawling (sharded DHT keyspace), metadata fetch and CPU processing (prepare); the coordinator keeps the writer (commit), index, rollups and UI.
- **Why more machines help:** BEP 42 limits each IP to 8 node-id prefixes, so more public IPs (workers on other networks or VPN exits) widen DHT coverage. Workers behind one home router don't.
- **Exactly-once accounting** comes from fleet-wide leases with fencing tokens, with "harvested" counted at grant on the coordinator.
- **Global politeness caps** are enforced through token leases; the have-filter is replicated to workers.
- **Security:** mTLS join tokens, revocation and re-verification sampling.
- **Timing:** the boundary lands in M3, so enrichment is born on the worker side; remote workers ship in v0.6.

**Still open (decide during M0–M2 spikes, with measurements rather than guesses):** reusing librqbit crates vs our own DHT; whether the trigram field earns its size at 10M+ names; the smart-file-index thresholds; the actual cold-start harvest and metadata success rates.

**M0 implementation decisions:**
- **Size budget split and first measurement.** See §3: 1.0 KB for the store and 0.5 KB for the torrent index, with blobs ≤ 0.6 KB. Measured with `bench`'s deterministic generator at 100k torrents (seed 1, 31.3 files each):
  - file-tree blob: 1,011 B raw → **344 B** stored (zstd 19 + a 112 KiB trained dictionary, 2.9×);
  - whole SQLite file: **565 B** per torrent (blobs 412 B including page overhead, `torrents` rows 119 B, hash index 31 B).
  
  Synthetic names repeat more than real ones, so real data will compress somewhat worse. M1 re-measures on a real crawl. The CI gate stays either way.
- **zstd level 19 by default.** Compared with level 12, it saves 6% of blob bytes (344 vs 366 B), but store throughput drops from 9.8k to 3.4k torrents/s. Live ingest is tens of torrents per second, so 19 wins. Bulk paths (the bitmagnet import, `reindex`) can choose a lower level through `StoreConfig`.
- **The schema grows per milestone.** Migration v1 holds only the canonical torrent tables, `settings` and `zstd_dicts`. Each milestone adds its own tables as a new migration, written by the code that uses them, rather than shapes guessed now:
  - `blocklist` in M1;
  - `swarm*` and `trackers` in M4;
  - `saved_searches`, `alerts`, `user_items` and `collections` in M5/M7.
  
  Migrations refuse a newer database and snapshot an existing one before changing it (§12).
- **Columns beyond the §7 sketch:**
  - `torrents.name_raw`/`name_enc` keep the raw name bytes, but only when they aren't plain UTF-8.
  - `torrents.info_size` records the info-dict size (§6).
  - `torrent_files.dict_id` names the zstd dictionary. The frame's own dictID field is switched off to save bytes.
- **Duplicate lookup by any swarm hash** is two indexed lookups joined with `UNION ALL`. Written with `OR`, SQLite scanned the whole table, which made ingest 17× slower at 100k torrents. A test pins the query plan.
- **Text encoding.** There's one encoding decision per torrent, in this order: `.utf-8` keys, then valid UTF-8, then the `.torrent` `encoding` hint, then chardetng over all names at once. Encoding ids come from an append-only table of `encoding_rs` encodings. On synthetic data, chardetng misreads about 1.5% of short legacy-GBK names, guessing ISO-8859-5. The raw bytes are always kept, so those names can be re-decoded later.
- **Parsing policy:**
  - bencode has a lenient mode (unsorted keys and leading zeros accepted) and a strict, canonical-only mode. Duplicate keys and trailing bytes are rejected in both.
  - metainfo reports recoverable anomalies as warnings and doesn't reject the torrent for them: piece-count mismatch, an inconsistent hybrid, suspicious path segments, bad per-file hashes and malformed v2 entries.
  - Total size is capped at `i64::MAX` so every value fits SQLite.
- **Fuzzing ships with M1**, as §14 schedules. The M0 parsers and the blob codec are covered by property tests: round-trips, strict-implies-canonical, and no panics on arbitrary or corrupted input.

**Still open after M0:** chardetng accuracy on real legacy-encoded names (measure in M1, and consider an encoding allowlist if ISO-8859-x misreads show up).

**M1 implementation decisions (DHT node):**
- **Single-owner actor.** One task owns the sockets, routing tables, transaction table, lookups and rate limiters, with no locks. Counters are shared atomics.
- **Sending uses a non-blocking std clone of each socket.** tokio's `try_send_to` fails until the reactor has seen the socket become writable, and that silently dropped a fresh node's bootstrap packets. Sockets are created with socket2, and IPv6 sockets are IPv6-only, so an IPv4 and an IPv6 socket can share port 6881.
- **Routing hygiene:**
  - Nodes that only queried us wait in a replacement cache, and get a verification ping when their bucket has room.
  - A responder that answers under a different id than the one queried is neither routed to nor trusted.
  - Lookups skip our own ids and addresses. Other nodes list us in their replies, and querying ourselves cost one of the K lookup slots, which the in-process network test caught.
  - The one-entry-per-IP rule skips BEP 42's exempt (private and loopback) addresses.
- **Virtual ids.** We answer each peer with the virtual id closest to its id, so a given peer always sees us under the same id. All ids are regenerated (BEP 42) when the majority-voted external IP changes.
- **Thin tables keep bootstrapping.** Bucket refresh only runs after 15 minutes. So while a table holds fewer than 32 nodes, the self-lookup is repeated every 30 ticks (30 s by default) until the table fills.
- **No live DHT from the development sandbox.** The cloud sandbox has no DNS and no outbound UDP, so the node is verified against the §17 in-process network. That network checks Kademlia convergence: every node knows its 8 true closest nodes, except where a full bucket keeps older good nodes. The M1 exit criteria that need the real network (sustained ingest at "Balanced" without NAT saturation, measured harvest and metadata rates) have to be measured on a real deployment.

**M1 implementation decisions (peer wire, `lodestar-peer-wire`):**
- **One crate call is one peer.** `fetch(addr, info_hash, opts)` tries one peer under one deadline (8 s total, 4 s to connect) and returns the verified info dict or a typed error. Each error maps to a §7 loss reason: unreachable, timed out, refused, encryption failed, invalid, oversize. Choosing peers, retries and socket budgets belong to the shared metadata-fetch pool (§18.4), which calls `fetch` once per socket token.
- **MSE by default, with plaintext fallback.** The default mode (`Prefer`) offers RC4 and plaintext inside MSE. If the peer drops our DH key, we retry plain BitTorrent while the deadline allows. `Require` (RC4 only) and `Disable` exist for egress policies and tests. MSE's 768-bit DH and RC4 only obfuscate the protocol; they aren't treated as security.
- **Verification accepts either key type.** The info dict must hash to the key by SHA-1 (v1 or hybrid) or by truncated SHA-256 (a pure v2 swarm key, BEP 52).
- **Hostile-peer limits:** metadata over 16 MiB is refused before allocating; an extended message is at most one 16 KiB piece plus 1 KiB of header; other messages are skipped up to 4 MiB; pieces must have been requested and have the exact length; at most 64 requests in flight and 200 PEX peers kept.
- **Nothing about the peer is stored with the torrent.** The peer's client name (from its BEP 10 handshake) and its PEX list come back with the fetch, for aggregate client stats and peer finding only (§18.7).
- **Interop:** besides the in-crate fake peer, the fetcher was checked by hand (harness not in the repo) against libtorrent 2.1 seeding v1, hybrid and v2 torrents with encryption forced, enabled and disabled. Every combination succeeded except the two that can't (a seeder that forces encryption with ours disabled, and a seeder with encryption disabled with ours required).
**M1 implementation decisions (store v2: provenance, ids, Insights, queue):**
- **Migration v2** adds `id_seq`, `sources`, `torrents.sources`/`first_source`, `rollup_hour`, `cohort_hour`, `events` and `fetch_queue`. Tables nothing writes yet arrive with their first writer, each as its own migration: `rollup_day`/`cohort_day` with nightly compaction, `index_watermark_hour` with search (M2), and `torrent_claims`/`unverified_items` with the first claim-bearing source.
- **`id_seq` starts above every id `torrents` ever used,** including deleted ones (from `sqlite_sequence`). Ids are taken one at a time inside the writer's transaction, so a duplicate or a rollback costs no id. `torrents.id` stays `AUTOINCREMENT` as a second guard.
- **Source ids are 0–63 and never reused,** even after a purge, so a stale bit can't be attributed to a different plugin. `register_source` is idempotent per plugin id and records the running version. A torrent rediscovered by another source gains that source's bit, with an update only when the bit is new.
- **Cohorts carry the source:** `cohort_hour` is keyed by (cohort, source, stage, reason), so the §10.9 funnel can be split by source as §18.5 asks. Metric, dimension, stage and reason codes are opaque to the store. The pipeline defines them (append only).
- **Counters are additive only.** One `Store::write` commits torrents, counters, cohort counts and events in one transaction. With no torrents it's the counters-only flush §7 calls for. Gauges such as scheduler shares go to Prometheus for now, and to rollups once the auto-balancer needs their history.
- **The fetch queue is persisted without peers:** hash, source, cohort, strategy, priority, attempts and the `private_source` flag (so a private key stays out of public peer finding across restarts). Peer addresses are transient (§18.7) and stale after a restart anyway.
- Cost on the 50k synthetic corpus: +4 B per torrent (594 → 598 B).

**M1 implementation decisions (sources crate, scheduler v1):**
- **The plugin contract is dyn-safe.** `SourcePlugin::run` returns a boxed future, so plugins live in one `Vec<Arc<dyn SourcePlugin>>`. A plugin gets a `SourceCtx`: its `SourceId`, an `Emitter`, a shutdown signal, and (for peer finders) the pool's peer requests. Politeness caps, the JSON-schema config, the KV state store and the per-host HTTP client join the manifest and context with the first plugin that needs them (Nyaa, §18.3). The DHT needs none of them.
- **Two ways to emit.** `try_emit` never waits and counts what it drops; live sources use it, so the DHT can't stall. `emit` waits for room; importers use it, so a dump backs up into the importer and not into memory.
- **The pool is one task that owns everything:** per-key state, per-source ready queues, the interest queue, timers and connections per IP. Fetches are child tasks keyed by task id, so a panicking fetch is still accounted for, as a failure of kind `Invalid`, rather than lost.
- **DRR with unit cost.** Each fetch costs 1 and a source's turn adds its weight (Low/Normal/High/Max = 1/3/6/10). Keys a user is waiting on are served before any source. The caps are max sockets (400), connections per IP (2), queued keys (200k), peers per key (32) and outstanding lookups (256).
- **Peer finding:**
  - A key with no untried peers asks every peer finder (`get_peers`) and waits 30 s.
  - If no peers turn up, the next lookup follows after 2 min, then 8 min, then 32 min.
  - After 4 lookups the key is lost: `no peers` if none was ever found, otherwise the last fetch failure (timed out, refused, encryption failed, invalid, unreachable).
  - Oversize is terminal at once, because it's a property of the torrent.
  - `unreachable` (peers found, none accepted a TCP connection) is a loss reason the §10.9 list lacked. Its code is 10.
- **`private_source` keys never reach a peer finder.** A public sighting of the same key makes it public. A private sighting never makes a public key private.
- **Eviction** drops the oldest key that's still looking for peers. Keys with peers, keys being fetched and user-interest keys stay. If none qualifies, the incoming key is dropped. Either way it's counted once as `evicted`.
- **Funnel accounting happens in the pool:** harvested, peer found and fetched, or lost with a reason, exactly once per key. Restored keys aren't counted as harvested again. `FunnelCounts` accumulates the counts in memory for the writer to flush.
- **The queue survives restarts without peers** (store `fetch_queue`). Restored keys start with a fresh lookup, and the lookup that was in flight at shutdown isn't counted as used.

**M1 implementation decisions (pipeline crate):**
- **Four stages, one task each, with bounded channels between them:** plugins, then intake, then the fetch pool, then the writer.
  - Intake checks the have-filter: a "no" goes to the pool, a "yes" goes to the writer as a rediscovery.
  - The pool waits on the writer. That's the backpressure, so memory stays flat when the disk is slow.
  - The pool-to-writer channel holds 64 entries, because each one carries a whole info dict.
- **The have-filter is a keyed Bloom filter:** 10 bits per hash, 7 hashes, about 1% false positives, over every stored swarm hash (v1 and truncated v2).
  - It never answers "no" for a stored hash.
  - The writer confirms every "yes" in the same transaction that adds the source's bit. A false positive goes on to the pool, so nothing new is lost to the filter.
  - Past capacity, the writer rebuilds it at twice the size from the store.
  - This replaces the cuckoo filter §5 sketched. Deletion isn't needed until retention policies exist, and a rebuild covers it then.
- **The writer owns the store.** Each transaction runs on the blocking pool with the store moved in and back out. Batches are up to 256 dicts or 250 ms.
  - Funnel and rollup counters are drained into every transaction, or into a counters-only one every 5 s when they're dirty (§7).
  - The fetch queue is saved every 5 minutes by a helper task that asks the pool. The writer never waits on the pool, so they can't deadlock.
- **The blocklist runs in the writer, before storage,** on the key and on every swarm hash of the parsed dict, so a v2 alias can't slip past (§18.7). M1 has hash entries only. Name patterns arrive with the §20 rule engine (an M4 add-on), which replaces this blocklist.
- **A dict that hashes to its key but doesn't parse as metainfo** is lost as `invalid`.
- **The peer wire grows the metadata buffer as pieces arrive, never up front.** A peer that claims 16 MiB costs nothing until it sends the bytes. Pre-allocating would have let hostile peers pin 400 × 16 MiB.
- **Shutdown order:** plugins (15 s each, then aborted; the DHT saves `state.bin`), then intake, then the pool (returns its queue), then the writer. The writer drains, records a `stop` event, saves the queue and checkpoints the WAL.
- **Plugin state:** registration and source ids come from the store. Which plugins run comes from the binary's config until the settings UI exists. Stored states (paused, disabled) are enforced at start since B14 (below).
- **Metric codes:**
  - `rollup_hour` metrics: harvested (by source and strategy), rediscovered, dropped, stored.
  - `events`: start and stop.
  - The DHT's strategy codes are sample 0, get_peers 1, announce 2 and lookup 3.

**M1 implementation decisions (the `lodestar` binary):**
- **Commands:** `serve` (the default) and `healthcheck`. The other §11 subcommands arrive with the features they serve. Arguments are parsed by hand, because two commands and one flag don't justify a parser crate.
- **Config:** one `config.toml`, found at `--config`, else `$LODESTAR_DATA_DIR/config.toml`, else `data/config.toml`. Every field has a default, and unknown keys are errors, so typos surface.
  - Environment overrides: `LODESTAR_DATA_DIR`, `LODESTAR_HTTP_BIND`, `LODESTAR_DHT_PORT`, `LODESTAR_DHT_ENABLED`, `LODESTAR_INTENSITY` and `LODESTAR_LOG`.
  - Defaults follow §11: web on `0.0.0.0:8090`, DHT and peers on 6881, data in `lodestar.db` and `dht-state.bin`.
  - Unless `fetch.max_sockets` is set, the intensity preset also sets the fetch pool's socket cap: Low 100, Balanced 400, Aggressive 1000.
  - Blocklists are files of hex hashes.
- **HTTP (axum, read-only):** `/` is the status page, plus `/api/status`, `/metrics` (Prometheus text, every stage) and `/healthz` (200 while the crawler runs, unless it's turned off, and the store takes writes).
  - The status page is one embedded HTML file using the §10.18 Riverstone role tokens, light and dark, with no external requests. It's served with a CSP and renders peer-supplied names with `textContent` only. The Svelte UI (M5) replaces it.
  - **There's no authentication yet.** Nothing on these endpoints changes state, but torrent names are visible to anyone who can reach the port. The §12 setup token and auth arrive with the real API, before anything writable is exposed.
- **The status page reads funnel and recent torrents through a read-only SQLite connection** (`Store::open_reader`) beside the writer. The torrent total is the count at start plus what the writer has stored, so polling never scans the table.
- **`healthcheck` uses plain std networking,** because the distroless image has no curl. It exits 0 only on a 200 from `/healthz`.
- **Shutdown on SIGTERM or Ctrl-C:** HTTP drains first, then the pipeline stops in order, saving the queue and DHT state. The test suite runs the real binary through start, health, status and SIGTERM.
- **mimalloc** is the global allocator (§11). Release builds keep line tables for backtraces: 58 MB unstripped, 6.9 MB stripped. Packaging strips or splits them.

**M2 implementation decisions (search index):**
- **Torrent-level paths are words only, without positions.** On the 50k synthetic corpus, path positions alone took 372 B per torrent: 690 B in total against the 512 B index budget. A smaller gap (8) and indexing each directory name once only got that to 600 B.
  - Dropping positions brings the whole index to **256 B per torrent**, leaving room for M3's title fields and the trigram field.
  - Phrase and NEAR within one file name move to the file index (M3), which keeps positions on each file's `name`, so nothing in the query language is lost.
  - Directory names are indexed once each, not once per file.
- **Numeric fields are fast-only, with no inverted index.** Tantivy runs range queries on fast fields, and the term dictionaries cost about 45 B per torrent for nothing.
- **The tokenizer is one pure function, shared by indexing and queries:**
  - It splits on punctuation and on camelCase and letter/digit boundaries.
  - Compounds sit at the position of their first part: `s01e02`, `x265`, `webdl` from `WEB-DL`, `51` from `5.1`, `h264` from `H.264`, `dd+`.
  - Folding: NFKD (so full-width forms fold too), marks stripped, a few letters expanded (ß, æ, ø, ł…), lowercase. CJK and Hangul skip NFKD, which would split syllables into jamo.
  - CJK runs become overlapping bigrams until the optional dictionary segmenter (§11).
  - Words over 24 chars aren't split (hashes and junk), and tokens over 64 bytes are dropped.
  - Each value is capped at 512 tokens, and path text at 20k tokens per torrent.
  - It's fuzzed (`fuzz/tokenizer`) and property-tested. Offsets always fall on char boundaries of the original text.
- **A query word matches** its parts as a phrase on `name` (or all its parts, on `path`), or any compound it forms. So `web-dl`, `webdl` and `WEB DL` all find `WEB-DL`.
- **The watermark lives in the Tantivy commit payload,** atomically with the documents it covers, rather than in SQLite. With one index, that's strictly safer: a crash can lose work but never skip or duplicate a torrent.
  - When the file index arrives (M3), the cross-index watermark goes to SQLite as §8 describes.
  - Indexing follows `Store::ids_after` in id order. That works because the single writer commits ids in order.
- **Near-real-time indexing:** a `LiveIndexer` thread reads through its own read-only SQLite connection. It polls every 500 ms and commits every 2 s or 5k documents. `search-bench --gate` checks that a new torrent is searchable within the 5 s budget (`docs/decisions/2026-10-22-X-flakes.md`).
  - The index directory is `data/index/v{schema}-t{tokenizer}`, so a schema or tokenizer bump builds a fresh index.
  - `index_watermark_hour` (searchable time per hour, §7) comes with the API slice, where the writer can record it.
- **Measured** on 50k synthetic torrents: indexing runs at about 6,200 torrents per second.

**M2 implementation decisions (query language v1):**
- **Grammar:** OR (`|` or `OR`) binds loosest, then implicit or explicit AND, then `NEAR/n` chains (1–50, default 5), then `-` or `!`, then terms. `-` and `!` only negate when a term follows. On their own, or before `)`, they're words.
- **Fields M2 can serve:** `name:`, `path:`, `size:`, `files:`, `largest:`, `piece:`, `discovered:`/`age:`, `ext:`, flags (`private:`, `v2:`, `hybrid:`, `imported:`, `backfill:`, `partial:`), `hash:`, `magnet:`, plus a bare hash or magnet link.
  - Every later field in §8 (`title:`, `res:`, `seeders:`, …) is recognised and answers "arrives with release parsing (M3)" or "swarm health (M4)". Regex answers "arrives with the trigram index".
  - An unknown name one edit from a known field (3+ letters) gets "did you mean". Any other `x:y` is an ordinary word, so `Re:Zero` searches as text.
- **Values:**
  - KB/MB/GB/TB are binary, matching the IEC units the UI shows (§10.12).
  - `>`/`<` are strict, `..` is inclusive at both ends, open ranges are allowed.
  - Dates are UTC days. `discovered:<7d` stays **relative in the AST** (`Ago`), so saved searches keep sliding, and is resolved against "now" at compile time.
- **Phrases and NEAR match on `name` only** (the field with positions) until the file index brings positional file names (M3). An explicit `path:"…"` matches all its words anywhere in the paths. Prefixes need 2+ letters, and fuzzy terms 3+ (1 edit under 6 letters, else 2).
- **The AST is the API's and the builder's currency:** it's serde JSON, tagged by `op`.
  - `Node::to_query` renders canonical text, and `parse(render(ast)) == ast`. That's property-tested, and fuzzed whenever the rendering is within the length limit.
  - Rendering quotes NEAR words that would otherwise read as syntax.
  - Fuzzing found three round-trip bugs before merge: syntax-like phrase words in NEAR, a lone `!` before `)`, and over-long NEAR chains. All are fixed and kept as regression cases.
- **Limits on untrusted input:** 2,048 bytes, 64 clauses (each word of a phrase inside NEAR counts), nesting depth 16, 16 words per NEAR chain.

**M2 implementation decisions (API and auth):**
- **New crate `lodestar-api`** holds the `/api/v1` router: `auth`, `setup`, `login`, `logout`, `password`, `parse`, `search` (GET with `q`, POST with `q` or an AST), `torrents/{hash}` (detail plus the first 500 files and a magnet link) and `torrents/{hash}/files` (paged). It runs with `ConnectInfo` for per-IP limits.
- **Auth follows §12:**
  - **First run:** with no password set, a one-time setup token (`XXXX-XXXX-XXXX-XXXX`) is logged at startup. Entering it with a new password (10+ characters) claims the instance, and the token is then spent.
  - **Passwords:** Argon2id at OWASP's baseline (19 MiB, 2 passes), with a random salt. They're stored in `data/auth.json` (mode 0600, written atomically) rather than in SQLite, so the API never needs the writer's connection.
  - **Sessions** are signed cookies: an expiry plus a nonce, HMAC-SHA256'd with a random 256-bit key. They last 30 days, are `HttpOnly` and `SameSite=Strict`, and get `Secure` with `http.secure_cookies`. Changing the password rotates the key, which ends every session. Signing out ends one session on the server: `auth.json` lists it, as a hash of its nonce, until its last cookie would expire (X-sec-SD-22). A session needs the cookie and the page's own value, which signing in returns and the page sends as `X-Lodestar-Page`; the value is for the port the server listens on (X-sec-SD-01).
  - **Rate limit:** login, setup and password changes share a per-IP token bucket (a burst of 5, then one every 12 s). Argon2 itself runs on the blocking pool.
  - **CSRF:** writes must be `application/json`, and a present `Origin` must match `Host`.
  - **Not yet:** trusted reverse-proxy headers (so behind a proxy the limit is per proxy), API keys (with Torznab, M7) and API rate limiting beyond login.
- **What's open:** the page, `/healthz` and `/metrics` (no torrent names) stay open. `/api/status` and `/api/v1/*` need a session. The page asks for setup or login itself.
- **Search API:**
  - Up to 200 results per page.
  - Offset paging stops at a 10,000-result window; stable cursors arrive with searcher leases (§8).
  - Sorts: relevance (phase-1 BM25 until the M4 re-ranker), discovered, size and files, ascending or descending.
  - Totals are exact for now. The "≈ above 100k" estimate comes with the p95 work.
  - Hits are enriched from SQLite by id, and a torrent deleted since indexing drops out of the page.
  - **A client-supplied AST must re-render and re-parse to itself,** so the API only accepts trees the parser could produce.
- **Logs go to stderr,** keeping stdout free for command output.

**M2 implementation decisions (latency):**
- **Query words match "units":** each word's whole-word token where it has one (`1080p`, `x265`, `s01e02`), otherwise its single part. The parts of a whole word are no longer phrased.
  - The index always stores the whole-word token next to the parts, so nothing typed the same way is lost.
  - The win: the `p` of `1080p` occurs in most names, and phrasing it made two- and three-word queries about 60 ms p95 at 1M torrents. Matching units brings them to about 8 ms.
  - Words joined by punctuation (`5.1`, `WEB-DL`) still also match their parts as a phrase, so `DD5.1` is found by `5.1`.
  - Hits read ids from the `id` fast field. The docstore is only for names, which tools and tests read.
- **`search-bench`** builds or reuses a synthetic corpus and runs seven query classes end to end (parse, compile, top 50, rows from SQLite). It reports p50, p95, p99 and max per class, and `--gate` fails on a missed §3 target.
  - CI gates at 200k torrents (under 2 minutes).
  - At 1M torrents every class passes, with p95 in ms: common word 2.9, rare word 0.6, two words 7.8, three words 8.1, phrase 8.0, word + filter 9.2, browse 19.3.
  - The 10M measurement, and what it took, is recorded under "latency at 10M" below.
- **The M2 "minimal UI" is the embedded status page:** setup and login, a search box, results, KPIs and the funnel. The SvelteKit app (`web/`, §10) starts with M5, where its toolchain, budgets and CI gates come in together. A throwaway intermediate UI would only be rewritten.

**M2 implementation decisions (importer, finishing M2):**
- **bitmagnet importer** (`lodestar import-bitmagnet <postgres-url>`, crate `lodestar-sources-importers`):
  - It reads `torrents`, `torrent_files` and `torrent_pieces` (piece length and count) in `info_hash` order, in batches of 1,000. A cursor file in the data directory makes it resumable, and re-importing is idempotent.
  - **The source can't be written:** the session is set to `TRANSACTION READ ONLY`, so PostgreSQL refuses any write.
  - **Rows land in `torrents`, flagged `imported`, not in the unverified tier (§18.5).** bitmagnet fetched and verified this metadata from the DHT itself. Third-party dumps without info dicts will go to the unverified tier.
  - bitmagnet's `created_at` becomes `discovered_at`.
  - **Incomplete file lists** (`over_threshold`, `no_info`, or fewer file rows than `files_count`) are flagged `files_partial`.
  - At startup the server queues up to 50,000 of them for re-fetch through the peer finders. A fetched info dict **upgrades the row in place** (file blob, counts and flags, with the import provenance kept), and the change goes to `reindex_log` (migration v3) so the indexer replaces the document. The index's commit payload now carries both watermarks.
  - **Deferred to M3:** bitmagnet's parsed titles (`torrent_contents`/`content`) arrive with claims (§18.5), and the per-bitmagnet-source rows (`torrents_torrent_sources`) with source-level provenance. For now an import is credited to one `bitmagnet` source.
  - CI runs the importer test against a PostgreSQL 16 service.
- **Peer finders reply on their own channel.** `SourceCtx::peer_replies` goes straight to the fetch pool, bypassing the have-filter. Otherwise a lookup for a stored-but-partial key was diverted as a rediscovery. Replies are marked, and the pool ignores replies for keys it has already finished, so they're never counted as harvested.

**M2 implementation decisions (latency at 10M):**
- **The first 10M run missed most targets.** p95 in ms: two words 77, three words 89, phrase 79, word + filter 74, browse 185. Only the one-word classes passed. Broad queries visit every match, and five changes brought them inside budget.
- **Block-max WAND doesn't carry the load.**
  - Tantivy prunes only flat term unions and flat term intersections.
  - On very common terms, whose scores are nearly uniform, pruning measured slower than visiting every match: `1080p` took 68 ms pruned against 38 ms unpruned.
  - Counts therefore stay exact; they come free in the full pass. The "≈ above 100k" estimate waits for a ranker that doesn't visit every match.
- **1. Segments are searched in parallel,** up to the 4 cores §3 assumes. This was worth about 3×.
- **2. Top-level ranges are checked in the collector,** straight from the fast-field columns, whenever another clause can drive the query.
  - A range docset inside an intersection seeks or scans the column for every candidate. Reading the candidate's value directly is cheaper.
  - Negations (`-x`, `private:no`) don't count as drivers, because they match nearly everything.
  - Ranges under `|` or `-` stay in the query. A test checks that both forms select the same torrents.
- **3. A `text` field holds the name and the path entries together** (schema v2).
  - An unfielded word matches there: one posting list per word instead of a name-or-path union, whose intersections cost two to three times as much.
  - The torrent index grows from 256 to 377 B per torrent, against a budget of 512.
- **4. Ranking is two-phase, as §8 planned.**
  - Phase 1 scores the flat `text` intersection.
  - The best 200 candidates are then re-ranked with the name boosts, at one seek each.
  - Optional boost clauses inside the matching pass had made it about twice as slow.
  - The window is 200, four pages of 50, rather than ~1,000. At 1,000, top-k upkeep alone cost 7–9 ms p95 on two- and three-word queries.
  - Order is exact within the window. Deeper pages widen the window to cover them.
  - Words under `|` or `-` keep the boost inline.
- **5. Browse is cached per segment.**
  - Fast-field sorts use a small top-k pass. Each segment's top-k and count are cached until that segment's deletions change, keyed by the query's AST, plus the time when it has relative dates.
  - A near-real-time commit therefore costs only a search of its new segment, instead of emptying a cache per index generation.
  - `search-bench` reports cached browse (gated by §3) and cold browse (not gated).
- **Result at 10M** (4 cores, 500 queries per class, top 50 with rows loaded from SQLite). p95 in ms:

  | Class | p95 ms | Target |
  |---|---|---|
  | One common word | 8.4 | 30 |
  | One rare word | 2.6 | 30 |
  | Two words | 16.4 | 30 |
  | Three words | 17.5 | 30 |
  | Phrase | 29.5 | 30 |
  | Word + filter | 19.3 | 30 |
  | Browse, cached | 1.9 | 50 |
  | Browse, cold (not gated) | 67.8 | — |

  - **Phrase is at the edge.** Its tail is name-only phrases over very common adjacent pairs, each needing a position check. If it regresses, the fallback is a name-bigram field, which makes a two-word phrase a single term.
  - CI gates the same classes at 200k on every PR.

**M3 order (overlapping M1 and M2):** M3 starts before M1's real-network measurements and M2's importer are finished. Those measurements only need a running deployment, and the importer barely touches enrichment.
- **First, pure crates:** the release parser, then `classify` (extension registry, composition, content type, junk score). They don't touch the store, pipeline or search code.
- **Next, now that the importer and the 10M search measurement have merged (#21):** the worker boundary, then the file index and title fields.
  - The importer writes through the writer that the boundary splits, so it lands first.
  - M3's index changes are then measured against M2's 10M baseline, not mixed into it.
- **Last:** enrichment wired into the prepare step.
- Real crawled names from the M1 run feed the golden corpus as they arrive.

**M3 implementation decisions (release parser, `lodestar-release-parser`):**
- **One pure function, hand-written, no regex crate:** `parse(name) -> Release`. It runs on torrent names, folders and files alike.
  - Words keep their separators and brackets. A lexicon marks *strong* markers (`1080p`, `x264`, `BluRay`) and *weak* ones (`Web`, `French`, `Extended`, `Complete`).
  - The title ends at the first strong marker. Weak markers count after the title, in brackets, in ALL CAPS, or directly before a strong marker (`Movie.FRENCH.DVDRip`). Weak markers aren't pulled back over a year (`Charlotte's.Web.2006`).
  - Years: a year that starts the title belongs to it (`1917`, `2001 A Space Odyssey`). Of two years in a row, the first is the title's (`Blade Runner 2049 2017`). A bare year before a bracketed one is the title's (`Taylor Swift - 1989 (Taylor's Version) (2023)`).
  - Plausible years are 1890–2039 with no clock, so parsing never depends on when it ran and `Cyberpunk 2077` stays a title.
  - Groups: a leading `[Group]`, then `-GROUP` after a marker, then a trailing bracket that isn't metadata. A bare `-GROUP` with no marker counts only in dotted scene names (`Doom.Eternal-CODEX`, not `Spider-Man`).
  - Anime ` - 05` numbering needs anime evidence (a leading group, zero padding or a range), so `Adele - 30 (2021)` stays an album.
  - Music, book and scene-music names (`Artist_Name-Album-WEB-2024-GROUP`) get artist, album and author fields from the title. This only happens when there's no video or episode marker.
- **Bounded on untrusted input:** at most 512 bytes and 96 words, never panics. It's property-tested (determinism, and title and group text always taken from the name) and fuzzed (`fuzz/release`; 660k runs clean on first add). A parse costs about 7 µs.
- **`PARSER_VERSION`** is part of the stored enrichment's version. A parser change re-derives the records in the background and reindexes them in place (see "search fields" below). It was planned for the index directory name, but in-place reindexing needs no second index on disk.
- **`is_uninformative`** flags hashes, random short words and generic names (`New Folder (2)`, `Season 1`) for the ambiguity flag. Picking the effective title from files and folders belongs to `classify`, which has the file tree.
- **Golden corpus:** 316 hand-labelled names across movies, TV, anime, music, software, games, books, Cyrillic and CJK. No third-party suites were copied (guessit's data is LGPL-3.0).
  - The gate is 95% field accuracy, scored over expected and parsed fields together, so invented fields count as misses.
  - It's 99.9% on the whole corpus, but the same hand wrote the labels and the parser. The fairer number is a 59-name holdout batch, written after the parser and scored before any fix: **97.2%** (382 of 393 fields).
  - That run found real bugs (`Saga` as a pack word, noise words moving the title end, a free bracket mistaken for a group), which are fixed. It also found two label errors, which are corrected.
  - Two known misses stay in the corpus: `debian-…-amd64-netinst.iso` reads `netinst` as a group, and `IMG_2034` reads 2034 as a year.
  - Real crawled names from M1 are the next corpus source. A 95% pass on them is the gate that matters.

**M3 implementation decisions (classification, `lodestar-classify`):**
- **One pure function:** `classify(name, files) -> Classification`. Files arrive with decoded paths, so the crate needs neither metainfo nor the store. Wiring it into the prepare step (§19.4) is the last M3 slice.
- **Ten categories** (§8) come from an extension registry. Split-archive parts (`.r00`, `.001`, `.part2.rar`) are archives. Extensions are read into a stack buffer, so 200k files don't allocate per file.
- **Composition:**
  - Per-category counts and bytes, with padding kept apart.
  - Percentages are whole numbers. Any non-zero share is at least 1 and only a complete one is 100, so `cat:software=0` and `cat:video=100` mean exactly that.
  - `torrents.comp` format 1: a version byte, a varint mask of the non-empty entries, then a varint count and bytes for each. Decoding is strict (anything the encoder wouldn't write is an error) and property-tested on arbitrary bytes.
- **Structural fingerprints** are a bitset with stable names: `bluray`, `dvd`, `cue`, `sfv`, `par2`, `multipart`, `steam`, `repack`, `sample`, `subs`, `proof`, `nfo`, `comics`, `photos`. They back `has:` and feed the content type and the junk score.
- **Effective title:**
  - An informative name keeps its own identity (title, year, episodes, group). It only borrows missing quality fields (resolution, codecs, container) from the largest dominant file.
  - An uninformative name takes the most informative parse among the 3 largest dominant files (skipping samples and disc stream files), the shared top folder, and the folder above `BDMV/`/`VIDEO_TS/`. It records which one as `resolved` (`files`/`folder`/`structure`), with a confidence.
  - Several episode files resolve to the pack, not the first episode.
- **Content type** (`movie`, `tv`, `music`, `audiobook`, `ebook`, `comic`, `software`, `game`, `images`, `video`, `other`) comes with a confidence.
  - The rules run in order: disc structures, then the dominant category refined by the release (episodic, year, artist, version, platform), then game evidence (console platforms, known game and repack groups, `.nsp`, repack and Steam layouts).
  - A scene release still in its RAR set counts as the movie or show it contains.
  - `torrents.content_type` codes are fixed and never reused.
- **Junk score:** 0–100, the sum of reason weights, capped.
  - Reasons: padding only, empty, double extension (`movie.mp4.exe`), an executable in a media torrent, a `.url` shortcut, lure files (`password.txt`, "visit www…"), a name that doesn't match the files, an archive where media was promised, and HD video under 40 MiB.
  - Executables only count in media torrents, never in software or games.
  - Each reason has a stable key and a plain sentence for the "why" tooltip.
- **Not in M3:** grouping keys and MinHash (M7, with "same file"), the adult flag (it needs its own reviewed word lists), and the swarm-consistency and claim-mismatch junk reasons (with M4 scrapes and §18.5 claims).
- **Verified:** 28 whole-torrent fixtures, written before the first run (27 passed). The miss was disc stream files offered as titles, now fixed. Fixing it also exposed a parser bug, where trailing weak words were stripped with no strong marker. That's fixed too and kept as a golden case.
  - Property tests cover composition counts, shares, the largest file, junk arithmetic, determinism and the blob round-trip.
  - A 200k-file torrent classifies in about 46 ms.

**M3 implementation decisions (worker boundary, `lodestar-cluster` + pipeline):**
- **The boundary runs in-process with one built-in worker** (`WorkerId::LOCAL`), through the same leases and records remote workers will use (§19.2). Single-machine behaviour is unchanged: the M1/M2 pipeline tests pass as they were, funnel counts included.
- **Prepare and commit are split (§19.4).**
  - `Store::write` now commits `Prepared` records: the derived row, the compressed file-tree blob, the extra keys and (when archiving) the dict minus `pieces`.
  - A `Preparer` builds them off the writer with a fork of the store's blob dictionaries.
  - Prepared and in-transaction inserts are tested to give identical rows, blobs and extras. A blob naming an unknown dictionary rolls the transaction back.
  - `NewTorrent` stays as the convenience path (importer, tests).
  - The worker's prepare stage parses each fetched dict, runs the blocklist pre-check and prepares in batches on the blocking pool. The writer only fences, runs the authoritative blocklist check and commits.
- **Leases (§19.3)** live in a `LeaseTable` in the new `lodestar-cluster` crate.
  - One lease per key. The first claim wins and later claims add their source bit.
  - Fencing tokens carry the coordinator's start time as an epoch, so tokens from before a restart never match.
  - Leases expire when their worker is silent for 10 minutes, and expired keys are re-granted with their cohort and sources.
  - A property test drives random claims, commits, losses, stale reports, silences and expiries over three workers. It checks that harvested equals ended plus in flight and that a spent token never releases anything.
- **Exactly-once accounting:**
  - The coordinator counts "harvested" at grant.
  - The pool reports losses through two new `Funnel` hooks (`admitted`, and `lost` with the key). Their defaults keep the pool's standalone behaviour; the worker's funnel hands losses to the coordinator under the lease's token.
  - The writer ends a lease only after the have-filter knows the key. A rediscovery in between is held and relayed to the pool as a reply, which the pool drops once the key has left, so it's never fetched again.
- **The built-in worker claims key by key:** the table is a function call away, so batching claims (≤ 512 or 250 ms) belongs to the wire protocol. Its heartbeat runs every 5 s.
- **Restarts:** keys saved in the fetch queue are leased again at start, without a new harvest. Leases aren't persisted separately, because with one worker the saved queue is exactly the set of open leases. Remote workers will persist them with the queue (§19.3).
- **Metrics:** `lodestar_leases_{granted,held,stale,expired}_total` and `lodestar_leases_outstanding`.
- **Not in this slice:** the network protocol, joining, the replicated have-filter and the coordinator's store check for lagging replicas (all v0.6, §14), and wiring enrichment into prepare (the last M3 slice). If the built-in worker's heartbeat stalled past the TTL, an in-flight result would be dropped as stale. That needs a runtime starved for minutes, and re-assigning work belongs with remote workers.

**M3 implementation decisions (enrichment storage and backfill):**
- **Enrichment runs in the worker's prepare step (§19.4).** It decodes the file paths with the torrent's path encoding, runs `classify` and attaches the result to the `Prepared` record. The writer stores it in the same transaction as the torrent.
- **Storage reuses the V1 schema; there's no migration.**
  - `torrents.content_type`, `junk_score` and `comp` hold the filterable values.
  - `torrent_parsed(torrent_id, parser_ver, data)` holds the full record, which the index and the UI read back without classifying again.
- **The record (`classify::Record`) is line-based text:** an `e1` header, then `key<TAB>value` lines for the type, confidences, junk score and reasons, structure, depth and the effective release under `r.` keys. Each alternative title gets its own `r.alt` line, so a comma in a title survives.
  - Fields at their usual value (not ambiguous, full title confidence, no junk, no structure, depth 0, one extension) are left out. That took the synthetic corpus's mean from 244 to about 144 bytes, since the record is the store's second-largest table after file trees.
  - Control characters in values become spaces, so a crafted name can't add a line.
  - Decoding is strict: an unknown key or a bad value is an error. The round-trip is property-tested. Any format change bumps `CLASSIFY_VERSION`, so stored records are derived again rather than left unreadable.
  - Text was chosen over a binary codec because it's small enough, it's readable in `sqlite3`, and the release fields can grow without a format change.
- **`ENRICHMENT_VERSION` = `PARSER_VERSION << 16 | CLASSIFY_VERSION`** is stored as `parser_ver`. Any parser or classifier change makes every stored record outdated.
- **Background backfill in the writer:** torrents with no record or an outdated one (imports, rows stored before M3, an older parser) are enriched 256 at a time in id order, from an always-ready branch of the writer's loop. Fetch results and rediscoveries interleave with it, because the loop's select is unbiased.
  - Each batch appends to `reindex_log`, so the live indexer picks up the new fields.
  - After an error the backfill stops until the next start, rather than retrying in a loop.
  - Metric: `lodestar_writer_enriched_total`.

**M3 implementation decisions (search fields, schema v3):**
- **The index reads the stored record** (`torrent_parsed` plus `torrents.comp`), never re-classifying. A torrent not enriched yet is indexed without the fields, and the backfill's `reindex_log` entry fills them in later.
  - A new index starts following `reindex_log` at its current head, because everything it indexes is read after those changes. Otherwise the first start after this upgrade (backfill plus schema rebuild) would index the corpus twice.
- **`title`:** the effective title and each alternative title, with positions for `title:"…"`. An unfielded word that is in the title adds a boost of 2 to the phase-2 re-rank (the name's is 3), so a torrent whose files say it's the thing outranks one that only mentions it in a path. It isn't part of matching, since titles come from the name and paths, which `text` already covers.
- **One `tag` keyword field, `key:value` terms,** for `type`, `res`, `hdr`, `codec`, `audio`, `lang`, `group`, `has` and `resolved`. That's one term dictionary instead of nine fields, and it's a fast field, ready for term facets.
  - Query values are normalised by running the release parser over them (`codec:x265` → `h265`, `res:4k` → `2160p`, `hdr:dovi` → `dv`, `audio:DD+` → `eac3`, `lang:french` → `fr`). An unrecognised plain value is taken as written (`lang:fr`, `res:1080` → `1080p`).
  - Normalising at parse time means the AST holds the stored form and still round-trips. Lists use commas (`type:movie,tv`), as `ext:` does, since `|` is the OR operator.
  - `type:`, `has:` and `resolved:` are checked against their fixed names and list them in the error.
  - `ambiguous:` is a flag (`flag:ambiguous`).
- **`year`, `s`, `e` are multi-valued numbers in the inverted index.** Every number of a span is indexed (capped at 50 years, 100 seasons, 500 episodes), so `s:2` finds an `S01-S03` pack. They aren't fast fields, so their ranges stay in the query rather than in the collector.
  - `e:` is the release's own episode (and absolute number). A season pack's episodes belong to its files, which `file:(…)` covers.
- **`junk`** is a fast field, 0 until enriched. **Category shares** are 20 fast fields (`cat_{count,bytes}_{category}`), written only when non-zero.
  - In the collector, a missing value reads as 0. In a query, a range that includes 0 runs as "everything but the torrents above it", so `cat:software=0` is exact.
  - A segment where no torrent has a category has no column at all, and the collector treats that as all zeros.
  - `cat:video` alone means any share (1–100).
- **Measured:** 100k synthetic torrents.
  - The index is 404 B per torrent (it was 377 B; the budget is 512). `title` costs 9 B and `tag` 8 B; the shares cost about 1 B per common category.
  - The canonical store is 764 B per torrent, of which `torrent_parsed` is 160 B.
  - At 200k, a new "word + facets" latency class has p95 1.0 ms, and every gated class still passes with wide margins.
  - Enrichment runs at about 20k torrents/s on one core.

**M3 implementation decisions (file index, `file:(…)`):**
- **A second Tantivy index, in `files/` inside the torrent index's directory,** one document per file. It records the torrent id, the file's position in the list, the name (with positions), the directory names, the extension and the size. Smart coverage indexes every file of a torrent with ≤ 1,000 files. In larger packs it indexes files of ≥ 5 MiB, plus smaller ones of a media, disc, archive, ebook, subtitle or software category; documents and images there (covers, thumbnails, `.nfo`) are left to the torrent's paths. Padding and hidden files are never indexed.
- **Each index keeps its own watermark in its own commit payload,** instead of the shared SQLite watermark planned in the M2 log.
  - Each watermark is atomic with its own documents, which a SQLite row can't be with a Tantivy commit.
  - The indexer follows the store from the lower of the two, adds to whichever index is behind, and commits the file index first. A crash between the two commits leaves one index behind, and the next catch-up fills only that one. This is tested by deleting the file index and watching it rebuild while the torrent index keeps its documents.
  - `reindex_log` is followed per index too.
  - When the file index is ahead, a `file:(…)` set can name a torrent the torrent index doesn't have yet. That torrent just isn't found until it's indexed.
- **The language:** `file:(…)` takes words, phrases, NEAR, prefixes, fuzzy words, `name:`, `path:`, `ext:` and `size:`, combined freely. Every clause must hold for the same file.
  - A plain word matches the file name or a directory, and `path:` only directories. Phrases and NEAR use the file name's positions, so `file:"dark knight"` finds one file named that, which `path:` (no positions) can't tell apart from two files.
  - `file:word` and `file:"phrase"` are shorthands. Anything else inside is a parse error that lists what's allowed.
- **Evaluation:**
  - A clause runs on the file index first and gives one sorted list of torrent ids per file-index segment. The lists are cached per segment, keyed by deletions, the browse cache's scheme. A near-real-time commit only costs a search of its new segment, and paging or retyping the words around a clause costs nothing.
  - At the top level, beside a clause that drives the query, the set is checked in the collector with a binary search per list for each candidate.
  - Alone, or under `|` or `-`, it selects documents by reading each segment's `id` column against a bitset of the ids, which is about 9× faster than a term set over the ids (3 ms against 27 ms for 100k torrents at 200k).
  - The browse cache key includes the file index's generation.
- **Matched files:** `SearchIndex::matched_files` gives the positions of a hit's files that match any `file:(…)` clause of the query. The search API returns them as `matched_files` (at most 20) on each hit of a query with a file clause.
- **Size, 100k synthetic torrents (30 indexed files per torrent):** 722 B per torrent, 24 B per file. That's within the §3 smart budget of 800 B.
  - It got there in two steps. First, no field norms: file clauses are never scored, so norms only cost 3 bytes per file.
  - Second, a zstd (level 19) docstore with 1 MiB blocks. Nothing is stored, but Tantivy keeps a 4-byte offset per document, which lz4 barely shrinks: 119 → 26 B per torrent.
  - The size report gates it.
- **Latency at 200k:** the gated "word + file clause" class has p95 2.2 ms (8.7 ms before the cache). Its four clauses repeat, so most of its queries hit the cache.
  - A broad clause's first evaluation is linear in its matching files, about 20 ns each (13–25 ms for `ext:mkv size:>1GB` at 200k). After that it comes from the cache in about 0.01 ms. A broad clause alone then searches in about 3 ms.
  - At 10M, a first broad evaluation would take on the order of a second. The fix, when the 10M measurement asks for it, is to evaluate the clause only against the torrent query's candidates when they're fewer than its matching files.
- **Indexing throughput** falls from about 4k to 2.8k torrents/s with the file index. That's far above any crawl rate, and it only matters for rebuilds.

**M3 implementation decisions (`title_stem`, the plurals fallback):**
- **The stem tier is a fallback, not part of every query** (owner's decision). Matching each word by its exact form *or* its title stem would make every word a union, and unions cost 2–3× inside intersections at 10M (see "latency at 10M" above), for a small gain: most queries already match exactly, and `knight*` or `~knigth` cover the rest.
  - `search_with_fallback` runs the exact query first. If it finds fewer than 10 torrents and some word has a stem, it runs again with each such word matching its exact form anywhere **or** its light stem in `title_stem`, and keeps that result when it finds more.
  - The total decides, so every page of a query takes the same branch. The API returns `"stemmed": true` when it did, for the UI to say plural forms were included.
  - A stem-only match scores a constant 0.25, under a typical exact BM25 score, so exact matches rank first.
  - Negated words stay exact: the tier widens what a query finds, never what it excludes. Phrases, prefixes, fuzzy words and `name:`/`path:` don't stem; `title:` does.
  - Broad queries never pay for it. At 200k every latency class kept its p95 within noise, and 9 of 2,700 benchmark queries took the fallback, all in narrow filtered classes. `search-bench` now searches the way the API does, so the gate covers it.
- **The stemmer is light: plurals only** (`-s`, `-es`, `-ies`; possessives are already split off by the tokenizer). A stem match still counts in totals, so wrong conflations matter.
  - Porter2 conflates unrelated titles (`organization`/`organ`, `university`/`universe`, `general`/`generous`).
  - `-ing`/`-ed` rules without a dictionary break short words (`king`, `red`, `bed`).
  - Words under 3 letters aren't candidates. Words under 4 keep their `s` (`bus`, `gas`, `yes`), and a short list of non-plurals stays as is (`news`, `series`, `species`, `does`…).
  - Only titles are stemmed: names keep exact matching (§8).
- **Size:** `title_stem` costs about 3 B per torrent (words only, no norms). The torrent index is 408 B per torrent at 100k (budget 512). Schema v4.
- **Name patterns** belong to the §20 rule engine (an M4 add-on), so M3 doesn't build them.

**M4 plan (swarm health; approved by the owner):**
- **Owner decisions:**
  - **Hot columns are safe in-memory atomic arrays, not mmap'd files.** The workspace forbids `unsafe`, and mapping a file needs it.
    - They're snapshotted to `data/hot/*.col` with a stamp on a clean shutdown. A start without a matching stamp rebuilds them from SQLite.
    - The cost is about 24 B per torrent of RAM (about 240 MB at 10M) counted against the 1 GB memory budget (§3). Narrower trackers and DHT columns (u8, u16) can win back about 50 MB later.
  - **reqwest with rustls** is the HTTP client. It serves BEP 48 scrapes now and becomes the shared per-host client for the §18 HTTP plugins.
- **What exists:**
  - KRPC already encodes and parses BEP 33 (`scrape`, `BFsd`, `BFpe`), but lookups never ask for it.
  - The query parser already recognises `seeders:`, `trackers:`, `dht:`, `seen:` and `time:`.
  - Rediscoveries don't update `last_seen_at` yet. M4 fixes that.
- **Slices (one PR each):**
  1. **`tracker-scrape`:** a pure protocol crate.
     - BEP 15 UDP scrape: up to 74 hashes a packet, connection ids cached for 60 s, and replies checked for transaction id and exact length.
     - BEP 48 HTTP scrape, multi-hash.
     - Fuzz targets and property tests on both parsers, plus in-process fake trackers for tests.
  2. **DHT BEP 33:**
     - `Node::scrape(hash)` runs a get_peers lookup with `scrape=1`. It ORs the K closest responders' filters and estimates with `ln(c/m) / (k·ln(1−1/m))`, where m = 2048 and k = 2.
     - Only the counts are kept, never the filters (§18.7).
     - Scrape lookups get a capped share of the query budget (about 10%), so they serve new, viewed and rediscovered torrents, not decay sweeps.
     - The node also answers `scrape=1` queries from its own peer store.
  3. **Store migration v5 and hot columns** (the content filter took v4 first):
     - `trackers`, `swarm` (indexed on `next_scrape_at`), `swarm_trackers` and `swarm_history`.
     - The history ring holds 14 daily and 26 weekly samples, as u16 seeders and leechers with `0xFFFF` for gaps.
     - Hot columns use a "never scraped" sentinel.
     - `last_seen_at` is written through to SQLite at most hourly per torrent.
     - The size report counts the swarm rows.
  4. **Health service** (the scrape scheduler, in `pipeline`):
     - **Lanes, served by DRR:** interest (detail views, top search hits), new (ids past a scrape watermark, so ingest writes no swarm row), rediscovered (a bounded set) and due.
     - **Decay:**
       - alive torrents every 6 h, doubling up to 3 d while nothing changes;
       - dead torrents every 2 d, doubling up to 30 d;
       - a viewed torrent is refreshed when its data is older than 30 min.
     - **Per tracker:**
       - a token bucket (UDP: one request every 2 s at Balanced, 5 s at Low, 1 s at Aggressive; HTTP slower);
       - a backoff, down and banned state machine;
       - the opentracker rule: a tracker counts as reporting only when s+l+c > 0 (§15).
     - **Never scraped:** `private` and `private_source` torrents, because a public scrape would leak the hash.
     - **The swarm-consistency check** (§8) sets a suspect flag in `swarm`. It's a ranking penalty and a displayed reason, not part of the stored junk score, because swarms change.
     - **Write path:** results go through the single writer as part of `WriteBatch`, and hot columns change after the commit.
     - **Scrape rollups:** requests by tracker and outcome, and hashes by tracker, split into reporting and zero.
  5. **Search on hot columns:**
     - **Filters:** `seeders:`, `trackers:`, `dht:`, `seen:` and `time:`.
       - At the top level they're checked in the collector.
       - Under `|` or `-`, a small custom query handles them.
       - Never-scraped torrents match no range.
     - **Sorts:** seeders, leechers, trackers and seen. The browse cache key adds a 60 s "hot epoch".
     - **The M4 re-ranker** multiplies the 200-candidate window by:
       - `log(1+seeders)`;
       - freshness;
       - a trackers nudge;
       - the suspect penalty;
       - the junk penalty, once stored.
       
       Never-scraped torrents get a neutral prior. Weights live in config, with `?explain=1`.
     - **`search-bench`** gains swarm-filter and swarm-sort classes.
  6. **API, binary and Serve rollups:**
     - `[scrape]` config with a default public tracker list.
     - A swarm section in the detail view: seeders, leechers and completed, "n of m trackers", scrape age, the DHT estimate, per tracker, and history with trend.
     - Hits carry swarm data, and views and top hits feed the interest lane.
     - Serve rollups: searches, latency log buckets and zero results.
     - Metrics, the status page and `operations.md`.
- **Order against M3:**
  - Slices 1–3 don't touch M3 code.
  - Slice 4 changes the writer, so it follows M3's worker boundary.
  - Slice 5 is measured after M3's index changes, so the 10M gate reflects the final schema.
- **Deferred:** the BEP 48 full-scrape discovery source (§18.3, v0.6) gets its own PR after M4, reusing slice 1's HTTP client.
- **Exit:**
  - Seeders and trackers filters and sorts meet §3 at 10M: keyword p95 < 30 ms, browse < 50 ms.
  - Scheduler property tests and the fake-tracker end-to-end test pass.
  - Memory stays flat in a soak run.

**M4 implementation decisions (tracker scrape, `lodestar-tracker-scrape`):**
- **One call is one request to one tracker.** `Tracker::scrape(hashes)` returns counts in request order, with `None` where the tracker gave no entry. Choosing hashes, rate limits, backoff and bans belong to the scheduler (slice 4).
- **UDP (BEP 15):**
  - Each tracker gets its own socket, connected to the tracker. The kernel then drops anyone else's datagrams, and each tracker is one NAT flow. A reply must also carry our random transaction id; anything else is skipped until the deadline.
  - A connection id is reused for 60 s. If a scrape with a cached id is refused, the client reconnects once before believing the refusal, because trackers expire ids on their own schedule.
  - The defaults are a 5 s wait and one retry, not BEP 15's 15 s × 2ⁿ: a scrape can always wait for the next round.
  - At most 74 hashes go in a packet, so a reply fits in 900 bytes. Hosts are re-resolved hourly, and the socket binds the crawler's address (§5), so scrapes leave through the same VPN.
- **HTTP (BEP 48):**
  - The scrape URL follows the convention: the last path segment must start with `announce`. A tracker whose URL doesn't is treated as not supporting scrapes.
  - reqwest runs on rustls with the `ring` provider. reqwest's default, aws-lc, is a C/CMake build that complicates the Windows and musl targets.
  - The client ignores `HTTP(S)_PROXY`, because crawler traffic leaves through the bound interface like the DHT does. It follows at most 2 redirects, caps bodies at 64 KiB before reading them, sends 32 hashes per request by default (74 at most), and honours `min_request_interval` up to a day.
  - Errors never include the URL, which may hold a passkey.
- **Reading replies:**
  - A missing count reads as 0, a negative one as 0, and one too large for u32 as `u32::MAX`. An entry with a non-integer count is dropped.
  - A UDP reply with fewer entries than asked leaves gaps. One with more is a protocol error.
  - Error text is cut to 200 printable characters.
  - `Counts::is_reporting` is the opentracker rule: s+l+c > 0.
- **Identity:** a tracker's canonical URL is `udp://host:port` (BEP 41 paths dropped) or the normalised announce URL without its fragment. It's the key the `trackers` table will use.
- **Tests:** in-process fake UDP and HTTP trackers (feature `testing`) model opentracker and inject faults: lost and stray packets, refusals, expired connection ids, truncated replies, HTTP errors and oversized bodies. The parsers are property-tested and fuzzed (`fuzz/tracker_scrape`: 5.0M runs clean on first add).

**M4 implementation decisions (hot columns, process):**
- **Hot columns** (`store::hot`):
  - Five u32 columns: seeders, leechers, trackers reporting, DHT estimate (seeds + peers) and last seen.
  - Relaxed atomics in chunks of 64k ids, allocated on first write and never freed. Readers never wait, and memory follows the highest id written: 24 B per id, about 240 MB at 10M. Ids from 2³⁰ on have no slot.
  - `u32::MAX` is "never scraped" (or "unknown" for last seen), and real counts are capped below it. Last seen only moves forward.
  - One torrent's columns are written one after another, so a racing reader may briefly mix old and new values of one torrent. That's harmless for display and ranking.
  - **Epoch:** it advances at most once a minute while values change, and never otherwise. Search caches that read hot columns key on it.
  - **Snapshots:** one file per column (`data/hot/*.col`), with magic, format, column, stamp, length and an FNV-1a checksum. They're written beside the final name and renamed. Anything missing, from another stamp, truncated or corrupt loads as `None`, and the caller rebuilds from SQLite.
- **How M4 was built (owner decision):** the core slices (DHT scrape, the swarm store, search on hot columns) were built in parallel by sub-agents on the same model and effort as the main session, each in its own worktree, against interfaces fixed first (`HotColumns`, `SwarmUpdate`, `NodeHandle`). This is an explicit exception to CLAUDE.md's "never delegate" list. Every result was reviewed, fixed where needed and tested in the main session before merge. Docs and the status page went to a smaller helper.

**M4 implementation decisions (DHT scrape, BEP 33):**
- **The filters follow the BEP exactly:**
  - 256 bytes, m = 2048 and k = 2.
  - Each IP is hashed with SHA-1 over its raw 4 or 16 bytes. Bytes 0–1 and 2–3, read little-endian, give two indexes mod 2048, and bit `i % 8` of byte `i / 8` is set.
  - The estimate is `ln(c/m) / (k·ln(1−1/m))`. An empty filter is 0, and a full one saturates at about 7,800.
  - The BEP's test vector (192.0.2.0–255 plus 2001:db8::–::3e7, estimate 1224.93) is a unit test, within ±0.01, so a wrong bit or byte order can't slip through.
- **Answering scrapes:**
  - The peer store keeps each announce's `seed` flag.
  - A `get_peers` with `scrape=1` gets `BFsd` (seeds) and `BFpe` (other peers) over the live peers of both address families, but only for a hash we store. A node without the hash sends no filters, as libtorrent does.
  - `noseed` leaves seeds out of `values`.
  - Read-only nodes still answer nothing (BEP 43).
- **Scrape lookups are their own kind:** a get_peers lookup with `scrape=1`. It has its own queue (1,024 requests, then refused), at most 16 at once, and its own completion: it never emits a `Lookup` harvest, so scrapes don't feed the fetch pool.
- **Budget:**
  - Scrapes get 10% of the query rate, paid when a lookup starts, at 20 queries a lookup. That's 1.25 lookups a second at Balanced, 0.25 at Low and 5 at Aggressive. The bucket always holds at least one token, so Low still scrapes.
  - A scrape query refused by the global limiter puts its node back to "fresh" and resumes the lookup next tick. Failing it would end scrapes early with few filters, because throttled sends count as failures for other lookups.
  - A scrape still running after 30 s answers with what it has.
- **Merging:**
  - The estimate ORs the filters of the K = 8 closest responders that sent any, and `responders` says how many that was.
  - Responders without filters give up their slot to the next node, for the first K of them. A scrape therefore asks at most about 2K nodes, and nodes that don't store the hash can't crowd out the ones that do.
  - `responders = 0` means no node near the hash stores it: "unknown", not "dead".
- **Only counts leave the actor (§18.7):** `NodeHandle::scrape(hash) -> Option<DhtEstimate { seeds, peers, responders }>`. Peers learned by a scrape lookup are dropped with it.
  - `None` means the queue was full or the node stopped.
  - `Node::handle()` gives a cloneable handle. `DhtSource::node_handle()` publishes it while the node runs, for the scrape scheduler.
- **Lookup bookkeeping:**
  - Maintenance lookups are counted as all lookups minus get_peers and scrapes.
  - The thin-table re-bootstrap waits only on non-scrape lookups, so steady scraping can't starve it.
- **Metrics:** `scrapes_requested`, `scrapes_completed`, `scrapes_dropped` and `scrapes_with_responders` (in `Stats`; exported with slice 6).
- **Tests:**
  - unit tests for the filters (test vector, union, accuracy from 10 to 2,000 addresses);
  - the peer store's seed handling;
  - the lookup's merge and slot rules;
  - the low-rate budget;
  - a raw-client test of the answers (`scrape` off: no filters; on: correct filters; `noseed`; an unknown hash);
  - an in-process network test. Four seeds and seven leechers on distinct loopback IPs announce to six nodes, and a crawler's `scrape` returns exactly 4 and 7. An unknown hash returns zero responders. It was stable over 8 repeated runs.

**M4 implementation decisions (store: swarm tables, history, last seen):**
- **Migration v5** adds four tables (the content filter's tables took v4):
  - `trackers`: the scrape list.
    - Ids are `AUTOINCREMENT` within u16 and never reused, because `swarm_trackers` packs them. A reused id would credit old counts to a new tracker.
    - The canonical URL is unique.
    - `state` records health: ok, backoff, down or banned.
  - `swarm`: one row per scraped torrent. A torrent without a row has never been scraped.
    - The DHT estimate columns are NULL when there's no estimate.
    - `next_scrape_at` is indexed for the scheduler's due lane. A test pins that the due query walks the index without a sort.
  - `swarm_trackers`: per-tracker counts, only for trackers that report the hash (s+l+c > 0).
  - `swarm_history`: the ring buffer.
  
  All four cascade when a torrent is deleted.
- **One scrape round is one `SwarmUpdate`,** applied in the writer's transaction (`WriteBatch.swarm`):
  - The store keeps what it's given. Which number counts as "seeders" is the scheduler's rule.
  - An update for a deleted torrent is skipped and reported as `false` in `Written.swarm`, rather than failing the batch.
  - Per-tracker detail is replaced each round and deleted when nothing reports.
  - **An unanswered round** (no tracker answered, no DHT estimate) changes only `next_scrape_at`. A tracker outage isn't a dead swarm: the counts, history and per-tracker rows stay, `last_scrape_at` stays the time of the last answer, and `SwarmUpdate::hot()` is `None`, so the hot columns keep their values. A torrent's first scrape still gets a row, so it leaves the new lane. With nothing checked and no DHT estimate, it reads as never scraped.
- **Per-tracker blob, format 1:**
  - Layout: a version byte, the scrape time as a varint, then per tracker its id (u16), seeders, leechers and completed as varints.
  - Every entry comes from the same round, so the time is stored once.
  - Decoding is strict: only canonical varints, and anything the encoder wouldn't write is an error.
- **History ring, format 1:**
  - Layout: 169 bytes. A version byte, the newest day and week numbers, then 14 daily and 26 weekly (seeders, leechers) u16 samples, newest first.
  - `0xFFFF` is a gap and counts saturate below it. A day or week keeps its latest sample, and samples older than the ring are dropped.
  - It's kept only for swarms that were ever live, or that someone looked at (`interest`). Once kept, it follows the swarm down to zero, because "this died" is the point of a history.
  - A corrupt ring is replaced rather than failing the batch: it's derived data.
  - `trend` is the least-squares slope of the last 7 daily seeders samples, in seeders per day. It needs 3 or more samples.
  - Property-tested: round trips, arbitrary bytes, and gaps staying gaps.
- **Last seen:**
  - Rediscoveries now carry their time.
  - `torrents.last_seen_at` is written through only when it moves forward by an hour or more (`LAST_SEEN_WRITE_EVERY`). The hot column holds the exact value.
  - So SQLite is at most an hour behind after a crash, and busy torrents cost one write per hour, not one per sighting.
- **Rebuilding hot columns:** `Store::load_hot` reads `swarm` and then `torrents.last_seen_at` in id-ordered chunks of 10,000, one short statement each. A rebuild therefore never pins the WAL. A torrent without a DHT estimate keeps "never" in that column.
- **`flags::PRIVATE_SOURCE` (bit 10):**
  - It's set when only private sources reported a key. It's carried from the fetch pool (`FetchedKey.private_source`) through the worker's `Results` to the commit.
  - The scheduler's lanes (`due_for_scrape`, `unscraped_after`) skip it and `flags::PRIVATE`, so neither ever reaches a public scrape.
  - **A public sighting makes it public.** The store clears the bit on a public rediscovery (`Touch.public`), and on a public commit of a stored torrent.
  - Nothing sets it on a stored public torrent. A partial-import upgrade keeps it only when both the stored row and the new commit are private-source.
- **Scheduler lanes:**
  - `unscraped_after(id)` is the new lane: torrents with no `swarm` row, past a watermark, so ingest writes no swarm row. When it finds none, the scheduler moves the watermark to `max_id()` (one index probe), so it doesn't walk the same scraped ids again.
  - `due_for_scrape(now)` is the decay lane, most overdue first.
- **Size** (the 50k synthetic size report, with every torrent scraped once and 40% of swarms live):
  - Swarm health costs **132 B per torrent**:
    - history 73 B;
    - `swarm` 30 B;
    - its due index 14 B;
    - per-tracker 14 B.
  - The whole store is **926 B** against the 1,024 B gate, so it still passes, with 98 B left. A history row costs about 180 B with page overhead, so the share of live swarms drives the total.
- **W8 formatters (`web/src/lib/format/`), choices that clarify `docs/metrics.md` §3:**
  - Estimated and sampled values share one input, `{ value, approx: true }`, and print `≈` + U+00A0 + value. The panel reads `sampled` from the response and shows the `sampled_note` message once; the formatter has no `sampled` flag.
  - `formatRate` wraps `{n}/h` and `{n}/d` itself, and `formatRelative` takes the translated `just_now` string in `opts.justNow` (small en/zh fallback). W4 replaces both with messages.
  - Rounding that would reach the next unit steps up (`1023.9 KiB` → `1.00 MiB`, `59.6 s` → `1 min`, `47.96 hr` → `2 days`, `999.6 ms` → `1 sec`). Bytes pick their digit count from the rounded value, so `9.996 GiB` prints `10.0 GiB` and `99.96 MiB` prints `100 MiB`, which keeps the fixed-digit alignment.
  - Bytes, percent, share, rate, latency and span treat negative input as invalid (`—`). Count, compact and score keep plain `Intl` output; only `formatDelta` uses U+2212.
  - `formatDelta` takes `kind` (`count`, `compact`, `percent`) plus percent digits; `formatDateFull` takes a `bucket` (`hour`, `day`, `week`); `formatRelative` uses month = 30 d and year = 365 d.
  - An unknown or empty `timeZone` falls back to the browser's zone instead of throwing. Percent `<`/`>` edges are detected from the `Intl` output itself, so they match the displayed digits.
  - Size histograms: `sizeBinEdges(fromExp, toExp)` labels power-of-2 edges with `formatBytes`; `sizeBinLabel` joins two edges with a no-break space and an en dash. Labelling only; the server owns the bins.

**Theme compiler (W1):** decisions that clarify §10.18.
- **Derivation constants are fitted once.** Each rule is a lightness shift (or a mix toward `primary`/`accent` for dividers and tints). The constants are tuned so Riverstone lands within ΔE_ok ≤ 0.5 of the §10.18 table, and every theme inherits them. Light and dark have separate constants. **Riverstone's published values (`docs/design-tokens.md` §1–4) are a contract, so the compiler pins them byte for byte** (`PINS` in `themes.ts`); a test checks the rules alone stay within ΔE_ok 0.5 of each pin.
- **`neutral-content` is derived to reach 4.5:1** on the neutral fill: the better of text/surface, shifted in lightness only if neither passes (Riverstone light: `#193038`, 4.55:1).
- **File layout:** one file per family, `web/themes/<family-id>.json`, with `id`, `name`, `group` (`official`/`accessibility`/`community`/`original`), optional `license`/`source`, and `light`/`dark` palettes (the `docs/themes.md` layout). The compiler expands it into `<id>-light` and `<id>-dark`.
- **Gates beyond the §10.18 list**, so the contract in `docs/design-tokens.md` holds in every theme:
  - `muted-text`, `warning` and `error` ≥ 4.5:1 on both grounds;
  - each `*-content` ≥ 4.5:1 on its fill (the accent fill only warns, since design-tokens allows large/bold labels there);
  - text on the hover and selected tints ≥ 4.5:1.
- **Riverstone is grandfathered on categorical ΔE_ok only**, never on text contrast. The accent-fill label (4.03:1, large/bold allowed) stays a reported warning.
- **ΔE_ok and the CVD report run on the data marks** (the colours actually drawn), not the raw categorical inputs, and both Machado 2009 (severity 1.0) and Viénot 1999 are reported side by side.
- **Pre-paint storage contract:** `localStorage["lodestar.theme"]` holds `{ mode: "system"|"light"|"dark", light: { id, vars? }, dark: { id, vars? } }`. `vars` is the cached custom-property map of a non-Riverstone theme. The script sets `data-theme`, `color-scheme` and `vars` on `<html>` and falls back to Riverstone for the resolved mode.
- **`themes.json`** is `{ v: 1, keys: [...], themes: [{ id, name, family, group, mode, contrast: "AA"|"AAA", license?, source?, values: [...] }] }`, with `values` in `keys` order.
- **Dark `info` uses `primary-ink`**, which equals `primary` for Riverstone but may differ for other themes (a dark `primary` that is too dim is lightened).
- **Labels and tints pass by construction (W1c).** A `*-content` label is the best of its preferred colours (primary/status fills: surface or background; neutral: text or surface) when that reaches 4.5:1. Otherwise it is the theme's own text colour moved in lightness only (hue and chroma kept, gamut permitting: a theme such as Tokyo Night Light loses a little chroma to the sRGB gamut), in whichever direction reaches the target with the smaller change, and finally pure black or white. High Contrast aims for 7:1 where the fill allows. The hover and selected tints start from the surface/primary mix and move toward the background's lightness until text on them reaches 4.5:1. If that leaves them within ΔE_ok 2 of each other (Solarized Dark), the selected tint mixes in more primary and is re-shifted until they differ by at least 2, so a hovered row never looks selected (a warn-level gate backs this up). The accent label stays the one warning (large/bold allowed). Riverstone's values are unchanged. All 24 families of `docs/themes.md` compile with zero gate failures (tested against a JSON copy in `web/scripts/fixtures/`).

**B0 decisions (API router split, error envelope):**
- **One module per API domain** in `crates/api` (`auth`, `search`, `torrents`), each with `routes() -> Router<ApiState>`; `api::router` only merges them, one line per module. Session-protected routes are wrapped in `auth::protected`, whose guard reads its `Auth` from a request extension that only `api::router` installs, so a protected route mounted any other way fails closed (500), never open.
- **One error envelope** for every `/api/v1` failure: `{ "error": { "code", "message", "field"?, "start"?, "end"? } }`. `code` is stable snake_case for clients to branch on, `message` a sentence for people, `field` the parameter at fault, `start`/`end` the byte span of a query syntax error. Extractor rejections (bad JSON, query or path; `field` is the serde path to the bad value) and unknown `/api/v1` paths (404) or methods (405) use it too, with house-style messages rather than serde's text. Status codes didn't change. The 401 keeps `setup_required` beside `error`, so the login screen needs no second request.
- **`crates/lodestar/src/services.rs`** builds and wires every service of `serve` and owns the ordered shutdown (the blocklist refresher, then the pipeline, then the live indexer); `main.rs` keeps only the CLI.
**W3 brand pipeline decisions (§10.19):**
- **AVIF is the format; WebP is only the fallback.** Scenes get AVIF at 360/540/724 (quality 32, effort 4) and WebP at 540w only (quality 28, effort 6, smart subsample). Logos get AVIF (quality 40) and WebP (quality 50) at 1x and 2x.
- **The gate is 45,000 B for AVIF 540w.** The largest is about 22 KB, so quality has headroom. The 45 KB ceiling guards the pack, not the encoder setting.
- **Logo display widths:** wordmark 240, horizontal 320, stacked 200 px (§10.19 fixes only the wordmark).
- **Size:** `web/static/brand/` is about 1.5 MiB (scenes 1.1 MB, logos 0.3 MB, favicons 0.13 MB). An earlier setting with three WebP widths came to 3.05 MiB.

**B1 decisions (typed API contract):**
- **Every `/api/v1` body is a typed DTO** in `crates/api/src/dto/` (one file per domain), with utoipa `ToSchema`. Each module lists its handlers in an `ApiDoc`, and `openapi::document` merges them one line per module, as the router does. `GET /api/v1/openapi.json` is open and holds no data.
  - The document has OpenAPI 3.1 paths relative to the server `/api/v1`, a `session` cookie security scheme on every path except `/auth`, `/setup`, `/setup/token`, `/login`, `/logout` and `/openapi.json`, and the error envelope as every operation's `default` response.
  - `lodestar`'s `openapi` binary writes `web/src/lib/api/openapi.json` (pretty-printed, sorted keys), and `npm run api:types` turns that into `schema.d.ts`. CI fails if either committed file is stale.
- **The JSON stayed byte-compatible** with the old `json!` handlers, held there by per-endpoint golden files recorded before the change (`crates/api/tests/golden/`). That's why response fields are declared in alphabetical order (a `Value` serializes its keys sorted). `POST /filters/preview` keeps the declaration order it always had.
- **The `docs/metrics.md` §7 swarm fields are served now as `null`** ("never scraped") until M4 fills them: `seeders`, `leechers`, `completed`, `trackers_reporting`, `trackers_checked` and `last_scrape_at` on hits and detail, plus `dht_seeds`, `dht_peers`, `swarm_trend` and `swarm_history` on detail. The non-nullable M4 fields (`seeders_approx`, `swarm_suspect`, `swarm_trackers`, `last_seen_at`) arrive with M4's values, not as placeholders.
- **B1 doesn't serve the other `docs/metrics.md` §7.1/§7.3 fields yet.** Adding one later is a DTO field plus a golden update, not a new endpoint. The fields are `title`, `resolved_via`, `content_type`, `adult_kind`, `composition`, `junk_score`, `junk_reasons`, `hidden_by_filter`, `why`, `total_approx`, `hidden_junk` and `hidden_count`.
  - `total_approx` comes with B5a (exact count on demand).
  - `hidden_by_filter`, `why` and `hidden_count` come with B15 (the filter decisions on search results).
  - The M3 enrichment fields (`title`, `resolved_via`, `content_type`, `adult_kind`, `composition`, `junk_score`, `junk_reasons`) and `hidden_junk` have no slice in `docs/build-plan.md` yet; the runner assigns one. They read the stored enrichment in `torrents::hit` and `torrents::detail_of`.
- **New endpoints land as a typed DTO plus a 501 stub** (`error::not_implemented`, code `not_implemented`) with an example, then the handler (`crates/api/README.md`).

**M5 decisions (build process and UI conventions):**
- **Spacing uses Tailwind's default scale** (`p-4` = 16 px), restricted to the steps that match the §10.2 ramp: 0, 0.5, 1, 1.5, 2, 2.5, 3, 4, 5, 6, 7, 8, 9, 10, 12, 13, 14 (= 0–56 px).
  - Redefining the scale so that `p-4` = 4 px was considered and rejected. Standard Tailwind written against it would be silently wrong, and no lint can catch that.
  - The ban check rejects off-ramp steps (W2).
  - `docs/design-tokens.md` §5 holds the table.
- **Order of authority (owner, 2026-10-22):** the owner's decisions are the primary rules, recorded in `docs/owner-decisions.md` and extracted from the design session. Then come this plan and the contract docs. `ui-design-skills` fills only the gaps. §10.0 is amended to match. In practice little changes, because §10 was written by applying the skills as the owner then asked; but a skill default can no longer override anything decided here.
- **Themes (owner, 2026-10-22):**
  - Riverstone is the default and official palette, with plum `#9381B6` in categorical slot 6. Seafoam `#92A9A0` stays retired: it was too close to sage.
  - The collection is **24 families × light and dark = 48 themes**. §10.18 names 23 families; the 24th is **Rosewood**, proposed in the palette work (PR #37) and approved.
- **Filtering decisions (owner, 2026-10-22; `docs/owner-decisions.md` §2.7–2.9):**
  - Config files may only **add** to the locked floor. Removals or weakenings (deleting a hash from `blocklist.files`, a floor-marked list's upstream removals) are refused at start-up and go through the app with the effect warning and password.
  - Rule packs are off until chosen and pre-checked in the first-run wizard (§20.6), never on by default. **Superseded 2026-11-04 (owner §2.39):** packs are on by default and shown checked in the wizard, where the user can uncheck any.
  - Blocklist subscriptions are off by default and chosen in the wizard or Settings, with a warning matched to how strict the chosen lists are. The §20.13 refresh mechanics stay as designed.
- **Riverstone colour-blind figures corrected** in §10.18. The palette is unchanged by owner decision.
- **The build runs as parallel slices** (`docs/build-plan.md`, `runner/`).
  - One bar for every slice and review: `runner/standards.md`.
  - Merges happen only with green CI and no blocking findings from a fresh Opus reviewer.

**M5 decisions (filtering, owner 2026-10-22):**
- **Rule packs are off until chosen (§2.8, §20.6).** With nothing stored, `pack_switches` starts from no pack on. Packs turn on only through a stored choice: the wizard (pre-checked there) or Settings through the filters API. The guards and pack logic are unchanged. **Superseded 2026-11-04 (owner §2.39):** a fresh store writes an explicit on row for every pack in the build (`pack_switches` still reads no row as off, so an Undo to an older snapshot or a store from before the change stays off); the wizard shows them for review and a stored choice records what the user switched off.
- **The 50 µs budget is the owner's (§1.6.6, §20.8).** `LODESTAR_BUDGET_US` is gone. The `filter budget` CI job runs the gate in release.
  - **The first gate wasn't honest.** It judged one torrent, over and over, against rules none of whose words it had, so the narrowing skipped 99% of them. The review made 10% of the rules candidates that matched nothing and measured 16.8–17.0 ms per torrent.
  - **The gate now** judges a varied set of 512 torrents with 1%, 10% and 25% of the rules built on words they have, and about 40 rules per torrent that get the full match (§20.8). It holds the core, 1% and 10%; 25% is reported.
  - **What made it:** compiled queries with a three-valued cheap check (token texts, a Bloom filter of neighbouring tokens, token starts, extensions, sizes, tags); an index keyed on each rule's rarest-looking word; an exact ASCII fast path of the search tokenizer for the full match; a per-torrent vocabulary for prefixes and fuzzy words; and word plans and a flag table in the core's tokenizer and signals. On this set the engine went from 30 ms per torrent at 10% to 40.8 µs on the runner (core 8.9, 1% 32.9, 25% 48.1 reported). The build VM runs about 1.4× slower.
  - **Scope:** the gate covers rule shapes the cheap check can reject. Shapes it can't decide (negations, NEAR, prefixes, fuzzy words, `title:`) get the full match on every torrent that has their words, and cost more (§20.8). All shapes are held (`owner-decisions.md` §2.21).
  - **Correctness:** a differential property test checks the compiled match against the previous matcher on random queries and torrents, and the cheap check against the full match. Its *no* answers rest on property tests that the scan's keys, pairs, starts and vocabulary cover the tokenizer's tokens exactly or as supersets. Injected bugs were caught.
- **The floor from config files only adds (§2.7).** `blocklist.files` add through the store. A floor-marked list's upstream removals stay blocked. Both kinds of drop wait in *pending floor removals*, reported once per start with a counter metric, and leave the floor only through `resolve_floor_removal` with the effect warning and the password.
- **Floor removals, as reviewed:** a confirmed removal settles the entries its warning counted (`floor_entries`), never more. An entry two config files list stays while either lists it. Accepting a held version of a floor-marked list is no longer weakening, since what it drops stays blocked in the list's pending removals (§20.7).
- **Subscriptions are off by default (§2.9).** The strictness assessment grades on the share of **public** IPv4, because FireHOL level 1's 14% of IPv4 is almost all reserved space. BT_BlockLists comes out severe.

**Classification rules and preview jobs (#52, reviewed after merge):**
- **Filtering ignores corrections, except to be stricter.** Corrections and classification rules change what's stored and searched; the engine judges detection's own classification, so a Not adult rule never takes a torrent out of the Adult-only core (CS-5a/5b). When an **Is adult** rule or correction makes a torrent adult that detection didn't, it's also judged as adult and the stricter verdict is kept. So does any stored torrent that **becomes** adult, whatever the cause. Anything stored as adult has therefore met the Adult-only checks, and a `type:adult` rule of yours acts on it. Strengthening only, so no password.
  - **At ingest:** prepare and the writer's re-judge (`Engine::judge_classified`); the writer re-applies the rules when the rule set changed since prepare.
  - **Stored torrents** go through `reclassify_row` whenever they're classified again: re-queued by a rule change, re-derived by a newer parser (`ENRICHMENT_VERSION`), or corrected by `POST /classify/correct`. It compares the result with the content type the torrent is stored with. A torrent becoming adult (stored as anything else, or never classified because it was stored before enrichment) is judged as adult, whether a rule, a correction or the parser made it adult. One already stored as adult isn't judged again: it was judged as adult when it became adult. The decision is applied as at ingest, in the same transaction as the generation check:
    - a torrent held back is deleted (and so leaves the index), quarantined with a sealed name or tombstoned, and its hashes are refused at intake;
    - one that's kept gets its hide, demote or flag mark;
    - each decision is a filter hit, and so is what a rule in shadow mode would have done. A mark the torrent already has is the same verdict again, so it isn't written twice.
  - **Without a filter** (tools and tests that enrich with detection alone), Is adult corrections and rules don't apply, so no path stores a torrent as adult unjudged.
  - **Adult holds become tombstones at the purge (owner's decision, 2026-10-22: "keep the hash, drop the name").** A correction belongs to the stored torrent (`class_corrections`, deleted with it), so once its quarantine ended, a refetch would come back as detection's not-adult and skip the Adult-only core.
    - **What qualifies:** a hold by the Adult-only core (CS-5a/5b) of a torrent your correction or an Is adult classification rule made adult. This applies when it's relabelled in storage and, for a rule, at ingest. A hold by any other rule would happen as not-adult too, so it purges normally, and so does a hold of a torrent detection itself calls adult (a refetch is detected adult again).
    - **At the 30-day purge** the sealed name is deleted as for any quarantine, and the hash and rule id stay as a tombstone. Intake keeps refusing the hash, so the torrent is never refetched or stored again. No migration: the hold is marked by a suffix on its stored rule id.
    - **If the hash already has a tombstone,** the adult hold replaces it, since filtering couldn't rebuild the adult mark, unless it's the floor's (CS-1a/1b, CS-8a). A floor tombstone is kept, so switching off CS-5a never releases what the floor holds.
    - **Releasing one** (from quarantine or as a tombstone), or reporting it as a false positive, is weakening: effect warning plus password. The warning says that it was held because a correction or an Is adult rule made it adult. A correction is deleted with the torrent, so if no Is adult rule matches it when it's next seen, it's judged as detection classifies it, and if that isn't adult, the Adult-only checks won't look at it.
    - **Finding one after the purge:** `GET /filters/tombstones?adult=true` lists adult-hold tombstones by hash and rule (no names), in pages, so one can be released deliberately.
    - Switching off CS-5a/5b releases its adult holds with the rest of what it holds.
- **The newest matching rule wins;** a torrent's own correction wins over any rule. Rules are indexed like your rules (§20.8), so a torrent meets only those its words could match, and share one prepared torrent with judging. At most **1,000** rules (422 past that).
- **A rule's query can't test `type:` or `adult:`**, because it decides them.
- **Rule changes and enrichment can't race.** Each change reloads the engine, then moves a **generation** in `settings`, and starts an enrichment pass. Every enrichment write checks the generation in its own transaction: background enrichment reads it before its rules and, if it moved, writes nothing and runs the same batch again; an ingest batch made under an older generation is stored but marked for enrichment, and starts another pass. Then the change marks what its query matches in the index, plus everything the index hasn't caught up with or leaves out until the filter judges it, in transactions of 10,000 rows (or ids), with the search outside the API's store lock. Past **1,000,000** to mark one by one, it marks every stored torrent (`docs/decisions/2026-12-22-X-sec-SD-02-sd-05.md`).
- **Preview jobs:** at most **4 running**, **64 kept** (the oldest finished go first), each kept **10 minutes**, swept on every start and read. A job that panics finishes with a 500 and frees its slot; a cancelled one reports `cancelled`.
- **Not yet in the budget bench:** class rules join the §20.8 budget bench after F1b (#66).

**B3 decisions (embedded UI serving, CSP):**
- **Embedding:** `crates/lodestar/build.rs` bundles `web/build/` (or `$LODESTAR_WEB_BUILD`) when the default-on `web` feature is set. Every text file is precompressed at build time with brotli (q11) and gzip (level 9), each kept only if smaller; fonts and raster images are stored once. With no build (or `--no-default-features`), a stub page says "UI not built: run `npm run build` in web/", so `cargo test` needs no Node. No embed crate: `include_bytes!` from `OUT_DIR`. New direct dependencies of `crates/lodestar`: `brotli` 9.0.0 (build and dev; the only crate new to the tree), and `flate2`, `sha2` and `base64` (build and dev), `tower` and `proptest` (dev), all already in `Cargo.lock`. The bundle adds about 285 KiB to the stripped binary (raw 184 KiB + br 40 KiB + gz 46 KiB).
- **Serving** is the router's fallback, so declared routes (`/api/**`, `/metrics`, `/healthz`, `/status`) always win. Unknown `/api/**` paths, including percent-encoded ones, get the API's `no_route` envelope. Other unknown GET paths get `index.html`, except under `/_app/`, `/fonts/`, `/brand/` and `/themes.json`, which 404 so a stale chunk fails loudly. Lookups go to a compile-time table, never the filesystem; dot segments, empty segments, backslashes and control characters, raw or percent-encoded, are 404s.
- **Caching classes:**

  | Paths | `Cache-Control` |
  |---|---|
  | `/_app/immutable/**` (content-hashed) | `public, max-age=31536000, immutable` |
  | HTML (`/`, the SPA fallback) and `/_app/version.json` (SvelteKit's update probe) | `no-cache` |
  | everything else: `/brand/**`, `/fonts/**`, `/themes.json` (stable names) | `public, max-age=3600` |

  Every file has a strong ETag (SHA-256 prefix, with `-br`/`-gzip` per encoding) and answers `If-None-Match` with 304. The encoding is the client's highest-q of brotli and gzip (brotli on a tie), with `Vary: Accept-Encoding`.
- **CSP on every HTML response**, computed at build time from the built page:
  `default-src 'self'; script-src 'self' 'sha256-…'; style-src 'self'; style-src-attr 'unsafe-hashes' 'sha256-…'; img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'`.
  - `script-src` hashes each inline script: the theme pre-paint script and SvelteKit's bootstrap, whose text changes every build.
  - `style-src` stays `'self'`: Tailwind and daisyUI are one stylesheet, the fonts are files, and Svelte sets dynamic styles through the CSSOM, which CSP doesn't govern. Static `style="…"` attributes are another matter: SvelteKit emits two (`<div style="display: contents">` in the page, and its visually hidden route announcer in a component template), so `style-src-attr` allows exactly the static values in the build, by hash. Interpolated values aren't hashed; they go through the CSSOM.
  - Browsers without CSP3 `style-src-attr` (Chrome < 75, Firefox < 108, Safari < 15.4) fall back to `style-src 'self'` and block the two attributes, which only affects the route announcer's hiding and the wrapper's `display: contents`.
  - `img-src data:` is for daisyUI's data-URI SVG icons. A page with an inline event handler fails the build instead of being allowed.
  - Also on HTML: `X-Content-Type-Options: nosniff` (on every file), `Referrer-Policy: no-referrer`, and a `Permissions-Policy` that denies accelerometer, camera, display capture, geolocation, gyroscope, magnetometer, microphone, MIDI, payment and USB.
- **The M1 status page moved from `/` to `/status`.** It stays open (it asks for a login itself, and `/api/status` needs a session) and keeps its own `'unsafe-inline'` policy, now with `object-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'`, plus `no-referrer`, the same `Permissions-Policy` and `no-cache`.

**Integrations crate decisions (download clients, notifications, secrets, SSRF guard):**
- **HTTP stack:** the workspace's: reqwest 0.13 with `rustls-no-provider` and the `ring` provider, the same build and trust store as the tracker scraper and the subscriptions fetcher. System proxies are off for integrations: a proxy resolves names itself, which would bypass the guard.
  - The raw client doesn't leave `GuardedClient`.
  - `crates/integrations/clippy.toml` forbids `RequestBuilder::send` and `Client::execute`, so every request in the crate passes the literal-IP check.
- **SSRF policy (§12):**
  - Link-local, metadata (`169.254.169.254`, `fd00:ec2::254`, `100.100.100.200`) and reserved addresses are never reachable.
  - Notification endpoints never reach loopback, even with the per-channel private-range opt-in. Download clients may reach loopback, because companions bind to localhost (§18.10).
  - Carrier-grade NAT (`100.64.0.0/10`, Tailscale) counts as private.
  - IPv4 embedded in IPv6 (mapped, compatible, NAT64, 6to4) is classified by its IPv4 address. Local-use NAT64 (`64:ff9b:1::/48`) counts only in the /96 layout; any other layout is reserved.
  - The IPv6 special-purpose blocks `2001:2::/48`, `2001:10::/28`, `3fff::/20` and `5f00::/16` are reserved.
  - A name with any disallowed answer is refused whole. Every new connection re-resolves and re-checks, which catches rebinding.
  - Only 307/308 redirects are followed, each hop checked; credentials headers are dropped across origins, and `https` → `http` is refused. Other 3xx responses would turn a POST into a GET and report a lost payload as delivered.
- **Secrets at rest (§18.10):**
  - The per-install key lives in `secrets.key` in the data directory, outside the database.
  - Each secret is sealed with XChaCha20-Poly1305 under a random nonce, with the record's name as associated data, so a sealed value can't be moved between records.
  - On Windows the key file's ACL is replaced through `icacls` (by its absolute path), because the workspace forbids `unsafe` Win32 calls. It's applied before the key is written and re-applied on every read.
  - **Rotation:** the key file holds several keys, each identified by an id, and every sealed value records its key's id. `rotate` adds a primary key, callers re-seal their records in their own transaction, and `retire_old_keys` drops the rest. The file always holds every key a stored record may use, so a crash mid-rotation loses nothing.
- **qBittorrent "Send selected files":** the torrent is added paused, unselected files get priority 0 once the client has the metadata, and then the torrent starts. If a magnet's metadata doesn't arrive within 30 s, the torrent stays paused and the UI says the selection is pending, so nothing unwanted downloads.
- **Webhook payload:** `lodestar.notification`, `schema_version` 1, with an `id` that stays the same across retries for deduplication. Private-source items are left out, and only their count is sent (§18.7).

**Download-client adapters: Transmission, Deluge, rTorrent, Aria2 (X-clients):**
- **All four:**
  - **Bulk send:** none of the four has a batch add that reports per torrent, so each adapter adds the torrents one at a time.
  - **Duplicates:** a single torrent that's already in the client is `Rejected` ("already in the client"). In a bulk send a duplicate counts as sent, because it's already where the user wants it; the send is refused only when every torrent was a duplicate.
  - **A bulk send that fails part-way** returns `ClientError::Partial { sent, cause }`, so the caller can still count the torrents that went in (`sends`, `docs/metrics.md` §6.7) and doesn't retry them. qBittorrent sends a bulk add as one request, so it never returns `Partial`.
  - **"Send selected files" works for a `.torrent` file in all four, but for a magnet only in Aria2.** Transmission, Deluge and rTorrent fetch a paused (or stopped) magnet's metadata only once it's started, so nothing could be selected before files start downloading. Checked live: every magnet selection was still pending after 30 s.
    - `Capabilities::magnet_file_selection` says whether a client can do it. Where it can't, `check_magnets` refuses a magnet with a selection as `Unsupported(MagnetFileSelection)` before any request, and the UI offers "send all files" or the `.torrent` instead.
    - A metadata-only start, without downloading payload, couldn't be verified here, because the session had no outbound peer network. It's left unsupported rather than guessed.
    - For a `.torrent`, the adapter still waits up to 30 s (polling every 500 ms) for the client to register it, as qBittorrent does.
  - **Hostile answers:** a file count above `MAX_FILES` (1,000,000) is a `Protocol` error before anything is sized from it. The check is in each adapter and in the shared `skipped_files`. JSON answers parse into typed structs; file lists are counted and never stored.
  - **`ClientConfig`'s `Debug`** shows only the URL's scheme, host and port, so a token in the configured URL's query is never printed. The adapters drop the query anyway.
  - **New auth failure:** Transmission answers an `rpc-whitelist` refusal and a brute-force ban with the same bare 403, so `AuthFailure::AddressRefused` says "check the client's IP allow-list, or whether it banned this address". rTorrent's web server uses it for 403 too.
- **rTorrent: XML-RPC at the web server's `/RPC2`, not ruTorrent's `httprpc` plugin.**
  - **Why:** every rTorrent install can expose `/RPC2`, and ruTorrent itself needs it (or SCGI). `httprpc` exists only where ruTorrent and PHP are installed, and its action set differs between ruTorrent versions. XML-RPC is typed and documented, with real fault answers.
  - **Parsing:** answers are parsed with `quick-xml` 0.42.0, used as a reader only (no default features, no serde, no encodings). The parser:
    - accepts only `i4`/`int`/`i8`, `string`, `boolean`, `double`, `nil`, `array` and `struct`;
    - limits nesting to 16 levels, and `read_limited` bounds the size;
    - refuses any `<!DOCTYPE`, and resolves only the five predefined entities and character references.

    Property tests check that arbitrary bytes never panic and that deeper nesting is refused.
  - **The save path and label go along as commands of the load** (`d.directory.set=…`, `d.custom1.set=…`). rTorrent keeps a magnet's load commands and applies them again when its metadata arrives; values set afterwards wouldn't survive that.
    - rTorrent parses these commands, and evaluates a leading `$` even inside quotes (checked on 0.9.8: `d.custom1.set="$cat=x,y"` stored `xy`). So values are quoted with `\` and `"` escaped, and a value starting with `$` is refused.
    - The label is percent-encoded, as ruTorrent stores it in `d.custom1`, so a label can't inject anything.
  - **Checking the add:** `load.*` answers 0 even when rTorrent drops the torrent (a corrupt file, or a magnet with no trackers while DHT is off). So the adapter asks `d.hash` before the load (to catch a duplicate) and polls it for up to 5 s after (to confirm the torrent appeared).
- **Transmission:**
  - **Labels:** sent in `torrent-add` from RPC 17 (4.0), and with `torrent-set` after the add on RPC 16 (3.00). Older daemons have no labels, so the torrent is added without one, as the brief specifies.
  - **Categories** are the labels already in use on the daemon's torrents, since Transmission keeps no label list of its own. Before RPC 16 they're `Unsupported`.
  - **The 409 body** repeats the session id, so it's never read into an error.
- **Deluge:**
  - **Labels need the Label plugin.** Without it, an add with a label is refused as `Unsupported` before anything is added.
  - The plugin only accepts lowercase labels, so the label is lowercased, and created with `label.add` before the add if it doesn't exist.
  - **File priorities:** a selection keeps each selected file's existing priority and sets the skipped files to 0.
  - **Errors:** only the exception text of a code 3/4 error is shown, without the traceback. A code 5 error ("couldn't read the request") is never shown, because its message quotes the request, password included.
- **Aria2:**
  - **Selection is passed at add time** (`select-file`, 1-based), and aria2 applies it itself, so it needs no paused flow.
    - **A `.torrent`'s indices are checked with `aria2.getFiles`:** it's added paused, then started. An index past the last file leaves it paused and the add is refused as `InvalidRequest`, as in qBittorrent.
    - **A magnet's indices can't be checked** before its metadata arrives; the outcome still says `Applied`.
  - **Duplicates** only fail when the download starts (`errorCode` 12), so a started add is followed by one `aria2.tellStatus`. A paused duplicate fails later, inside aria2.
  - **No categories.**

**X-utp implementation decisions (uTP, `lodestar-utp`, behind a flag):**
- **Our own crate, not a dependency.** The maintained candidates were measured against the §15 criteria (MIT/Apache, tokio-native, LEDBAT, bounded memory, no `unsafe` on our side, fuzzable parsing, active):
  - `librqbit-utp` 0.7 (Apache-2.0, tokio, active) has no LEDBAT: Cubic only, with LEDBAT a TODO. It also pulls in `libc`, `socket2`, `parking_lot` and `lazy_static`.
  - `utp-rs` 0.1.0-alpha.17 (MIT, tokio, LEDBAT) is an alpha with no release since March 2025, and uses unbounded channels per connection, so a peer can grow our memory.
  - `utp` and `tokio-utp` haven't had a release since 2017; `libutp` bindings need `unsafe` FFI.
  - `crates/utp` adds no new third-party crates: tokio and rand, plus socket2, which the DHT already uses.
- **Design:** a sans-IO connection state machine (packet codec, selective ACK, fast retransmit on three duplicate or selectively acknowledged packets, RFC 6298 timeouts with exponential backoff, LEDBAT with a 100 ms target and slow start, sequence-number wraparound), driven by a thin tokio layer: one mutex per connection, a timer task per connection, non-blocking sends.
  - The state machine is tested over a simulated network with a virtual clock: loss, duplication, reordering and starting sequence numbers near 65535. A fuzz target (`utp`) drives the parser and the state machine with hostile packets.
  - **Hostile-input limits:** buffered bytes per connection stay under 2 × the receive window plus the send buffer (64 KiB each by default), with at most 256 packets in flight and 256 held out of order. ACKs for packets we never sent are ignored. Packets for unknown connections are dropped silently, never answered, so the port can't be used as a reflector. Incoming connections are accepted only by a listener (the crawler has none).
  - **No connection lives forever:** at most 8 per IP address (closing ones included) and 4,096 in all. An accepted connection whose initiator never answers its SYN-ACK closes after 8 s, restarted by each repeated SYN, which covers the initiator's SYN backoff. An open connection with nothing in flight that hears nothing for 60 s closes as timed out.
  - Once the handshake completes, the retransmission timer drops the SYN's backoff (RFC 6298 §5.7), so data after a lossy handshake isn't retried on an 8 s timer.
  - The accepting side sends nothing but its SYN-ACK until the initiator answers, as in libutp. Otherwise data reordered ahead of the SYN-ACK would desynchronise the initiator's sequence numbers.
  - After both FINs, a connection lingers in TIME-WAIT (4 × RTO, at least 4 s, restarted by each packet) to re-acknowledge retransmissions. A dropped stream closes with a FIN in the background, capped at 5 s.
  - Packets carry at most 1,200 payload bytes, which fits the IPv6 minimum MTU through tunnels and VPNs without path-MTU discovery.
  - Measured: **77 MiB/s** on loopback (one connection, release build) and about **2.4 KB per idle connection endpoint**; at most 192 KiB per connection under load.
- **Shared port (§5):** `lodestar_utp::classify` splits datagrams on the DHT's port by their first byte. uTP has version nibble 1 and type 0–4; KRPC starts with `d` (0x64), which would read as type 6, version 4, so the two never collide. `UtpSocket::with_sink` sends through the DHT's sockets (`DualSink` picks the IPv4 or IPv6 one) and receives via `feed`.
- **In `peer-wire`:** the BEP 3/10/9 exchange and MSE run over any `AsyncRead + AsyncWrite` stream (`fetch_on_stream`). `FetchOptions` gains `transport` (TCP by default), `fallback_to_tcp` (on by default), `utp_fallback_after` (2 s) and `utp`.
  - With uTP first, a peer that doesn't open a uTP connection within 2 s is fetched over TCP inside the same deadline. A peer that answered over uTP isn't retried over TCP.
  - The deadline, the metadata size cap and every other limit are identical across transports. The TCP path is unchanged.
- **Metrics:** `lodestar_fetch_{attempts,success,connect_timeouts}_total{transport}`, `lodestar_utp_retransmits_total` and `lodestar_utp_connection_timeouts_total`. The labelled success counter replaces the unlabelled one. It counts every verified info dict, so it can run slightly ahead of the pool's `fetched`, which drops a result whose key left the pool mid-fetch. Counting in the pool instead would need `Fetched` to carry its transport.
- **Windows (§11):** all uTP connections share one UDP port, so they avoid TCP's ephemeral-port and TIME_WAIT exhaustion. The receive loop ignores per-datagram errors such as the `ConnectionReset` Windows reports for an ICMP "port unreachable". `UtpSocket::bind` on an IPv6 address is dual-stack on every OS: it clears `IPV6_V6ONLY` explicitly, because Windows sets it by default and Linux and macOS don't. (The DHT does the opposite, binding IPv6-only so its two sockets share a port; a shared-port uTP socket uses the DHT's sockets through `DualSink`.)

**W4 implementation decisions (i18n):**
- **Messages are merged, not committed.** `web/scripts/messages.ts` merges `features/<feature>/messages/{en,zh}.json` and the shared `i18n/messages/` into `web/messages/{en,zh}.json` (generated, gitignored), which Paraglide compiles into `src/lib/paraglide/` (also gitignored). Feature keys start with `<feature>_`; shared keys are the `docs/ui-glossary.md` key column as is (`torrent`, `seeders`, `video`, …) plus `common_*`.
- **Strategy is `globalVariable` + base locale.** No URL or cookie strategy: the locale is a client setting, resolved as settings, then `navigator.languages`, then en (`web/src/lib/i18n/locale.svelte.ts`). The runtime adds about 1.3 KB gzipped to search-route JS; messages are tree-shaken per call site.
- **Paraglide's JSON plugin is the pinned devDependency `@inlang/plugin-message-format` 4.5.5**, loaded from `node_modules` by `project.inlang/settings.json` instead of from jsDelivr, so compiles are offline and reproducible.
- **The browser only auto-selects a locale whose catalogue covers at least 95% of en** (computed by the merge script into the generated `coverage.generated.ts`), so a zh-CN browser gets English text with `lang="en"` until zh is translated (WCAG 3.1.1). An explicit language setting always applies.
- **Missing zh is a warning, not an error**; a zh key with no en key, a duplicate key or an invalid or mismatched placeholder fails the build. Messages use plain `{name}` placeholders, no ICU plural/select.

**M5 decisions (index rebuild):**
- **The directory name is the proof of completeness.** Under `data/index`, `v{schema}-t{tokenizer}` is complete, `….building` is in progress and `….trash` is being deleted. A build becomes complete only by an atomic rename, after its final commit and a `COMPLETE` marker. A crash between the marker and the rename just needs the rename at the next start. Directories from before this change already have the complete form, so upgrading doesn't rebuild.
- **`Serving::open_or_rebuild(root, store_path, config)`** is the binary's entry point (wired in by B5a). It holds an exclusive lock on `root/.lock`. A second instance fails with `Error::Locked`; a filesystem that can't lock (some SMB or NAS shares) fails with `Error::LockFailed`, which says so. It serves through a `Mutex<Arc<SearchIndex>>` held only to clone or replace the `Arc` (an `RwLock` before the B5a swap fix): readers take the index once per query, which moves them to the new one between queries.
  - When this build's index exists, it opens that index and starts the live indexer, as before.
  - Otherwise, the newest complete older index keeps serving. Meanwhile, `Rebuild` follows the store into `….building` with the ordinary `Indexer::catch_up`, covering both indexes, per-index watermarks and `reindex_log`. It commits every 50k torrents, so an interrupted or stopped build resumes from its own watermarks. It builds up to a snapshot taken at the start (the highest torrent id and the `reindex_log` head) rather than chasing new torrents; those are added at the swap.
  - Then it commits, waits for merges, writes the marker and renames. **The swap order keeps every visible torrent visible:** the old live indexer stops (committing), the new index catches up once more and commits, a live indexer starts on it, and only then do readers move. Each index follows `reindex_log` from its own sequence, so entries logged at any point are applied before the swap or after it.
  - With nothing older to serve (a new install, or only indexes without the fields every search needs), any partial build is promoted and fills live, which is the old behaviour.
- **An older index serves by field name, and a field it lacks is absent.** Its stored schema is used and each field of this build is resolved by name and value type. A field it doesn't have (one a later schema added, B6 and M7 included) or has with another value type resolves to an absent marker. Clauses on it match nothing, a sort on it falls back to relevance, and facets (B6) must skip it. `SearchIndex::missing_fields()` and `RebuildProgress::unavailable` list them so the API can say "index rebuilding; … not yet available".
  - Only `id`, `name`, `text` and `discovered` (and the file index's `torrent` and `index`) are required; every schema since v1 has them. An index without one is a schema mismatch and isn't served.
  - An identical schema (a tokenizer bump) keeps following the store until the swap. A different one serves read-only, and torrents stored meanwhile appear at the swap.
  - An older index that fails to open is retried with backoff, then fails the start. It's never discarded over an error that may be transient (an antivirus scan, a share hiccup).
- **Known limitation, tokenizer bumps:** the binary has only the current tokenizer, so an older index is queried with it until the swap. A word whose tokens changed may not match there meanwhile. Keeping old tokenizers around isn't worth it for a rebuild window of an hour or so at 10M.
- **Old directories are renamed to trash and then deleted after the swap, with backoff retries** (Windows can't delete mapped files, §11). Whatever is left is retried at the next start. A newer version's directory is never deleted, so a downgrade and upgrade don't rebuild twice.
- **`RebuildProgress { phase, done, total, replayed, errors, started_at, from, to, unavailable, error }`** comes from `Serving::progress()` for the "Index rebuilding" banner (§10.4) and Insights.
  - `done` counts torrents added; replayed `reindex_log` entries and failed steps are counted apart. Rebuild errors stay out of the live indexer's `IndexStats`.
  - The phases are `Building`, `Finishing`, `Swapping` and `Failed`. A failure is logged, the old index keeps serving and following the store, and the next start resumes the build.
  - The live counters (`IndexStats`) are kept across the swap.
- **Memory:** while a rebuild runs, two writers are active (live and build), each with the configured heap.
- **Tests** use a version override in `ServingConfig`, and a hold point before finishing instead of timing, so they don't bump `SCHEMA_VERSION` or depend on speed.

**B2 decisions (runtime settings registry, `/settings`):**
- **Sections:** `general` (`log_level` live; `data_dir` always read-only), `network` (`http_bind`, `secure_cookies`, `dht_port`, `dht_enabled`), `crawler` (`intensity` live; `encryption`, `max_sockets`, `timeout_secs`, `max_metadata_mib`), `transport` (`utp` off, `fallback_to_tcp` on: saved only, left out of the screens, and read by nothing; `[dht] utp` decides whether fetches use uTP, on by default since CR-COMB), `storage` (`mmap_mib`, `archive_raw`) and `search` (`enabled`, `heap_mib`). Everything not marked live is restart-only. Each section is one module in `crates/lodestar/src/settings/` and one registration line; its README gives the pattern for later sections.
- **Layers:** default < `config.toml` < saved in the app < `LODESTAR_*`. Saved values are JSON text under `settings.<section>.<field>` in the existing `settings` table, with no migration. `Config` gained `layers` (the file as written and the variables that were set, `config::ENV_VARS`), so each value reports its `source`. A field the environment sets is read-only: `PATCH` answers `409 set_by_environment` naming the variable, and a saved value never wins over it. Saved values are applied to the `Config` the services start with. One that's no longer valid is skipped with a warning.
- **Retired saved values:** a saved row for a field that is now read-only (`secure_cookies` from the first build of this slice) is deleted at start, with one INFO line naming the field.
- **Saved values only, as written:** `Registry::effective_config` applies only the fields saved in the app. A file or environment value reaches the services exactly as written; two DHT sockets on different ports keep their ports unless a port was saved. A saved value that shadows a different `config.toml` value is logged once at start (`section.field` only, never the value), with how to reset it.
- **`null` resets a field** (runner review): its saved value is removed in the patch's transaction, and the file value or default applies and is published again. This is the recovery path for any saved value that turns out wrong. No field is nullable, so `crawler.max_sockets` uses 0 for "follow the intensity".
- **`network.secure_cookies` is read-only** (`config.toml` or `LODESTAR_SECURE_COOKIES`, new). Saved over plain HTTP, a `Secure` cookie is dropped by the browser, and nobody could log in to undo it. Read-only fields carry `readOnly: true` in the schema. `http_bind` refuses port 0.
- **`lodestar healthcheck`** probes the effective bind: the environment's, else the saved one (the store opened read-only), else the file's.
- **`PATCH /settings/{section}`** takes a partial object. It checks every field (type, enum, socket address, bounds, log-filter syntax), then saves all of them in one transaction, then publishes on the section's `watch` channel, all under one lock. Unknown section 404 `unknown_section`; unknown field 400 `unknown_field`; read-only 409 `read_only`; a bad value 422 `invalid_setting`, with `field` on all but the first. The response, like `GET`, lists in `restart_required` the fields whose saved value differs from the running one.
- **The section schemas are served at runtime** (`GET /settings`: each section's JSON Schema, inline, with `minimum`/`maximum` from the bounds, plus label and help message keys). They're not in `/openapi.json`, because sections are registered by the binary and the API crate can't depend on it. The envelope types (`SettingsIndex`, `SectionValues`, `SettingValue`, `SettingsPatch`) are typed DTOs there. The API reaches the registry through `lodestar_api::settings::SettingsApi`.
- **Live changes:** the log filter is installed through a `tracing_subscriber::reload` layer, and the saved value is applied at start. A new intensity goes to the running DHT node through `NodeHandle::set_intensity` (new: it resets the query, reply and scrape rates and the outstanding cap). The fetch pool's socket count, which follows the intensity when `max_sockets` is 0 (or unset in `config.toml`, where 0 now means the same), is fixed at start, so it follows at the next restart.
- **Out of reach:** no section exposes filter, floor, pack or subscription state (§20.7, owner's decisions §2.7–2.9), secrets or anything that moves files. The registry reads and writes only keys under `settings.`, and a test holds that.
- **Connections:** the registry saves through its own connection, opened before the other services so the saved store options apply to them. That connection itself uses the file's store options.

**B5a decisions (searcher leases, cursors, cancellation, counts):**
- **Wiring:** `lodestar serve` opens `Serving::open_or_rebuild(data/index, store, …)`. The API, the filters API and the status page hold a `SearchHandle`, which takes the serving index once per request and owns the leases. `Config::index_path` became `index_root`. Rebuild progress isn't on the status surface yet (a TODO for B14 in `http.rs`).
  - **A failed swap keeps the old index following the store.** The old live indexer stops before the swap, and a failed start of the new one used up the store connection. The rebuild thread now gets the store path and `StoreConfig`, opens a new connection and restarts the old indexer.
- **A lease** pins one Tantivy `Searcher` with its index (an `Arc`), the compiled query, the effective sort, the stem-tier decision and the count. Nothing is kept per hit.
  - **Memory:** about 1–2 KB per lease (the query tree and its cache key, which grow with the query; an estimate, not a measurement). `file:(…)` id sets are shared with the file-set cache. Leases taken between the same two commits share one searcher. Each searcher pinned past a commit adds its segment readers' bookkeeping, tens of KB at a few dozen segments; the files are mapped, not copied. At live indexing's commit every 2 s, the 10-minute expiry holds at most about 300 such searchers, so a full table stays in the low tens of MB.
  - **Disk:** a lease keeps the segments of its snapshot. Segments merged away meanwhile stay on disk until the lease goes.
  - **Limits:** a lease expires 10 minutes after its last use and 1 hour after it was taken. At most 1,024 are kept in all and 64 per session; past either cap, the least recently used goes. A sweeper thread drops expired leases every quarter of the expiry (at most every 30 s), so an idle lease doesn't pin its searcher and merged-away segment files until the next search. Evicted and expired leases are dropped after the registry's lock is released, so unmapping a retired index never stalls other searches.
  - **Ids:** 128 bits from SipHash with a key from the OS's randomness, over a counter (`std`'s `RandomState`, no new dependency). Nothing relies on ids being unguessable: cursors are authenticated.
  - A cursor names the session's own lease. Another session's lease, or an expired or unknown one, is a `410 cursor_expired`.
  - **A swap never invalidates a lease.** Every clone of a `SearchIndex` holds a liveness token. After a swap, the old directory is deleted only once no lease or query in flight holds the old index, or at most an hour plus a minute after the swap; expired leases are swept while it waits.
- **Cursor format:** lowercase hex of `epoch (4) ‖ payload (≤ 61) ‖ HMAC-SHA-256 truncated to 16`, so at most 162 characters.
  - The payload holds a version, the lease id, an 8-byte query fingerprint, the sort, the hits served so far (the next page's `offset`) and the position.
  - The fingerprint is SHA-256 of the AST as run (with the hidden-torrent clause or without it) and the sort. A cursor sent with another `q`, `sort` or `hidden` is a `400 bad_cursor`.
  - The key and the epoch are random per process. Leases live in memory, so a cursor from before a restart reads as `410 cursor_expired`, not as forged; any other bad byte is a `400 bad_cursor`.
  - `cursor` with `offset` is a `400 cursor_and_offset`. `offset + limit` stays capped at 10,000; cursors page past it.
- **Positions are exact within the snapshot:** the last hit's sort key plus its doc address as the tie-break.
  - **Relevance with re-ranking (§8):** windows of 200 phase-1 candidates, each the best 200 by phase-1 score after the previous window's last candidate, re-ranked inside the window. Offset pages use the same windows, from one phase-1 pass over `ceil((offset + limit) / 200)` windows. Before B5a, an offset past 200 re-ranked the whole top `offset + limit`, so pages could shift between requests; now order is exact within a window and fixed at window boundaries.
  - Field sorts keep `sorted.rs`'s order: documents with a value first, then the value, then the address. Offset pages still use its per-segment cache. Cursor pages scan with an "after" bound, so each costs about one uncached browse.
- **Cancellation:** a `CancelToken` is checked before each segment and every 4,096 documents in every scan: phase-1 top-k, the field-sort scans and the counts. `sorted.rs` now walks blocks with `fill_buffer` in place of `for_each_no_score` so it can stop between blocks. `/search` runs in `spawn_blocking` behind a guard that cancels the token when axum drops the handler (the client went away). A token with a budget stops as `OutOfTime`.
- **Counts (`count.rs`) are apart from ranking**, so they cost a bounded amount whatever ranking does:
  - A segment of more than 65,536 documents is sampled: one slice in each of 256 equal strata of its doc-id space, a sixteenth of the stratum long, at a fixed pseudo-random point in it (fixed points aliased with periodic patterns in the bench corpus). Spreading the slices over the doc-id space (discovery order) keeps time-correlated queries honest. Smaller segments are counted whole.
  - If nothing was sampled, the sum is exact. If the estimate is at most 200,000, the count is redone exactly. Otherwise `total_approx: true`.
  - So a count above 100,000 is approximate only when it was actually estimated; an index of small segments reports it exactly.
  - **Tolerance:** the relative error's standard deviation is about `1/sqrt(matches/16)` for spread-out matches, 0.9% at 200k. A narrow doc-id range is off by up to one stratum per edge, because the edge's stratum scales its slice by 16 whether the slice falls inside the range or not: about 3,900 documents per edge on a 1M-document segment, and about 6,500 for both edges in a simulated worst case. That's small against the 200,000 matches below which nothing is estimated. `search-bench` checks the sampled estimate against the exact count on every query of at least 20,000 matches and gates each at four standard deviations (3.6% at 200k). On the 200k corpus the worst was 5.2%, 60% of its query's bound (a few tens of thousands of matches).
  - `exact` (`?exact=1`, or `"exact": true` in the POST body) counts every match under the request's token and a 5 s budget. The result is kept on the lease; out of time, the estimate stands.
- **Hit fields from the stored enrichment** (one `Store::enrichment` lookup per hit, beside the row): `title`, `resolved_via`, `content_type`, `adult_kind`, `junk_score`, `junk_reasons` and `composition`, nullable or empty when unclassified or unreadable.
  - `composition` groups the ten categories into the §10.18 colour groups in the bar's fixed order, with `Composition::pct_bytes`'s rounding, and leaves out groups with no files.
  - The detail view (`torrents::detail_of`, `dto/torrents.rs`) doesn't serve them yet.
  - **`hidden_junk` isn't served:** nothing hides junk by default yet, so there's no count to report. It arrives with the slice that adds the default junk threshold of §10.4's "N hidden · Show".
- **Error codes:** `410 cursor_expired` ("These results changed or expired; reload the search."), `400 bad_cursor`, `400 cursor_and_offset`, and `503 search_cancelled` (seen only by a client that's gone).

**B5a swap fix (Windows):**
- **Renames of index directories retry with backoff, about 10 s in all, before they count as failures.** Windows refuses to rename a directory while any file in it is open, and an antivirus or search indexer opens freshly written segments for a moment. Before this, one such moment failed the whole rebuild at the finishing rename.
  - A failed rebuild stays in `Failed` with the old index serving, so `rebuilding()` never cleared. That's the likely cause of B5b's swap test hanging on Windows CI (inferred from the code and the symptom, not reproduced on Windows).
- **`RebuildProgress` gains `error`**, the failure's message, so the banner, Insights and tests can say why.
- **The serving pointer is a `Mutex<Arc<SearchIndex>>`, held only to clone or replace the `Arc`,** in place of an `RwLock`. A swap then waits behind at most one clone, whatever the platform's reader/writer policy (Windows SRW locks promise none).

**Settings screen plan (2026-10-22, §10.10):** the owner asked for a very robust and user-friendly settings screen. §10.10 previously gave only the section list, the manuscript layout and per-section Save. It is now a full specification. Changes to the approved plan:
- **Narrow screens use list → detail instead of a select.** With 21 screens (20 in the navigation, plus the Overview) and status badges, a select can't show which screen needs attention.
- **Two save models.** Preferences apply instantly with Undo, as §10.18 already did for themes. Server settings are staged and saved atomically per screen, even across API sections, through a new multi-section `PATCH /settings`. This sharpens "per-section Save" rather than replacing it.
- **New screens:**
  - **Overview** (`/settings`), with Needs attention and Changed from default;
  - **Keyboard**, split out of Appearance because remapping (S-keys) is a screen of its own;
  - **Language & region** (language, time zone).

  Screens for features that haven't shipped are hidden.
- **Robustness additions:**
  - per-section revisions with a three-way merge on conflict;
  - drafts kept in `sessionStorage`;
  - a leave guard;
  - Undo after save;
  - Reset to default per field;
  - a restart banner with Restart now where the server can restart itself;
  - a keep-or-revert timer for the HTTP address;
  - `lodestar settings get|set|reset` for recovery without the UI;
  - TOML export and import with a diff.
- **No settings history**, matching the no-audit-log rule for filtering (§1.8.8). Recovery comes from Undo, Reset and export.
- **Risk grading (§10.10.7).** Destructive actions get an exact-count confirmation and no typed confirmation. Security changes reuse B12's password confirmation. Weakening filter changes keep §20.11 unchanged.
- **Delegation.** The form engine (draft store, validation mapping, atomic save, conflicts, leave guard) is an **Opus** slice, `M-settings-form`: every screen and the wizard depend on it, and its failure modes lose user data. The Security screen is Opus as well (`M-security-settings`). Screens and the shell stay with Sonnet helpers, per policy. The API additions are B2b (schema hints, revisions, batch patch, preview, test, preferences, SSE, export/import) and B2c (`/system`, restart, the address timer).

**Logging plan (owner, 2026-10-22, §12.1, §10.10.12):** the owner asked for robust logging options that **don't capture torrent specifics by default**, a way to **see the live, ongoing log**, and a **link to the full log**. Until now, logs went only to stderr, and nothing stopped a line from carrying a hash, a name or a peer address.
- **Torrent details are a separate setting from verbosity:** Off (default) / Hashes / Full. Hashes and Full are time-limited (default 1 hour). With details Off, lines use per-run keyed references (`ref:…`) that can't be reversed.
  - **Refined the same day (owner: "Allow user control over what is actually logged"):** both settings became presets over finer controls.
    - Every first-party line is a **catalogued event** (`log_event!`), and each event can be turned on or off, with its rate shown. A few required events carry no torrent data and can't be turned off.
    - Off/Hashes/Full became **per-kind data switches**: hashes, names, paths, URLs, queries, client addresses, peer addresses, sizes. The presets are Private (default), Hashes, Full and Custom.
    - Each output has its own level and data kinds.
    - A preview shows example lines and the estimated volume before you save.
    - Plain `tracing` macros are refused in first-party crates, so the catalogue covers every line, and `GET /logs/catalog` serves it.
    - Secrets and sealed item names stay unloggable. Peer activity and filter change details became opt-ins (next bullet).
- **Never logged, at any setting:** secrets, and the names of quarantined or dropped items.
- **Logged only by opt-in (owner's decision §2.11, the same day):** **Peer activity** (a peer address with a torrent) and **Filter change details** (which rule, term or exception changed).
  - Both are off by default in every preset.
  - Turning one on needs a plain-language warning and is time-limited (1 hour or 24 hours).
  - They're written only to the file and the live log, never to the console, journal or Event Log, and never included in diagnostics.
  - Outside these opt-ins, "No profiles of people" (§18.7) and the no-audit-log decisions (§1.8.8–9) hold in the log too.
- **Enforced at the source.** Typed wrappers handle every sensitive field, a CI check catches bypasses, and a canary test asserts that no fixture identifier reaches any output under the Private preset.
- **Outputs:**
  - the console stays without details unless you choose otherwise, because Lodestar can't delete what `docker logs` keeps;
  - a rotating, gzip-compressed JSON-lines file with a total cap;
  - a ring buffer for the live view;
  - the Windows Event Log for service errors.
- **UI:** Settings → Logging (System group), plus a full-width live log at `/logs`. It streams from its own admin-only `GET /logs/stream` with per-client filters, not from the `/events` hub (review of PR #86). It's linked from the overflow menu, the Overview, About and error toasts. Log files can be downloaded with sensitive fields removed. `general.log_level` moves into the new `logging` section.
- **Slices:** the logging core is **Opus** in two PRs, because it's privacy-critical and concurrent:
  - `B-log1`: wrappers and sweep, file sink, `logging` section, canary;
  - `B-log2`: ring buffer, SSE, history and file API.

  The screens are a Sonnet slice, `S-logs`.

**About screen (owner, 2026-10-22, §10.10.13):** the owner asked for an About screen with version information and links to GitHub. The earlier one-row entry is now a full specification:
- **Version and build:** version, channel and release date; commit, build date, target, Rust and UI build id; Copy version info.
- **Stale-tab check:** a mismatch between the UI and the server build is caught on every page load, not only on About.
- **Embedded release notes** for the running version.
- **Data formats and this installation:** schema and index versions, deployment, data sizes.
- **Updates:** **Check now** (the update engine's signed check; there's no separate GitHub API check), update steps for each deployment, and a link to Settings → Updates. Auto-update came the same day (§12.2).
- **Help and community links:** built from `Cargo.toml`'s `repository`. Report a problem shows what it will prefill before anything leaves.
- **"No telemetry, ever"**, with a list of everything Lodestar connects to.
- **Diagnostics.**
- **Licences and credits:** generated at build from `cargo metadata` and `package-lock.json`, with a CI licence allowlist.
- **About needs sign-in**, so the version isn't disclosed to anyone else.
- **Licence:** the owner chose **AGPL-3.0-or-later** (owner's decision §2.12), applied in this PR, with the brand assets kept outside it. The licence allowlist in CI follows from it.
- **Slices:** the screen is a Sonnet slice, `S-about`. B2c owns `/system` (the build metadata) and the licence generation. The update check belongs to the update engine (`B-update`).

**Auto-update (owner, 2026-10-22, §12.2, §10.10.14):** the owner asked for "easy auto update capability", optional at various release levels. This replaces "Lodestar never updates itself" and the optional update check (owner's decision §2.13).
- **Off until chosen**, because checking contacts GitHub (offline by default, §1.2.3). The choices are **Check and notify** and **Install automatically**.
- **Levels:** Fixes only (the recommended choice), Fixes and features, All releases.
  - **Always install security fixes** is on by default under Install automatically. Under Check and notify it's off by default. It never applies to Container image updates.
  - Releases that need manual steps never auto-install.
  - Levels come from the signed manifest, not from version numbers.
- **Channels:** Stable, Beta, Nightly.
- **Safety:**
  - a 3-day wait after release, except for security fixes;
  - an install window;
  - Ed25519 signatures on the manifest, SHA-256 pins for artifacts, Authenticode on Windows when the artifact carries a signature (owner-decisions §2.23);
  - downgrade and replay refused;
  - pre-flight checks;
  - a self-test within 5 minutes, with automatic rollback (snapshot and previous binary);
  - withdrawn releases never installed.
- **Per deployment:**
  - **Docker, Unraid and Linux** get a verified binary overlay in the data directory, run as a child of the installed binary, which supervises probation and rollback. A newer image wins.
  - **"Container image updates"** defers to Unraid's or Watchtower's image updates.
  - **The Windows MSI** goes through a detached helper. Portable Windows uses rename-and-replace.
  - **Workers** update after the coordinator.
- **Slices:**
  - the update engine (`B-update`, Opus, `/security-review`);
  - the Windows paths and the signed manifest in `release.yml` (with M6);
  - the screen (`S-updates`, Sonnet).
- **Keys:** the owner created a release key and an offline recovery key (2026-10-22). Their public halves are in `packaging/keys/`, and the recovery key authorises key changes.

**X-email decisions (email channel, guarded TCP):**
- **SMTP goes through the SSRF guard.** `net::connect_tcp` resolves a host once through the same `Resolve`, refuses the name if any answer is disallowed, and connects only to a checked address; literal hosts are normalised the way `Url` normalises an `http` host (`0x7f.1`, `2130706433`, bare IPv6) and checked without DNS. Plain and STARTTLS sessions run over its stream (`AsyncSmtpConnection::connect_with_transport`). An implicit-TLS session gives lettre the checked socket addresses (`net::resolve_tcp`) instead, because lettre starts TLS before the greeting only on a stream it connected itself; it connects to exactly those addresses and resolves nothing (accepted in the X-email review). Both steps are bounded by the 10 s connect timeout.
- **`lettre` 0.11.26** (`default-features = false`; `builder`, `smtp-transport`, `tokio1`, `tokio1-rustls`, `ring`, `rustls-platform-verifier`). Certificates are checked by the platform verifier reqwest already uses; no aws-lc, OpenSSL or native-tls.
- **Email rules:** STARTTLS is required, never opportunistic; certificates verify against the configured host name; credentials go only over TLS, or in plaintext to a plainly local host (`net::is_local_host`, moved from ntfy) with `allow_private`, and only when the connected address is itself private (a local-looking name can resolve to a public address). A Subject never carries `=?` from a name, so it can't hold an encoded-word a mail reader would decode past the control stripping. Messages are `multipart/alternative` (plain text plus simple HTML: no images, remote resources or scripts), both parts base64, capped at 256 KiB. The `Message-ID` is derived from `Notification::id()`. 4xx replies, connection failures (a connection dropped mid-session included) and timeouts are retryable; 5xx, a refused login (535) and an unverifiable certificate are final. `DeliveryError::SmtpRejected { code }` carries the reply code.
- **Shared text helpers** (`clean_line`, `clean_text`, `compose`, the truncation helpers, `format_bytes`, `web_link`) live in `notify/text.rs`; RSS's duplicate `web_link` is gone.

**B14 decisions (`/stats`, `/crawler`, `/sources`, the network check):**
- **One pause, kept by the registry.** `crawler.paused` is a new live field of B2's crawler section (never in `config.toml` or the environment). `POST /crawler/pause` and `/resume` save it through `SettingsApi::patch` exactly as `PATCH /settings/crawler` would, then call `Control::sync`, which applies the section *as it is when its lock is taken* (not the request's own value): concurrent toggles can't leave the process paused while the registry says running. `settings::crawler::follow_control` syncs the same way on every change, so a change made either way is applied and recorded once (a repeat is ignored). If the event write fails, the change still applies and the error is logged. It survives a restart: the services start the fetch pool (`PoolConfig::paused`) and the DHT node (`dht::node::Config::paused`) already paused. Pause needs no password (an operational control, §12); it's same-origin JSON like every write.
- **What pause stops.** The DHT node sends no BEP 51 samples, starts no `get_peers` lookups or BEP 33 scrapes (queued lookups wait; queued and new scrapes answer "no estimate") and reports no harvests, but keeps its routing table up and answers every query (a good citizen; §5/§6 say nothing against it). The fetch pool starts no fetches and asks for no peers; a key due a lookup waits without using an attempt, so a long pause loses nothing. Fetches and lookups already out finish or time out; the writer, enrichment and indexer go on. Other sources keep emitting into the (held) queue; importers have their own job pause.
- **Intensity has one store.** `PATCH /crawler {intensity}` is `PATCH /settings/crawler {intensity}` (refused the same way when `LODESTAR_INTENSITY` sets it); the node follows it through `follow_intensity` as before.
- **Events.** `events.kind` gains `PAUSE` (3), `RESUME` (4) and `INTENSITY` (5, detail = the new intensity), written through the control connection, for Insights' gap annotations. `GET /crawler`'s `since` is the last pause event when paused across a restart, else the start or the last resume.
- **`/stats`** (`docs/metrics.md` §7.6) reads the counters `/metrics` and the status page read; rates come from one sampler (every 10 s, rates over 5 min, null for the first minute and while paused: a gap, not a zero; after a resume the window starts at the resume, so the paused stretch doesn't drag the rates down). `index_lag_s` is 0 when the index watermark reaches the store's highest torrent id (`Store::max_id`, one index probe per request); while it's behind, the seconds since the index last committed, so a stalled index shows a growing lag; null when it's behind and hasn't committed since the start. The SSE `crawler` event (B4) carries `paused`. `disk_free_bytes` is always null: std has no free-space call, and `fs4` (already in the tree through tantivy) would be a new direct dependency, which needs the owner's approval. `data_bytes` walks the data directory, at most every 30 s.
- **Reachability is decided from the DHT's own traffic** (§18.7): a query from an IP the node hasn't sent anything to lately can only arrive through a port open to unsolicited packets. IPs we sent to (queries *and* replies and errors, since each opens or keeps open a NAT mapping) are kept in a two-generation Bloom filter (~1.4 MB) that every packet *renews* (`SeenFilter::remember` in `Actor::send` writes into the current generation), so an IP we keep talking to is never forgotten; one we haven't sent to for a generation (≥ 3 min at Aggressive even if every packet went to a new IP, about the longest a home router keeps a UDP mapping) is. The node also keeps when each of the 64 most recent networks (/24 or /64) last sent such a query. `reachable` is null until 120 s after bootstrap (or a restart of the check), then true once unsolicited queries arrived from **at least 3 distinct networks** in the last 10 min, else false (`few_unsolicited_sources` for 1–2): a single stray query, such as a NATed neighbour whose mapping outlived the filter, isn't enough. A false positive in the filter only hides a query, so the check errs toward "not reachable". `POST /network/check` restarts the window, at most every 30 s (`429 rate_limited`); it keeps the sampled counters the `/stats` rates read. A DHT whose stored state kept it from starting reads `dht_off`. The external address is the BEP 42 vote the node already kept, now with the port, and **one vote per reporting network** (/24 or /48, so a handful of hosts in one range can't set it; X-sec-S1-01-02), IPv4 and IPv6 tallied apart, each counting only reporters of its own family (the IPv4 consensus is reported when both have one): the majority of the last 32 voting networks, reported once ≥ 5 agree and they're more than half. UPnP / NAT-PMP isn't in the binary: `mapping` is `unavailable`.
- **Sources: stored states are enforced at start.** A source whose stored state isn't `enabled` (disabled, paused, purged) isn't run, and a disabled peer finder isn't asked for peers; `/healthz` counts the crawler alone, and only while it should run (`docs/decisions/2026-12-27-X-healthz-sources.md`). A plugin seen for the first time is registered as its manifest's `enabled_by_default` says (only the DHT is on out of the box, §18.1), so a new consent-class plugin never runs before the user enables it. `PATCH /sources/{id}` sets `enabled` (taking effect at the next start, shown as `restart_required`) and `priority` (live: the pool's DRR weight, saved as `sources.priority.<plugin>` in `settings`, over `config.toml`'s). Enabling a `restricted` or `overlay` source needs `"consent"` naming that class, else `409 consent_required`; `none`, `external` and `account` are a toggle (account sources ask for credentials in their own settings). Agents, egress, purge and the schedule editor are the v0.6 sources epic: listed as `not_yet_editable` and refused with `409 not_editable`.
- **DHT and pipeline hooks:** `NodeHandle::set_paused` and `NodeHandle::snapshot`, `Snapshot::{paused, external}`, `Stats::queries_in_unsolicited`, `dht::node::Config::paused`, `SeenFilter::contains`; `PoolHandle::set_paused` and `PoolConfig::paused`; `DhtSource::set_paused`; `SourceStatus` gains `enabled`, `manifest`, `priority` and `last_error`.
- **The first-run log** names a reachable address: the bind address when it's specific, else `http://<this host's address>:<port>/`.

**B4 decisions (SSE `/events`, the commit hook):**
- **The commit hook is a callback, not a channel:** `crates/search` has no tokio. `CommitHook` lives in `Serving`'s shared state beside `IndexStats`, and every live indexer it starts (at open, at a swap, after a failed swap) reports to it, so a sink set once survives a swap. After each commit that added new torrents, the indexer calls the sink with `Committed { docs_added, max_torrent_id, at }`. Re-indexed torrents (`reindex_log`) aren't counted, and a commit of only those reports nothing. A rebuild's own commits never report.
  - **The swap reports what it made visible.** Torrents stored between the old indexer's last commit and the new one's start are committed by the swap's own catch-up, which no live indexer sees. The swap counts the stored ids above the old index's watermark and reports them once, after readers move. With a read-only older index serving (a schema change), that's every torrent stored during the rebuild.
  - **The sink must not block.** The hub's adds to two atomics and wakes a task (`Notify`), so a slow, full or absent client never delays a commit. Commits close together coalesce into one `torrents` event; counts are never lost.
  - **`max_id` is never stale.** The sink raises the watermark before it adds the count (Release; the hub reads the count with Acquire, then the watermark), and the hub publishes when either total moved. A watermark that moved alone goes out as `{added: 0, max_id}`.
- **One hub per process (`crates/api/src/events.rs`).** `lodestar serve` builds it in `services.rs` and hands it to the router as an `Extension`, so `ApiState` keeps its fields. Without one (tests, tools), `/events` is a `503 events_unavailable`.
- **Topics:** `torrents` (`{added, max_id}`, never names or hashes, so nothing private leaves through it, §18.7), `crawler` (a snapshot of the status page's counters every 5 s, only while someone subscribes; read through a `CrawlerSource` closure, so `crates/api` doesn't depend on `crates/lodestar`), and `rebuild` (`Serving::progress()` every 5 s while someone subscribes, sent when it changes, then once with `phase: "done"`). `alerts` (B9) and `insights` (B11a) are typed and accepted in `?topics=` but nothing publishes them yet. `?topics=` absent means all; an unknown or empty name is a `400 unknown_topic` with `field: "topics"` (echoing at most 64 characters of it), and `topics` given twice is a `400 repeated_parameter` with the same field, as for any repeated parameter on any JSON API route (`docs/decisions/2026-11-21-X-api-repeated-params.md`).
- **Ids are `<epoch>-<seq>`:** 16 hex digits random per process, then a sequence shared by every topic. A client sees gaps in the sequence when it subscribes to fewer topics; only `resync` announces a real loss.
- **Replay:** a ring of the last 512 events (all topics) serves `Last-Event-ID`: the events after it on the client's topics, then live, with no gap or duplicate (the ring snapshot and the broadcast subscription are taken under one lock). An id from another epoch, one whose successors have left the ring, one from the future or a malformed one gets a `resync` (`{reason: restarted | expired | malformed}`, no `id:`) and then live; never an error. At a commit every 2 s plus a crawler snapshot every 5 s, 512 events cover about 12 minutes.
- **Per client:** a `tokio::sync::broadcast` receiver on a buffer of 256 events shared by all clients, and a queue of 16 frames to the socket. A client that falls 256 events behind gets one `resync {reason: lagged}` and carries on from the oldest event still buffered; it's never disconnected for lagging. Frames are rendered once per event and shared (`Arc`), so a client costs its queue (at most 16 frames of 100–300 B), a broadcast receiver (a cursor) and one task: a few KB at most (an estimate, not a measurement), however far behind it is. The ring and the broadcast buffer share the frames: at most 768 of them, under 250 KB in all.
- **Caps:** 64 streams in all and 4 per session (the session cookie, hashed). Past either, a `429 too_many_streams` with `Retry-After: 5`. A slot is held by the response body and released when it's dropped, i.e. when the client goes away.
- **Transport:** `text/event-stream`, `Cache-Control: no-store`, `X-Accel-Buffering: no`, `retry: 5000` first, and an SSE comment every 15 s. **The router has no response-compression layer** (static assets are precompressed at build time, B3), so frames go out as they're written; a test reads one over a real socket within 500 ms. A compression layer added later must skip `text/event-stream`.
- **Shutdown:** `EventHub::close` (on the shutdown signal, before axum's graceful shutdown waits for connections) ends every stream, refuses new ones with a 503, clears the commit sink and stops the hub's tasks.
- **Auth and CSRF:** behind `auth::protected` like every other GET: the page opens the stream with `fetch`, which sends the `SameSite=Strict` cookie and the page's value (`X-Lodestar-Page`) to its own origin only, and no CORS header is ever sent. API keys come with B12.
  - **A stream ends with its session.** At each heartbeat the stream re-runs the guard's check on the cookie and page value it was opened with, and ends when the session has expired or the password changed (which rotates the key to end every other session). So a stream outlives its session by at most one heartbeat (15 s).
- **For the UI (W5):** a non-200 answer ends an `EventSource` for good; it doesn't retry. The client must open the stream itself after a 429 (wait `Retry-After`), a 503 (shutting down; retry with backoff) or a 401 (sign in again), and reopen after the stream ends. With 4 streams per session, a fifth tab gets 429s: share one stream across tabs (a `BroadcastChannel` or `SharedWorker`) or let later tabs go without live updates.
- **Contract:** each payload is a component, and `Event` is one `oneOf` tagged by `event` with the payload under `data`, which is how a frame's `event:` and `data:` lines map to it. `Topic` is the enum of names. `/events` documents `topics` (a comma-separated `Topic` list), `Last-Event-ID`, a `text/event-stream` 200, and its 400/401/429/503.
- **New dependency, approved by the runner (2026-10-22):** `futures-core` 0.3.34 in `crates/api` (no default features, pinned like the workspace's other dependencies). `Body::from_stream` takes a `Stream`, and neither axum nor tokio re-exports the trait, so there's no dependency-free way to name it. It was already in `Cargo.lock` (axum's own); no crate is new to the tree. `tokio`'s `macros` feature is on in `crates/api`.
- **Composition test:** `crates/lodestar/tests/serve.rs` (a scope exception the runner approved) opens `/events` on the real binary with `Accept-Encoding: gzip, br` and checks for no `Content-Encoding` and a crawler event within one period, so a compression layer added to the router later fails a test. The stream stays open through the SIGTERM, and the shutdown still finishes.

**B17 decisions ("Show adult content", off by default):**
- **The setting:** a `content` settings section, last in display order. `show_adult` (default `false`) applies live: the API reads the section's `watch` channel at each request (`settings::content::follow` → `ApiState::adult`, an `AdultVisibility`), so no restart. It can also be set in `config.toml` (`[content] show_adult`) or `LODESTAR_SHOW_ADULT` (new, in `ENV_VARS`); the environment makes it read-only in the app, like every field. Whoever edits the server's configuration has decided, so those layers need no confirmation.
- **The 18+ confirmation, server side:** a `PATCH /settings/content` that sets any adult field to `true` must carry `"confirm_adult": true` in the same body, else `422 adult_confirmation_required` with `field` naming the field, and nothing is saved, not even the patch's other fields. Turning a field off or resetting it (`null`) needs nothing. `confirm_adult` is checked and never saved. The registry gained the hook for it: `Section::CONFIRMATIONS` (patch keys that aren't fields) and `Section::confirm` (checked after the fields' own checks, so an environment-set field still answers `409 set_by_environment`), plus `SettingsError::NeedsConfirmation { field, code, message }` (422). **It is not a password:** visibility is a preference that changes what's shown, never what's stored, indexed or filtered, so §20.11's password for weakening filter changes doesn't apply.
- **Reserved output settings:** `torznab_adult`, `stremio_adult` and `export_adult` are in the section now, `false`, live, and described as "Not used yet" in the schema. Their output slices wire them; turning one on needs the same confirmation.
- **One base query for every count:** `search::base_query(ast, Visibility { hidden, adult })` in `crates/api/src/search.rs` returns a `BaseQuery` that keeps the user's part and the visibility apart: `node` is the user's query with the hidden-torrent clause (B5a) unless `hidden`, and `visibility` holds `-type:adult` unless `adult`. `query()` runs `node` with the visibility ANDed on; `restrict(n)` ANDs it onto any edit of `node`. Search, totals, exact counts and cursors run `query()`. They're apart because the visibility clause has exactly the shape of a user's `-type:adult`, and a facet drops its own top-level clauses, negations included: **facets (B6) strip their clauses from `node`, then run `restrict(stripped)` on every pass**, so the `type` facet never counts or lists Adult while it's hidden. The clause is a top-level `MustNot`, so it never drives a query.
- **Explicit adult queries while hidden** (`type:adult`, `adult:<kind>`, in text or an AST, anywhere not negated) match no adult torrent and the response carries `notices: ["adult_hidden"]` (`SearchNotice`), so the UI can say Adult is hidden and where to turn it on. `-type:adult` isn't asking for it and gets no notice. `notices` is always present, empty when there's nothing to say.
- **Cursors:** the fingerprint now covers the visibility as well as the query as run and the sort (`lodestar-search-v2`), so a cursor from before a toggle, either way, is a `400 bad_cursor` whose message says to start again; it never reads its old snapshot.
- **Detail by hash:** `GET /torrents/{hash}` and `/torrents/{hash}/files` for an Adult torrent while hidden answer **`404 adult_hidden`** (a scope exception: a few lines in `torrents::load`). 404, because under the current preference the torrent isn't there to show, so a client that only checks status treats it as missing; the typed code lets the UI explain it, as the search notice does. It reveals only that the hash is Adult, to a signed-in user who could turn the setting on anyway.
- **Visibility follows the effective class:** the index's `type:adult` term comes from the stored classification, your Is adult / Not adult correction and classification rules included (§20.7). A correction rewrites the stored enrichment and logs the torrent in `reindex_log`, so the live indexer picks it up at its next commit (about 2 s); **no rebuild is needed**. Until then, search hits and detail also check the stored class, so a torrent just corrected to Is adult doesn't show; one just corrected to Not adult appears at that commit. Two lags remain: when the class generation has moved, a correction's re-enrichment can wait for the backfill, and classification rules apply only once a torrent is re-enriched. **Known gap:** a torrent that isn't enriched yet (fresh imports, backfill still running) has no `type:` term and no stored class, so it isn't hidden until it's enriched.
- **Unchanged:** the filter engine, the floor, CS-5/CSX-5 (they judge detection's own class), the corrections, the crawler and the store. Adult torrents are still stored and indexed; this is display only.
- **Left for later slices:** Alerts (B9), Insights segments (B11a) and Discover (B13) read the same `content.show_adult` when they land and leave Adult out entirely, not as placeholders (§20.9). Torznab, Stremio and export wire their own reserved fields.

**Review fixes (runner review of PR #86, 2026-10-22):** the review found design gaps in this session's plan, all fixed in the plan text:
- **Key changes need the recovery key.** The release key alone can't rotate. Accepting a change revokes the old key. Key statements carry a monotonic sequence number.
- **Manifest hygiene:**
  - the manifest signs its channel;
  - the highest accepted timestamp is stored, so an older signed manifest is refused;
  - a freshness statement is issued weekly for each channel's current manifest, before its 30-day expiry;
  - the check sends a fixed User-Agent with no version.
- **One update check.** About uses the signed manifest; B2c no longer calls GitHub's releases API.
- **Rollback is run by a supervisor:**
  - the installed binary runs the selected version as a child, with an `active` pointer, a `pending` probation record and 3 attempts;
  - a crash or a hang rolls back without the new version's help;
  - the start-time check verifies the signature and hash, but not manifest expiry.
  - The Windows helper does the same, with the previous MSI cached.
- **Security fixes:** on by default only under Install automatically, off by default under Check and notify, and never with Container image updates.
- **The live log** gets its own admin-only `GET /logs/stream`. B4's shared ring and lag buffer would be flushed by log traffic, and B4 admits any session.
- **The logging canary** gains a Full-plus-opt-ins run for secrets and sealed names. The CI check refuses `#[instrument]` without `skip_all` (or a `skip` naming every argument), and every `%e`/`?e` field. Turning a kind off purges the ring.
- **Licences** are generated per shipped target, with a reviewed overrides file. The allowlist covers shipped components only, and adds MIT-0 and BlueOak-1.0.0 (both permissive and AGPL-compatible). That allowlist detail is this session's, not the owner's.

**Review fixes, round 2 (runner, PR #86):**
- **Update trust state lives outside the store** (`<data>/bin/trust.json`: key statements, sequence number, revoked keys, high-water mark), so a snapshot restore can't undo a revocation.
- **Each overlay carries its full signed manifest and key chain,** so the supervisor verifies from the built-in recovery key alone.
- **Revoked keys:** an overlay installed under a key revoked later keeps starting, with a notice.
- **A leaked key can't freeze updates:**
  - manifests more than a day ahead of the local clock are refused;
  - expiry is capped at 30 days;
  - the high-water marks are per channel, on the manifest's own timestamp, and reset only for the channels a rotated key signs; the freshness mark resets with a freshness-key rotation.
- **Rollback is journaled and crash-safe:**
  - the child is stopped first;
  - the store is restored before `active` is repointed, with the WAL removed before the rename;
  - it rolls back at most one level, and stops with a console error after that;
  - outside probation, the supervisor exits with the child's status;
  - no `pending` record means no start;
  - history and rollback notices live in `<data>/bin/history.json`;
  - newer-format index directories are removed.
- **Probation:**
  - forwarded stops don't count as attempts;
  - the timer starts after migrations;
  - Windows probation survives reboots.
- **The recovery key is an accepted risk.** It isn't rotated (`owner-decisions.md` §2.21).
- **Post-rotation manifests carry the key statements.**
- **`LODESTAR_UPDATES=image`** locks Container image updates.
- **Show adult content** is B17's server-wide `content.show_adult`, not a preference.
- **The live log's caps and queue are its own:** 2 streams per session, 8 in all, a 256-record queue with a resync marker.

**Review fixes, round 3 (runner, PR #86):**
- **No process opens the store while a rollback journal exists.** On Windows, the service's start type is manual during a rollback.
- **The store is restored by renaming the snapshot** from the same directory, so a restore needs no free space. A failed restore keeps the journal and starts neither version.
- **A trust floor:** each build embeds the key statements it knew of, so deleting `trust.json` can't erase a revocation. The supervisor refuses overlays signed by keys that its own statements revoke.
- **Residual risk, stated:** a pre-rotation image, plus write access to `<data>`, plus the leaked key.
- **Clock and durability:**
  - clock notices in both directions;
  - the 1-day-ahead check also applies to statements;
  - "forward only" means the (sequence, high-water) pair;
  - directory fsyncs, and re-verification at install time.
- **A "B-update must resolve" checklist** in §12.2 hands the remaining edge cases to the slice and its security review.

**B6 decisions (facets, schema v5):**
- **`/facets` counts exactly what `/search` returns.** It takes `/search`'s parameters, reads the AST through the same function (`search::request_ast`: `q` or a parser-producible `ast`) and builds the same `search::base_query(ast, Visibility { hidden, adult })` (B17), then runs on a searcher lease taken by the same `Lease::new` for `BaseQuery::query()` (snapshot, compiled query, stem-tier decision, `now`), or on the lease a search's cursor names (`lease=`, checked against the same fingerprint, so the same `q`, `sort`, `hidden` and Adult visibility: a lease from before a "Show adult content" toggle is a `400 bad_cursor`). Disjunction works on `BaseQuery::node` only; `BaseQuery::visibility` is passed apart, as `filters` (next point), because a top-level `-type:adult` would read as the `type` facet's own clause. `GET /facets?q=…&limit.<facet>=` and `POST` with the AST; `total`/`total_approx` are the lease's, so they equal the search's.
- **Disjunction rule.** A facet's counts come from the query without the facet's own clauses. Its own clauses are the conjuncts of the top-level `AND` (or the whole query when it isn't one) built only from that facet's field: a leaf on it (`res:1080p`, `ext:mkv,mp4`, `private:no`, `cat:video` for `category`), an `OR` or parenthesised `AND` of such leaves, or a negation of one. A conjunct that mixes fields (`res:1080p | type:movie`), anything below the top level, and clauses inside `file:(…)` (about one file, not the torrent) belong to no facet and stay in every facet's query. **Always-on filters are not the user's clauses:** `facets(lease, query, filters, …)` computes ownership and selections on the user's query only, and ANDs `filters` (the clauses the server always applies: B17's `BaseQuery::visibility`) onto every pass after disjunction; the lease is taken for both. No facet ever counts what they hide (a test: `-type:adult` as a filter never lists `adult` under `type`, with and without `type:` selections). The API passes `BaseQuery::visibility`; the hidden-torrent clause, in `node`, belongs to no facet. **The `adult` facet follows the effective class:** it's served only while Adult is shown (`FacetParams::hide_adult` otherwise; it isn't listed as `unavailable`, since nothing is missing), and always gets a pass of its own that ANDs `type:adult` onto its query, because an `adult:<kind>` tag can outlive a Not adult correction (the classifier's kind stays in the record). That pass usually visits only the Adult torrents among the matches. **The lease's query is `with_filters(node, filters)`:** `lodestar_search::with_filters`, which B17's `BaseQuery::restrict` (and so `query()`, what `/search` and `/facets` take their leases for) calls, so the shared pass, which runs the lease's compiled query, counts the same documents as the variants rebuilt from `(node, filters)`. `facets` checks the lease's node against it (a `debug_assert`; a release build compiles `with_filters(node, filters)` for the shared pass rather than count another query), and an API test pins `query() == with_filters(node, visibility)`. **Category shares:** only `cat:<x>` meaning "some" (1–100%, what the facet counts) is a selection of `x`, and `cat:<x>=0` an exclusion; any other range (`cat:video>=80%`, `cat:video<50`) is a plain filter that belongs to no facet, so a selected `category` value's count is never wider than the clause it echoes. **With Adult hidden, the `adult` group is absent** even when the query names a kind (`adult:scene` matches nothing then, and `/search` answers with the `adult_hidden` notice); a `type:adult` in the query is still echoed under `type`, selected, at count 0, like any selected value nothing has. Values the own clauses name are always listed, `selected` or (under an odd number of negations) `excluded`, at count 0 when nothing has them. One pass over the matches serves every facet without a selection and every histogram; each facet with a selection adds one pass. The variants compile at the lease's `now` with its stem decision and run on its snapshot; a `file:(…)` set in a variant comes from the file index's current snapshot (as a lease's own does when it's taken).
- **Facets served:** `type`, `ext`, `res`, `category` (file categories present: `cat:<category>` terms in the `tag` column, written for each category with a file, see Schema v5), `lang`, `group`, `codec`, `audio`, `hdr`, `has` (nfo, subs, cue, sample, sfv), `adult` (subtypes; listed only when it has values, so with Adult hidden by the base query it disappears), and the flags `private`, `v2`, `ambiguous`, `imported`, `backfill` as `yes`/`no`. All come from the `tag`, `ext` and `flag` fast columns: one term-ordinal count per segment, mapped to strings only for non-zero ordinals.
  - **Not served yet:** seeders and trackers reporting (behind `facets::SWARM_BUCKETS`, off until M4's swarm fields are indexed; the response has `buckets.seeders/trackers: null` and lists them in `unavailable`, never zeros); junk ("N hidden · Show" needs the default junk threshold, B5a); season/episode (inverted index only), file count and largest file (range inputs, not facets); network, source, verified, official (M7/v0.6 fields); in library (user data); hidden by filters (deliberately not counted: the hidden clause belongs to no facet). An older index lacking a field during a rebuild lists the facets it can't serve in `unavailable`.
- **Histograms are not disjunctive:** they count the search's own matches, so bins plus `missing` sum to the result count. **Stray discovered dates are bounded:** when the matches' range is more than four times as wide as their 1st to 99th percentile (bitmagnet's `created_at` falls back to 0; a year 9999), the bins cover that percentile range widened by half on each side, and what's outside goes in one edge bin each (`[earliest, start)`, `[end, null)`), at most 130 bins, with a `year` unit past ten years; per segment, the dense hour counts cover at most 2^16 hours ending a day past the lease's `now` (256 KiB), the rest by hash. Size: `[0, 1 MiB)`, powers of two to `[512 GiB, 1 TiB)`, `[1 TiB, ∞)` (open `hi: null`). Discovered: UTC seconds, unit from the matches' range (hour under 48 h, day under 90 days, week under 104 weeks, else calendar month); weeks are Unix epoch weeks from Thursday 00:00 UTC like `docs/metrics.md` §7.2; the client labels them in the user's timezone (metrics §2). Bins ending by the store's `first_run_at` are `backfill: true`, and the response carries it as `backfill_before`. Year: the release's first year.
- **Sampling above 1,000,000 matches, or above 300,000 when a segment holds more than 300,000 documents** (`SAMPLE_ABOVE`, `BIG_SEGMENT`; the lease's count for the shared pass, the count estimate for a facet's own pass) reuses `count.rs`'s stratified slices: 1/16 of each segment above 65,536 documents, each segment's counts scaled by its documents over those visited; `approx: true` per group and `sample_rate` overall. Exact below. **Bound:** a count `c` has a standard deviation of about `4·sqrt(c)` for values spread over the doc-id space (±0.4% at 1M, ±4% at 10k), plus up to a stratum per edge for values packed into a narrow doc-id range, as for counts. Tested within six standard deviations on 40,000 documents with lowered thresholds.
- **Cancellation and budget:** the request's token (cancelled when the client disconnects) is checked between segments and every 4,096 documents, under a 5 s budget (`503 facets_timeout`). Errors: `400 unknown_facet`, `400 bad_limit` (1–100), `400 bad_cursor` with `field: "lease"`, and `/search`'s.
- **Schema v5 (bump #1 of M5):** one new fast field, `release_year` (the release's first year, single-valued), for the year histogram; `year` stays multi-valued in the inverted index. Every other facet reads existing columns. Measured on 100k synthetic torrents: index 408 → 412 B per torrent (budget 512): `release_year` about 1 B, the `cat:` terms about 3 B. **The file categories present are `cat:<category>` terms in the `tag` keyword column** (not a query key; `cat:` in the language stays the share range), so the category facet rides the tag pass: reading ten optional share columns per document had doubled the cost of a pass (56 → 26 ms over 200k matches). An index older than v5 has neither, so `category` is `unavailable` there too. B5b's `Serving` rebuilds a v4 index in the background; a test serves facets from v4 (`category` and `year` `unavailable`) and from v5 after the swap.
  - **B7** (suggest) reads the term dictionaries and a title FST kept beside the index (§8), so it shouldn't need a schema field; if it does, it's a second rebuild.
- **Pure function** of (lease snapshot, AST, parameters), so B5c can cache it. **Bench** (`search-bench`): a `/facets` table gated at §3's 100 ms p95. At 200k (`--gate`, one segment), p95: broad word 8.0 ms, word + selections 12.9 ms, every facet over the whole corpus (200k matches, exact) 34.3 ms, browsing with selections 33.4 ms; about 130 ns per match per pass on one thread. **At 1M** (`--queries 100`), p95: with 5 segments of 200k (all exact below the threshold), every facet over all 1M matches 58 ms, browsing with selections 50 ms, broad word 10 ms, word + selections 17 ms. With **one merged segment** (`--commit-every 1000000`, then merged: a live index's `LogMergePolicy` makes one of about 640k at a million), a segment is counted on one thread, so the exact passes took 171 ms and 133 ms; hence `BIG_SEGMENT`: with it, 13.7 ms (sampled), 39.7 ms, 16.5 ms and 39.9 ms. An exact pass is then at most about 300k matches on one thread (about 40 ms) or 1M spread over segments of at most 300k. Every earlier class at 200k still passes with its old margins. (The existing "word + file clause" search class misses its 30 ms target at 1M: 45 ms over 5 segments, 108 ms in one. It is gated at 200k and isn't facets; noted for its owner.)

**D-puid decisions (PUID/PGID in the binary):**
- **The image starts as root (`USER 0:0`) and the binary drops it** (`crates/lodestar/src/privdrop.rs`), first thing in `main`: before `config.toml` is read, any socket is bound or any thread is spawned. `serve` and `import-bitmagnet` hand the data directory over first; `healthcheck` only drops. This replaces the D-docker stopgap (the image as `nonroot`, Unraid's `--user 99:100`); `--user` still works and skips the drop.
- **`PUID`/`PGID`:** ASCII digits only, default 65532 (`nonroot`), `4294967295` refused, `0` refused unless `LODESTAR_ALLOW_ROOT=1` (which then keeps root, with a warning). Not root: ignored, with one log line if they differ from the current ids.
- **The data directory** is `LODESTAR_DATA_DIR` (or `data`), since the config file can't be read as root; a config file that moves it gets a warning. A symlinked directory, or `/`, is refused, and so is one that belongs to someone else unless it is empty or holds a Lodestar marker (`lodestar.db`, `config.toml`, `index`), so a mistyped `/srv` is never handed over. After the drop the new account must be able to open it; if a parent blocks it, start-up stops with a hint about the parent's permissions. If its own owner is already `PUID:PGID` nothing is walked; otherwise the tree is chowned with `O_PATH|O_NOFOLLOW` descriptors and `AT_EMPTY_PATH`, so symlinks are changed themselves and never followed, and a swapped entry can't redirect the change. Hard-linked regular files and device/fifo/socket entries are left alone, and the walk stops 32 levels down. The log says what changed.
- **`rustix` 1.1.5 (`fs`, `process`, `thread`), not `libc`:** the workspace forbids `unsafe`, and `rustix` was already in the lock. Its set*id calls are the per-thread syscalls, so the drop first checks that `/proc/self/task` holds one thread, checks `CapEff` holds CAP_SETUID and CAP_SETGID (root under `cap_drop: ALL` lacks them; refused before anything changes, pointing at `--user`), then calls `setgroups([])`, `setresgid` and `setresuid`, and verifies: all ids match, no groups, `setuid(0)`/`seteuid(0)`/`setgid(0)` fail, and `CapPrm`/`CapEff`/`CapAmb` are zero. Then `no_new_privs` is set. Any failure aborts start-up.
- **Other Unix (macOS, BSD):** no safe per-thread calls, so root is refused unless `LODESTAR_ALLOW_ROOT=1`. **Windows:** a no-op.
- **Checks:** the root-only integration test (`tests/privdrop.rs`, run under `sudo` by CI's Linux test job) reads every thread's `/proc/<pid>/task/*/status`; the Docker smoke job does the same from the host (`packaging/docker/check-ids.sh`) for a default container, a `--user` one and one with `PUID=99 PGID=100` on a root-owned bind mount.

**Runner-recorded decisions (2026-10-22):**
- **X-notify:**
  - Discord sends without following redirects, so a webhook URL can't be bounced to another host.
  - ntfy needs a JSON body with an `id` on a 2xx answer. Anything else (a captive portal or a proxy's HTML page) is a failed delivery.
  - ntfy credentials travel over plain `http` only when the channel's `allow_private` is on **and** the host is local: a private IP literal or a local name (single-label, `.lan`, `.local`, `.home.arpa`). A public DNS name that resolves to a private address is refused, and every other host needs `https`.
- **D-docker:**
  - **Build overrides:** the image builds with `CARGO_PROFILE_RELEASE_STRIP=symbols` and `CARGO_PROFILE_RELEASE_DEBUG=false`. The release profile in `Cargo.toml` keeps line tables, and the image drops them (about 100 MB).
  - **§4 data layout as built:** the text of §4 (line 105) stays as planned. What the code writes under `/data` today is `lodestar.db`, `index/`, `dht-state.bin`, `auth.json`, `seal.key`, an optional `config.toml` and `import-bitmagnet.cursor` (`crates/lodestar/src/config.rs` for the paths; `auth.json` and `seal.key` from `crates/lodestar/src/services.rs`; `import-bitmagnet.cursor` from `crates/lodestar/src/main.rs`; `packaging/docker/README.md`). There is no `data/hot/` or `data/cold/` yet, no `index/torrents/` and `index/files/` split (the index lives in one `index/` directory), and no separate hot-path or cold-path mounts. The Unraid template's hot and cold paths are marked "planned, not used yet".
  - **`/data` is the image's only volume,** and it ships empty and owned by `nonroot` (65532), the default `PUID`/`PGID`. The image starts as root and the binary drops to `PUID`/`PGID` (D-puid, above).
- **W6 snapshot policy:**
  - Snapshots cover key screens only.
  - The theme set is the shared 46-theme set (23 families, two modes), at breakpoint 1366.
  - Compact density is snapshotted only on routes that are density-aware.
  - Baselines are generated in the pinned Playwright container, never on a developer machine. They're updated through the `.update-snapshots` marker file or a `workflow_dispatch` run, and the owner imports them by hand when the artifact host is blocked.

## 17. Verification (once built)

- `cargo test --workspace` (unit, property, and golden tests), `cargo clippy -D warnings`, `cd web && npx vitest run && npx playwright test`.
- UI gates (§10.17):
  - `npm run size:ci` (first load ≤ 100 KB gzipped);
  - Lighthouse CI (LCP/INP/CLS);
  - axe on every screen × theme;
  - Playwright visual snapshots at 320/390/768/1024/1366/1920/2560;
  - the `analytics-validation` fixture matrix (facet counts, histogram bins, and Insights rollups/cohorts reconciled against independent SQL, the Tantivy doc count and `/metrics`);
  - **source plugin gates (§18.9):** contract tests, scheduler property tests, politeness, provenance/purge, universal blocklist across every plugin kind, private-source isolation, consent gating;
  - **filter gates (§20.8):** fixture suites, guardrail tests through every API path, the precision corpus, reversibility, the < 50 µs/torrent budget, and prepare/commit rule-version agreement;
  - **cluster gates (§19.8):** a multi-worker chaos test (worker kills, partitions, coordinator restarts) with exactly-once funnel reconciliation, fencing, fleet-wide politeness caps, placement failover, revocation, re-verification sampling, spool replay, version skew, and single-machine parity;
  - the **reporting-overhead benchmark**: search and ingest benchmarks rerun with Insights polling + the digest job + an export running, checked against the §3 overhead budget;
  - a `design-review` pass with no blocking findings.
- **In-process DHT test network:** spawn about 50 nodes plus fake peers serving known info dicts, and assert harvest → fetch → store → index → `search` returns them within 5 s.
- `cargo bench -p search` against the synthetic 10M dataset checks the p95 table and the size report against budgets. CI fails on regression.
- Relevance suite: `cargo run -p search --bin relevance` checks NDCG@10 against the stored baseline.
- Smoke: `docker compose up` → open `http://localhost:8090` → the dashboard shows nodes and a growing torrent count within minutes → a query with `file:(ext:mkv size:>2GB) res:2160p seeders:>=1` returns results with matched files highlighted. A Windows CI job installs the MSI, starts the service and polls `/healthz`.

## 18. Sources: plugins, scheduling, network tiers and roadmap

Lodestar's reach comes from **many sources, each a plugin you can switch on or off**. The Mainline DHT crawler (§5) is just the first. This section defines the plugin model, ranks every candidate source, sets the roadmap, and specifies how sources share the machine (priority, agents, budgets).

### 18.1 Plugin model
- **Compiled in, not dynamically loaded.** Every plugin is a Rust module behind a cargo feature (`src-i2p`, `src-ed2k`, `src-ipfs`, ~~`src-annas`~~ *superseded 2026-11-04, owner §2.38*, …).
  - Official builds include all plugins, **disabled by default except the Mainline DHT**.
  - A `minimal` build flavour leaves out the overlay-network plugins entirely.
  - There are no third-party binaries or ABI issues. WASM-sandboxed community plugins are a post-1.0 idea.
- **Plugin kinds:**

| Kind | Emits | Examples |
|---|---|---|
| `discovery` | keys (info hash / ed2k hash / CID) plus optional claims | Mainline DHT, BEP 48 full scrape, Nyaa RSS, Nostr, Prowlarr |
| `importer` | the same as `discovery`, but run as a resumable **job** with progress | bitmagnet DB, Rutracker dumps, MagnetDB, RARBG/magnetico exports, DMM hashlists |
| `peer-finder` | peers for a key that has none yet | tracker announce (BEP 15), PEX (BEP 11), DHT `get_peers` |
| `enrichment` | name hints, IDs, alt titles, out-of-info-dict fields | torrent cache, srrDB, PreDB, Wikidata, TMDB, AniDB, MusicBrainz, debrid status |
| `network` | a whole network tier: its own keys, metadata fetch and link format | I2P BitTorrent, eD2k/Kad, IPFS |
| `output` | exposes Lodestar to other tools | Torznab server, Stremio addon, bitmagnet-format export |

- **Manifest (per plugin):**
  - id, version and kind; networks; what it emits;
  - the **external endpoints** it contacts (domains/protocols, shown before enabling);
  - its **risk level and consent class** (§18.7);
  - **hard politeness caps** that the user can't exceed (e.g. Nyaa: ≥ 5 min between polls; BEP 48: ≤ 1 full scrape per tracker per day);
  - a JSON-schema config, from which the settings UI is generated;
  - health (status, last success, last error); metrics dimensions (fed into the Insights rollups); purge support.
- **Runtime contract** (sketch):
  ```rust
  trait SourcePlugin: Send + Sync {
      fn manifest(&self) -> &Manifest;
      async fn run(&self, ctx: SourceCtx) -> Result<()>; // until cancelled
  }
  // SourceCtx: budget tokens (acquire per resource class), an emitter
  // (Discovery / Claim / NameHint / Enrichment / Peers), a KV state store
  // (cursors, `since`, ETags), an HTTP client with per-host limiter and the
  // plugin's egress (direct / VPN interface / SOCKS), cancellation, metrics.
  ```
- **A discovery event** carries: network; key; optional peer hints; optional **claims** (name, files, trackers, IDs such as `imdb:`/`tmdb:`/`anidb:`, description, publisher identity); provenance (source id, external reference, time); confidence.
- **Distribution:** every manifest declares where the plugin may run with remote workers: `everywhere`, `sharded(keyspace)`, `sharded(unit)`, `singleton` or `coordinator` (§19.5).
- **Lifecycle:** enable / pause / disable / purge. **Disabling keeps the data; purging removes it.** Purging deletes items found *only* by that source, plus all of that source's claims. Items other sources also found are kept, with the source's bit cleared.

### 18.2 Source catalogue, ranked
**Score** = 0.4 × rarity/breadth of content + 0.3 × user base/volume + 0.3 × ease of incorporating, each rated 1–5. **Risk** doesn't change the score; it decides the default state and the consent class (§18.7).

| Rank | Source | Kind | Mode | Rarity/breadth | Volume | Ease | **Score** | Risk |
|---:|---|---|---|:-:|:-:|:-:|:-:|:-:|
| — | **Mainline DHT** (BEP 5/51/passive, §5) | discovery | live | 3 | 5 | 3 | core | Med |
| 1 | **Prowlarr/Jackett** (your indexers via Torznab/Newznab; private results local-only; also covers the public indexers, see below) | discovery | poll | 5 | 4 | 5 | **4.7** | Med |
| 2 | **Rutracker catalogue dumps** (published XML exports: titles, hashes, categories, descriptions) | importer | import | 5 | 4 | 4 | **4.4** | Med |
| 3 | ~~**Anna's Archive / LibGen**~~ *superseded 2026-11-04, owner §2.38: no Anna's Archive or LibGen plugins* (torrent lists + metadata dumps mapping files → titles/ISBNs) | importer + discovery | import/poll | 5 | 5 | 3 | **4.4** | High |
| 4 | **Usenet NZB indexers** (your accounts, via Prowlarr's Newznab support; `usenet` tier, local-only) | network | poll | 5 | 4 | 4 | **4.4** | Med |
| 5 | **MagnetDB** research dataset (DHT 2018–2024, 28.6M+ torrents, 950M+ files, IMDb-matched; access terms TBC) | importer | import | 4 | 5 | 4 | **4.3** | Med |
| 6 | **Internet Archive** (item torrents + metadata API) | discovery | poll | 4 | 4 | 4 | **4.0** | Low |
| 7 | **Archive Team / Internet Archive copies of defunct torrent sites** (KickassTorrents hourly dumps, Pirate Bay archives, Demonoid, isoHunt-era datasets) | importer | import | 4 | 4 | 4 | **4.0** | Med |
| 8 | **Nyaa RSS** (info hash, category, trusted/remake flags) | discovery | poll | 3 | 4 | 5 | **3.9** | Med |
| 9 | **RARBG backup + magnetico/bitmagnet community exports** | importer | import | 3 | 4 | 5 | **3.9** | Med |
| 10 | **Adult trackers / Sukebei** (via Prowlarr or the Sukebei feed; the **Adult** media category, hidden unless "Show adult content" is on, §20.9) | discovery | poll | 3 | 5 | 4 | **3.9** | Med |
| 11 | **eD2k/Kad** (eMule/aMule network; keyword publications + optional shared-file browsing) | network | live | 5 | 4 | 2 | **3.8** | Med |
| 12 | **Private-tracker IRC announce channels** (autobrr-style, your accounts; local-only) | discovery | live | 5 | 3 | 3 | **3.8** | Med |
| 13 | **AnimeTosho** (Nyaa mirror with file lists, attachments and media info; Torznab-style feed) | discovery + enrichment | poll | 3 | 3 | 5 | **3.6** | Med |
| 14 | **DMM hashlists** (Debrid Media Manager, crowd-curated, IMDb-linked) | importer | import | 2 | 4 | 5 | **3.5** | Med |
| 15 | **Direct JSON APIs** (YTS, EZTV, apibay): thin optional plugins for continuous polling; Prowlarr already covers them | discovery | poll | 2 | 4 | 5 | **3.5** | Med |
| 16 | **BEP 48 full scrape** (HTTP trackers that allow it) | discovery | poll | 2 | 4 | 4 | **3.2** | Low |
| 17 | **Your download clients** (qBittorrent / Transmission / Deluge APIs; Sonarr/Radarr webhooks): complete `.torrent`s with real trackers and creation dates | discovery + enrichment | live | 2 | 3 | 5 | **3.2** | Low |
| 18 | **I2P BitTorrent DHT** (i2pd companion) | network | live | 5 | 1 | 2 | **2.9** | High |
| 19 | **Academic Torrents + official distro/project lists** | discovery | poll | 2 | 2 | 5 | **2.9** | Low |
| 20 | **IPFS** (Amino DHT harvest + IPNI gossipsub + UnixFS directory listings) | network | live | 3 | 3 | 2 | **2.7** | High |
| 21 | **Nostr NIP-35 / DTAN relays** (WebSocket subscriptions) | discovery | live | 3 | 2 | 3 | **2.7** | Med |
| 22 | **Lemmy/fediverse torrent communities** (ActivityPub follow, pushed to us) | discovery | live | 2 | 1 | 4 | **2.3** | Low |

**Mode:** *live* sources hold a connection and receive new items as they appear; *poll* sources are fetched on a schedule within their politeness caps; *import* sources run as one-off or periodic jobs.

**Public indexers come through Prowlarr.** Prowlarr ships definitions for hundreds of public indexers (The Pirate Bay via its JSON API, 1337x, TorrentGalaxy, YTS, EZTV, Knaben, Rutor, LimeTorrents, regional trackers and more), so the Prowlarr plugin reaches them without separate plugins. Direct plugins (rank 15) exist only for sources with stable JSON APIs worth polling continuously. Scraping HTML pages directly is brittle and against those sites' terms, so it isn't done.

**Accelerators** (unranked, because they raise the yield of every key-bearing source): **tracker announce (BEP 15) for peer finding** when the DHT finds none (off by default and consent-gated, because an announce lists our IP in the swarm; see §6), and **PEX (BEP 11)** during metadata fetches.

**Enrichment plugins, by value:**
1. **srrDB** (exact scene file names, sizes and CRCs, including the contents of RAR sets)
2. **No-Intro / Redump / TOSEC DAT files** (exact names, sizes and CRCs for known games, ROMs and old software; torrent file lists match them exactly, so ROM sets and abandonware are identified with confidence. The DATs are metadata only.)
3. **Torrent cache** (fetch the `.torrent` by hash: real `creation date`, `created by`, `comment`, `announce-list`, web seeds)
4. **Wikidata** (cross-linked IDs, multilingual alternative titles)
5. **TMDB / TVDB**
6. **AniDB / AniList** (plus AnimeTosho's file and media info, rank 13)
7. **MusicBrainz**
8. **PreDB** (HTTP dump/API, plus an optional **live IRC feed** of releases as they're packed)
9. **OpenLibrary**
10. **IGDB**
11. **Discogs**
12. **Steam app list**
13. **Debrid cache status** (your account: an "instantly available" badge)

**Outputs:** Torznab server; **Stremio addon** (browse your index from Stremio on TVs and phones); bitmagnet-format export.

**Watch list:** **Indexarr**, a decentralized, gossip-synced indexer with a Torznab API. Its site didn't resolve when checked in Oct 2026; re-evaluate when it can be verified.

**Rejected** (reasons in the §16 log):
- BiglyBT/Azureus DHT, Tribler/Rats gossip, BEP 14 local discovery, BEP 44/46 sniffing (at most an experiment);
- Soulseek and DC++ (community rules ban crawlers), Telegram (account required, ToS, mostly direct files);
- Tor onion indexes and BitTorrent over Tor (IP leaks, harms the Tor network, high CSAM prevalence), Freenet/Hyphanet;
- direct-download warez blogs and file-host link sites (not P2P, malware-ridden, dead links, nothing to hash);
- Japanese P2P networks: Winny, Share, Perfect Dark (closed or encrypted protocols, prosecutions in Japan);
- Chinese closed ecosystems: Xunlei/Thunder cloud, Baidu Pan shares (walled gardens, account required);
- Matrix public rooms (room rules against bots, CSAM risk, low volume); WebTorrent WSS trackers (they don't broadcast other swarms' hashes, so they aren't a source);
- inferring what a BitTorrent peer shares by seeing its IP:port across swarms (profiling people; see "No profiles of people", §18.7);
- source directories such as FMHY and the r/Piracy wiki are lists of sources, not data. They're useful for finding candidates by hand, not for crawling.

### 18.3 Roadmap (score order, adjusted for dependencies)
| Release | Sources added | Why here |
|---|---|---|
| **M1 foundation** | Plugin API, scheduler v1 (see §18.4 for its scope), provenance; **Mainline DHT** as plugin #1; **PEX**; tracker-announce peer finding (consent-gated, off by default) | Everything else depends on the plugin API and scheduler. The accelerators raise yield for every later source. |
| **v0.5** (M2–M3) | **Importer framework**: bitmagnet DB (already planned), **Rutracker dumps**, **MagnetDB** (if access is granted), **Archive Team copies of defunct sites**, **RARBG/magnetico/bitmagnet exports**, **DMM hashlists**. Enrichment (M3): **No-Intro/Redump/TOSEC DATs** | The largest breadth for the least effort, and it solves the cold start. All use one streaming importer framework plus background DHT verification. DAT matching is cheap and fits the M3 enrichment work. |
| **v0.6** (M4 + early M7) | **Companion manager v1** (§18.10: qBittorrent, Prowlarr + FlareSolverr, gluetun). **Prowlarr/Jackett** (local-only private results; public indexers included), **your download clients**, **Nyaa RSS**, **AnimeTosho**, **BEP 48 full scrape**, **Internet Archive**, **Academic/official lists**; enrichment: **torrent cache** | The top-scoring live sources, once claims/provenance and the unverified tier exist. Prowlarr and a download client need companions, so the manager lands here. The full scrape ships with the M4 tracker scraper. |
| **v0.7** (M7) | **`usenet` tier** (+ SABnzbd/NZBGet companion), **private-tracker IRC announces**, **direct JSON API plugins** (optional). Enrichment: **srrDB, PreDB (+ live IRC feed), Wikidata, TMDB/TVDB, AniDB/AniList, MusicBrainz, OpenLibrary, IGDB, Discogs, Steam, debrid status**. Outputs: **Torznab server, Stremio addon, bitmagnet export** | Turns breadth into findability: ambiguity resolution, multilingual titles, IDs. Usenet rides on the Prowlarr plumbing from v0.6. |
| **v0.8** | ~~**Anna's Archive / LibGen** (restricted consent)~~ (*superseded 2026-11-04, owner §2.38: no Anna's Archive or LibGen plugins*), **Nostr NIP-35**, **Lemmy** (ActivityPub push). Adult sources need no special tier (§20.9) and can arrive with Prowlarr in v0.6 | ~~Anna's Archive scores high but needs the consent framework and a restricted tier.~~ *Superseded 2026-11-04 (owner §2.38).* Nostr and Lemmy are lower volume. |
| **1.0** | Hardening across all plugins | Contract tests, politeness audits, purge correctness |
| **v1.1** | **Network-tier infrastructure + I2P** (i2pd companion) | The first overlay network, at your request, for rare content |
| **v1.2** | **eD2k/Kad** (+ shared-file browsing, aMule companion) | The deepest well of rare content; a new protocol stack |
| **v1.3** | **IPFS** (+ IPNI gossipsub, optional Kubo companion) | Directory listings are worth having, but each harvested CID yields little |

### 18.4 Crawl scheduler: priority, agents and budgets

**Implemented peer-lookup contract (CR-0):** bounded admission is acknowledged before an attempt counts. Each accepted DHT request owns both configured families under shared concurrency/query/peer caps and returns a reliable terminal batch. Dropping the request's receiver cancels it; timeout, eviction or an alternate peer releases pool ownership once and causes actor cleanup. The actor caps queued plus active logical requests at 32. All iterative lookups have deadlines and scheduled continuations. Private keys with no peers wait for their own source under the existing pool/eviction cap, without fictitious public lookup attempts. Streaming and additional priority lanes remain future work in the [crawler implementation plan](plan/dht-crawler-implementation-plan-2026-10-25.md).
**Yes, sources get priorities and agent counts, expressed as shares of one global budget rather than raw thread counts.** All sources compete for the same bottlenecks, and more raw concurrency can *lower* total yield: NAT/conntrack saturation, tracker bans, writer contention.

- **Resource classes** (the global budget is set by the intensity preset, §5):
  - `udp_pps` and `udp_outstanding` (DHT, Kad, IPFS);
  - `tcp_sockets` (metadata fetch, eD2k, Bitswap);
  - `bw_down` / `bw_up`;
  - `http_rps` per host;
  - `cpu_enrich` (parsing and classification workers);
  - `writer_share` (fraction of each writer batch);
  - `disk_growth` per day (optional cap).
- **Per-source settings:**
  - **Enabled.**
  - **Priority:** Low / Normal / High / Max, i.e. weights 1 / 3 / 6 / 10, with a numeric weight in the advanced view.
  - **Agents:** the plugin's concurrency unit, labelled in that plugin's own terms:

    | Plugin | One "agent" is |
    |---|---|
    | Mainline DHT, Kad, IPFS | one virtual node ID |
    | Nostr | one relay connection |
    | Prowlarr | one indexer queried in parallel |
    | importers | one parse/verify worker |
    | metadata fetch | a block of 50 sockets |

  - **Min/max share** of each resource class (guarantees and ceilings).
  - **Schedule windows** (e.g. importers and full scrapes 01:00–07:00).
  - **Egress** (direct / VPN interface / SOCKS) with an optional per-plugin kill-switch.
- **Hard caps always win.** A plugin's politeness caps (manifest) and the global budget can't be exceeded by any priority or agent setting. The UI shows each source's **predicted resource use** and warns when settings exceed what the budget can give.
- **Fair sharing:** each resource class is divided by **deficit round robin** over enabled sources, weighted by priority within their min/max shares.
- **Scheduler v1 (M1) is deliberately small:**
  - Per-source queues feed the shared metadata-fetch pool, scheduled by weighted DRR under the global hard caps (outstanding UDP queries, TCP sockets).
  - User-interest fetches jump the queue.
  - Everything else waits until there's more than one live source: the other resource classes, min/max shares, schedule windows, per-plugin egress and auto-balance arrive in v0.6+.
  - The **metadata-fetch pool is shared**: keys from every source queue there, scheduled per source, so a flood from one importer can't starve live DHT discoveries.
  - **User-interest fetches** (you opened an unverified item, or a saved search matched one) jump the queue.
  - **Importers default to Low priority and ≤ 50% of `writer_share`,** so live crawling and search are never starved.
- **Auto-balance** (optional; global toggle with per-source pinning):
  - Every 15 minutes, it measures each source's **marginal utility per resource unit**: new searchable items + 2 × **unique finds** (items no other source has) + 1 × ambiguous names resolved, divided by the resources used.
  - It shifts weights multiplicatively toward higher-utility sources, within your min/max bounds, with 10% hysteresis so shares don't oscillate.
  - Pinned sources keep their manual settings. Every change is logged as an Insights event ("auto-balance moved 8% of fetch budget from DHT to Nyaa").

### 18.5 Provenance, claims and verification
- **Provenance:**
  - `torrents.sources` is a u64 bitset of contributing sources, plus `first_source` (u8), in a column that costs ~9 bytes per torrent.
  - A `sources` table holds plugin ids, versions and state.
  - In-flight keys carry their source id alongside cohort and strategy (§7).
- **Claims:** `torrent_claims(torrent_id, source_id, data BLOB)` stores what a source *asserted*: name, claimed files, IDs, description, publisher. It's stored only for sources that supply claims, zstd-compressed.
  - **Verified metadata** (BEP 9 info dict, a Kad file record, an IPFS root block) is always the truth. Claims are hints and weaker ranking signals.
  - **A claimed file list that contradicts the verified one** adds the junk reason "claim mismatch".
- **Unverified tier:** keys with claims but no metadata yet (dump titles, dead swarms, Nostr events) live in `unverified_items(id, network, key, source_id, claims BLOB, first_at, last_at)`, not in `torrents`, so the verified corpus stays clean.
  - They're indexed with `verified:no`, **hidden from search by default**, shown with a "Show unverified" toggle and an "Unverified" badge.
  - They're queued for low-priority verification fetches, and promoted when metadata arrives.
- **One id space across networks:** all networks allocate ids from a single monotonic sequence, so hot columns, the search index and the percolator watermark (§7/§8) work unchanged.
  - SQLite's `AUTOINCREMENT` sequence is per table, so the shared sequence is an explicit allocator: a one-row `id_seq` table, advanced inside the writer's transaction.
  - Every item table inserts explicit ids from it.
  - An unverified item **keeps its id** when it's promoted to `torrents`, so index documents, hot-column slots and saved-search hits stay valid.
- **Budgets scale with the corpus, not the source count.** Importers can multiply the corpus (MagnetDB alone is 28.6M+ torrents), so the §3 size and RSS budgets are per torrent at a given corpus size.
  - Hot-column arrays are sized by the highest id; they're sparse files, and only pages for live ids are touched.
  - The settings UI shows the projected size before an importer runs (§10.10).
  - Unverified items with no claims worth keeping (bare dead hashes from a dump) are kept only as a capped verification queue, not as rows.
- **Rollups:** the Insights rollups gain `source`, `network` and (with remote workers, §19) `worker` dimensions (§7, §10.9).
- **Worker provenance:** `torrents.worker` (u16, the worker that processed it; 0 = the coordinator's local worker) enables purge-by-worker and quarantine (§19.4).

### 18.6 Network tiers
Every item has a `network` field: `bt` (clearnet BitTorrent), `bt-i2p`, `ed2k`, `ipfs`, `usenet`. **Adult** isn't a network; it's a **media category** (§20.9), hidden unless "Show adult content" is on.
- **Search** gets a Network facet (default: `bt` only) and `network:`, `source:`, `verified:` and `official:` query fields.
- **Each tier** has its own link format and client rules:
  - I2P magnets go only to I2P-capable clients (BiglyBT, I2PSnark, qBittorrent's I2P mode);
  - `ed2k://` links go to aMule/eMule;
  - `ipfs://` CIDs come with an optional gateway link and a warning;
  - `usenet` results are NZB links sent to SABnzbd/NZBGet.
- **One-click purge per tier.**
- **I2P (v1.1):**
  - An **i2pd companion** (§18.10: a separate container on Docker/Unraid, a managed process on Windows/Linux), reached only via SAMv3 on an internal network or localhost.
  - Hidden mode or near-zero transit bandwidth, so we don't act as a relay.
  - The I2PSnark-style DHT is crawled over I2P datagrams, and metadata is fetched over SAM streaming.
  - Adult content is excluded by default on this tier.
- **eD2k/Kad (v1.2):**
  - A Kad DHT node harvests **keyword→file publications** (so names come for free) and source records.
  - Results are ed2k file entries (MD4 hash, name, size, source count).
  - **Cross-network linking:** files whose `ed2k` hash appears in a torrent's per-file hashes (§6) are linked to that torrent.
  - **Shared-file browsing (opt-in):** eD2k clients that allow it answer a "view shared files" request with their whole shared list, often a source of rare files. **Only the files are kept; who shared them is discarded** (§18.7). Asking reveals our presence to that peer, which is covered by the Overlay consent.
- **IPFS (v1.3):**
  - Passive Amino DHT server nodes record `ADD_PROVIDER`/`GET_PROVIDERS`.
  - The root block is fetched over Bitswap (client-only, never re-provided or cached) and classified as directory, file root or chunk; chunks are dropped.
  - Directories are walked with depth/size caps into our file-tree format, so composition, `file:` queries and ambiguity resolution all work.
  - IPNI ingestion is optional: advertisement chains over HTTP, plus **live** announcements on the `/indexer/ingest/mainnet` gossipsub topic.
  - **A phishing/malware classifier is mandatory** (HTML with login forms, wallet-drainer patterns), and IPFS content is **never rendered in-app**.

### 18.7 Safety, legal and privacy rules
- **Universal and non-negotiable:**
  - The **CSAM hash and pattern blocklist** runs on every source, importer and network tier before storage, and **can't be disabled**.
  - Metadata only; content is never downloaded, except through the separately consented micro-piece prober (§6).
  - Every external connection goes through the plugin's egress setting.
- **Consent classes:**

| Class | Applies to | Enabling requires |
|---|---|---|
| None | Mainline DHT, Internet Archive, Academic/official lists, BEP 48, Lemmy | a toggle |
| External | public web services (Nyaa, Nostr, torrent cache, Wikidata, Sukebei, …) | a toggle + the endpoint list shown |
| Account | Prowlarr/Jackett (incl. Usenet), private-tracker IRC announces, your download clients, debrid, keyed APIs (TMDB, IGDB, Discogs) | credentials (encrypted at rest, never exported); results local-only |
| Restricted | High-risk content sources (~~Anna's Archive/LibGen~~ *superseded 2026-11-04, owner §2.38: no Anna's Archive or LibGen plugins*); tracker-announce peer finding (it lists our IP in swarms) | a consent screen explaining the legal exposure; VPN strongly advised |
| Overlay | I2P, eD2k/Kad, IPFS | a consent screen + VPN recommendation; isolated tier; one-click purge |

- **No profiles of people.** Peer IPs and IDs are used only briefly, to fetch metadata or count a swarm, and are **never stored alongside what they share**. The one exception is the opt-in, time-limited **Peer activity** log kind (§12.1, owner's decision §2.11), which writes only to the local log file and live log.
  - The index holds facts about content, never "this IP has these files". Swarm statistics stay aggregate counts.
  - That keeps Lodestar from becoming a surveillance tool, matters legally (IP addresses are personal data under GDPR and similar laws), and limits the damage if an instance's data leaks.
  - It applies to every network, including eD2k shared-file browsing.
- **Private-source isolation:** items found only through private-tracker indexers or Usenet accounts (Prowlarr), private-tracker IRC announces, or your own download clients are flagged `private_source`. They're **never** served over Torznab or Stremio, included in exports, or sent into public peer finding (DHT `get_peers`, public tracker announces or PEX), because tracker rules typically forbid redistribution and a public lookup would leak the hash (BEP 27). Their metadata comes only from the private source itself.
- **Politeness:** manifest caps, robots/ToS checks recorded in each plugin's docs, exponential back-off on errors, and a visible "blocked by source" state rather than retry storms.

### 18.8 UI and Insights
- **Settings → Sources** (a new primary settings section; it absorbs the plugin and enrichment settings):
  - Grouped by kind. Each row shows the toggle, a status pill (running / paused / scheduled / error, as icon + text), 24-hour yield and **unique finds** with a sparkline, risk/consent badges, priority, agents (with their unit and predicted resource use), schedule, egress, and **Purge**.
  - **Global Auto-balance** toggle with per-source pinning.
  - **Importers** open a Jobs view with progress, pause/resume and ETA.
  - **Consent dialogs** follow §18.7.
- **Search:** Network, Source, Verified and Official facets; provenance on the detail drawer ("Found by: DHT · Nyaa · Rutracker dump", claim-vs-verified differences).
- **Insights:**
  - The Discover stage gains a **per-source breakdown**: funnel, yield/hour, **unique finds** (the rarity signal), cost (requests, bandwidth, CPU), and auto-balance events.
  - Each overlay tier gets its own segment.
  - A new **"Sources" detail page** ranks sources by marginal utility, the same number auto-balance uses.

### 18.9 Verification
- **Plugin contract tests:** run each plugin against a fake `SourceCtx` and recorded fixtures; check that it honours cancellation, budgets and caps.
- **Scheduler property tests:**
  - shares stay within ε of their weights over time;
  - hard caps and min shares hold under any setting;
  - no enabled source is starved;
  - user-interest fetches are prioritised;
  - auto-balance never violates bounds or oscillates under steady load.
- **Politeness tests:** per-host limits, back-off, schedule windows.
- **Provenance and purge tests:** the bitset is correct; purge removes only a source's unique items and its claims; the rollups stay reconciled after a purge.
- **Safety tests:**
  - a blocklisted fixture hash injected through *every* plugin kind and network is dropped before storage;
  - `private_source` items never appear in Torznab, Stremio or export output, and their hashes never reach a DHT lookup, a public tracker or PEX;
  - unverified items are hidden by default;
  - consent gating can't be bypassed through the API.
- **Companion tests (§18.10):** an install whose checksum or signature doesn't match is refused; companions bind to localhost or the internal network only; companion traffic follows the configured egress and kill-switch; a missing companion puts its dependent plugins in a "Needs setup" state rather than failing; managed-container mode can only create or remove containers on the catalogue list.
- **No-profiles test:** no table or log line stores a peer address together with content keys (schema check plus a log scan in the e2e suite); eD2k shared-file browsing stores files without the sharer.
- **Overhead benchmark:** with all v0.6 sources enabled, the §3 search and ingest budgets still hold.

### 18.10 Companion manager
Lodestar is the **central directory for every source**. When a source or a download needs another program (an overlay router, an indexer manager, a download client), Lodestar **installs or detects it, configures it, and supervises it**. How it installs depends on the platform.

| Companion | Needed for | Release |
|---|---|---|
| **qBittorrent (nox)** | Downloading BitTorrent results; newer versions also have experimental I2P support, so one client may cover both | v0.6 |
| **Prowlarr** (+ optional FlareSolverr) | The Prowlarr source plugin (public and private indexers, Usenet) | v0.6 |
| **gluetun** (containers) / embedded WireGuard (native, §5) | Routing companion traffic through your VPN | v0.6 |
| **SABnzbd or NZBGet** | Downloading `usenet` results | v0.7 |
| **i2pd** | The I2P tier: crawling and I2P downloads | v1.1 |
| **aMule (daemon)** | Downloading eD2k results. The Kad crawler is built into Lodestar; aMule is only for downloads | v1.2 |
| **Kubo** (optional) | Fetching IPFS content locally instead of through a gateway | v1.3 |

- **Native (Windows, bare-metal Linux): fully managed.**
  - Lodestar downloads the companion, verifies it, installs it (per-user or as a service), generates random credentials, configures it through its API, and **supervises** it as a child process: start/stop/restart, logs, health checks, resource limits (Windows Job Objects; cgroups where available).
  - **Signed companion catalogue:** published with each Lodestar release. It pins versions, download URLs per platform/architecture, SHA-256 hashes and upstream signatures where they exist, plus licence and default-config templates. **Nothing runs unless its checksum matches.**
  - **Every install needs your confirmation.** Updates are pinned and you're notified; nothing auto-updates without verification. Uninstall is clean.
  - **Licensing:** companions are downloaded on demand, never bundled into Lodestar's binary or installer, so GPL programs (qBittorrent, aMule) stay separate.
- **Docker / Unraid: guided, not self-installed by default.**
  - A container that creates other containers needs the Docker socket, which is **effectively root on the host**, and Unraid has no supported API for installing apps from inside a container.
  - **Docker:** one click generates the companion's `docker-compose` service (network, ports, `network_mode: service:gluetun` for VPN routing) for you to apply. **Unraid:** one click opens the companion's Community Applications template with every field pre-filled.
  - **Advanced, off by default:** a "managed containers" mode through a **restricted Docker socket proxy** that can only create and remove containers on the catalogue list, with a clear warning.
- **Auto-detection and auto-configuration on every platform.** However a companion was installed, Lodestar finds it (known ports, container names, or a URL you enter), then configures it through its API (credentials, categories, save paths, interface binding) and keeps checking its health.
- **Rules:**
  - **Companions run with the least privilege:** a separate low-privilege process or container, bound to localhost or the internal network. Only the P2P ports they need are exposed.
  - **Companion traffic follows your egress settings where Lodestar runs the companion:** on a native install it binds qBittorrent to the crawl interface, and doesn't start a companion that can't be bound. `service:gluetun` routes it in containers. The kill-switch covers the companions Lodestar runs. A companion you run yourself is never rebound, and its row says it doesn't follow (`docs/decisions/2026-12-04-X-vpn-companions-r2.md`).
  - **Lodestar stays a metadata index.** Downloads happen in the client you choose, at your request.
  - **A missing companion never breaks Lodestar.** Dependent plugins show "Needs i2pd · Set up" instead of failing.
- **UI:**
  - **Settings → Companions:** installed and detected companions with health, version, logs, update notices, and Set up / Remove.
  - The first-run wizard gains an optional **"Download client"** step (recommended: qBittorrent).
  - Each source on Settings → Sources shows its dependencies and their state.

## 19. Distributed workers (remote clients)

One Lodestar instance is the **coordinator**: it owns the database, the search index, the UI and the API. Any number of **workers** on other machines add crawling, fetching and processing capacity. A worker is the same `lodestar` binary started in worker mode. It has no database, no index and no UI, and it **dials out** to the coordinator, so workers behind NAT need no inbound ports apart from their own P2P ports. This replaces the earlier "split roles" idea (§14, v1.x).

### 19.1 What scales out, and what doesn't
| Work | Where it runs | Why more machines help |
|---|---|---|
| **DHT harvesting** | workers (+ coordinator) | **BEP 42 ties node ids to the external IP: only 8 id prefixes per address** (`dht::secure_id`). Passive harvesting sees only the traffic routed to our ids, so **every extra public IP widens keyspace coverage**. Each IP also gets its own per-IP limits. |
| **Metadata fetch** (peer wire, MSE) | workers | More sockets, more source IPs (fewer per-IP refusals), and each machine's own router/conntrack budget |
| **Processing:** parse the info dict, derive fields, build the compressed file-tree blob, classify, release-name parse, junk score, DAT/srrDB matching | workers | CPU-bound and independent per torrent; it scales linearly |
| **Shardable plugins** (importer chunks, BEP 48 per tracker, Prowlarr per indexer) | workers | Parallel parsing and polling |
| **Overlay crawlers** (I2P, Kad, IPFS) and their companions | the worker that hosts the companion | Can sit on a VPN box or a different network |
| **Writer, search index, Insights rollups, UI/API** | coordinator only | One source of truth. The ingest ceiling is a budget (§3), not a scaling target |
| **Politeness-capped sources** (trackers, HTTP feeds) | anywhere, but caps are **global** | More workers never multiply a source's request rate |

**Honest limits:**
- Workers behind the **same home router share its NAT/conntrack table and its public IP**. Several workers on one LAN add CPU and sockets, but not DHT coverage or router headroom. Put workers on **different networks or VPN exits** for crawl gains.
- DHT yield is bounded by real network activity, so returns diminish after a handful of IPs. Insights (§19.7) shows the marginal gain per worker so you can tell when another one stops helping.

### 19.2 Topology and protocol
- **Connection:**
  - Each worker holds one long-lived connection to the coordinator's **cluster port** (default `8091/tcp`): WebSocket over TLS with **mutual TLS**, frames in `postcard`, batches zstd-compressed.
  - The UI and API port stays LAN-private. Only the cluster port may be exposed, ideally over a private overlay (Tailscale/WireGuard).
- **Messages:**

| From → to | Message | Purpose |
|---|---|---|
| W → C | `Hello` | protocol version, capabilities (cores, RAM, external IPs, companions present, egress), worker id |
| C → W | `Assign` | plugins to run with their config, budgets/intensity, keyspace shard, sealed credentials for assigned account plugins |
| C → W | `HaveSnapshot` / `HaveDelta` | the replicated have-filter (§19.3), the shared zstd dictionary version, the blocklist version |
| W → C | `Claim` | batched new keys (≤ 512 or every 250 ms) with source, strategy, peer hints and discovery time |
| C → W | `Grant` / `Deny` | leases with a **fencing token** and TTL; denials say "stored" or "held elsewhere" |
| W → C | `Results` | processed torrents (§19.4), idempotent per batch id |
| W → C | `Outcome` | the terminal funnel outcome per leased key (peer found / fetched / lost + reason) |
| W → C | `Counters` | rollup deltas (harvest by strategy, failures, latency buckets) tagged with the worker id |
| C ↔ W | `Heartbeat` | every 5 s: stats, clock offset, lease renewals, politeness tokens |
| C → W | `Drain` / `Stop` / `Update` | graceful drain, revoke, a signed update offer |

- **The coordinator runs a built-in local worker through the same interfaces,** over in-process channels instead of the network. A single machine behaves exactly as before, and there's **one code path** for local and remote work.

### 19.3 De-duplication and leases (exactly-once accounting)
- **Two-level de-duplication:**
  1. **Have-filter, replicated.** Each worker keeps a copy of the coordinator's have Bloom filter (§7 pipeline: 10 bits per hash, about 12.5 MB per 10M torrents). It gets a snapshot on join, then streamed inserts. A rebuild sends a fresh snapshot. Stored keys are dropped locally, with no round trip; a false positive just goes the rediscovery path as it does today.
  2. **Fleet-wide in-flight leases.** New keys are **claimed** in batches. The coordinator checks its authoritative in-flight table and the store, then grants each key to exactly one worker.
     - A key already held elsewhere is denied. The coordinator merges the second source's bit into the lease and **relays the peer hints in memory** to the holder (never stored, §18.7).
- **Accounting:**
  - **"Harvested" is counted by the coordinator at grant time,** once per key across the whole fleet, so "new to us" stays globally true and cohort conservation (§10.9.3) holds.
  - The **holder reports the terminal outcome exactly once.**
  - **Leases** carry a TTL (default 10 min, renewed in heartbeats) and a fencing token. If a worker vanishes, its leases expire and the keys are re-granted, with their cohort, source bits and strategy kept by the coordinator. A late report from the old holder carries a stale token and is ignored, so nothing is counted twice.
  - Outstanding leases are persisted with the coordinator's fetch queue, so they survive restarts.
- **Clock skew:** discovery times are stamped by workers. The coordinator measures each worker's offset from heartbeats and corrects timestamps. A worker more than 60 s off is flagged and asked to fix NTP.

### 19.4 Processing on workers ("prepare, then commit")
- The current writer path splits in two:
  - **Prepare (worker):** verify the info-dict hash (already done during the fetch), parse, run the blocklist pre-check, build the file-tree blob with the shared zstd dictionary, derive fields (composition, payload signature, structural fingerprints), and, from M3, release-name parsing, classification, junk score and DAT/srrDB matching.
  - **Commit (coordinator):** the authoritative blocklist check on the key and every swarm hash, plus name patterns once the §20 rule engine lands, id allocation (`id_seq`), insert, rollups and indexing.
- **What a `Results` record carries:** key and swarm hashes (v1 + truncated v2), the derived row, the compressed file-tree blob, `torrent_extra`, parsed/classified fields, provenance (sources bitset, first source, worker id) and the fencing token. **`pieces` is never sent** (§3), which keeps records to roughly 1–3 KB per torrent instead of 10–60 KB.
- **Trust but verify:**
  - Workers are your machines, authenticated with mTLS.
  - The coordinator still **samples 0.5% of each worker's results for re-verification** by another worker (or the coordinator), which re-fetches the info dict and compares derived fields.
  - A worker whose sample fails is **quarantined**: paused, flagged in the UI, and offered purge-by-worker.
- **Optional later optimization:** building pre-tokenized index documents on workers (Tantivy `PreTokenizedString`) to offload tokenization from the coordinator. Measure before adding it.

### 19.5 Placement and budgets
- **Each plugin manifest gains `distribution`:**

| Value | Examples | Placement |
|---|---|---|
| `everywhere` | metadata fetch, processing, PEX | every worker, within its budget |
| `sharded(keyspace)` | Mainline DHT, Kad, IPFS | each worker gets its own node-id prefixes/regions and BEP 51 traversal ranges, so walks don't overlap |
| `sharded(unit)` | importers (file chunks), BEP 48 (per tracker), Prowlarr (per indexer), Internet Archive (per collection) | units spread across workers |
| `singleton` | Nyaa, Nostr, IRC feeds, Lemmy, your download clients | exactly one active instance, chosen by the coordinator; it fails over if that worker drops |
| `coordinator` | outputs (Torznab, Stremio, export), enrichment caches that need the database | coordinator only |

- **Auto placement by default:** shardable work spreads by capacity, singletons go to the healthiest eligible worker, and overlay plugins go only to workers that have their companion. You can **pin** any plugin to specific workers.
- **Account and private sources** (`private_source`, §18.7) default to the coordinator. You can allow them on chosen workers, and their credentials are sealed per worker. **Restricted and overlay consent applies per worker**, because each machine has its own IP and legal exposure.
- **Budgets:**
  - Each worker has **its own resource budget and intensity preset**, because it has its own NIC, router and CPU. The §18.4 scheduler runs per worker for local resources.
  - **Global resources stay global:** per-host politeness caps (trackers, HTTP sources) come from the coordinator as **token leases** in heartbeats, so the fleet as a whole never exceeds a source's cap.
  - **Writer share** is managed on the coordinator.
- **Backpressure:** if the coordinator's writer falls behind, grants slow down, so workers harvest less and nothing piles up unboundedly anywhere.

### 19.6 Joining, security and lifecycle
- **Joining a worker:**
  1. **Settings → Workers → Add worker** shows a **one-time join token** (15-minute expiry) and ready-to-copy commands:
     - `lodestar worker --join https://coord:8091 --token …`
     - a `docker run` line or compose service
     - an Unraid "Lodestar Worker" template
     - the Windows installer's **"Join an existing Lodestar"** option
  2. The worker creates a key pair and the coordinator signs its certificate (a cluster CA created on first use). Both sides pin each other.
- **Least data:** a worker receives only the have-filter (hash membership), its assignments, sealed credentials for assigned plugins, and leases. It can't query the database, search or UI.
- **Revocation:** **Revoke** invalidates the certificate immediately and returns its leases. **Drain** finishes in-flight leases, then stops.
- **Spool:** while disconnected, a worker keeps harvesting and processing into a **bounded on-disk spool** (default 1 GB or 24 h), then pauses fetching. On reconnect it replays the spool idempotently, by batch id and fencing token.
- **Versions:** the protocol major version must match. The coordinator offers a signed update (§18.10 catalogue mechanism), and workers update after draining.
- **"No profiles of people" (§18.7) applies on workers too:** peer addresses never leave the worker except as transient peer hints relayed in memory.

### 19.7 UI and Insights
- **Settings → Workers:**
  - Each worker shows its status (online / draining / offline / quarantined, as icon + text), external IP and egress, version, uptime, CPU/RAM, assigned plugins and shards, throughput (claimed / fetched / processed per minute), spool size, clock offset and lease count.
  - Actions: Add worker, Drain, Pause, Update, Revoke, Purge data from this worker, edit budget/intensity, and placement pins.
- **Top bar:** the status pill shows the fleet ("Crawling · 3 workers · 4.2k/h").
- **Insights:**
  - The rollups gain a `worker` dimension. The Discover and Fetch stage pages break down by worker.
  - A **"Marginal gain"** view shows how much each worker adds (new keys per hour that no other worker would have seen), to guide where to add the next one.
- **Settings → Sources** shows each plugin's placement (Auto / pinned) and which workers are running it.

### 19.8 Budgets and verification
- **Budgets** (added to §3):
  - **Coordinator ingest** of at least **1,000 new verified torrents/s sustained** (commit + index), benchmark-gated.
  - Worker steady-state **RSS ≤ 256 MB** at defaults.
    - A worker's crawler switches have defaults of their own, all off: a change of the main process's defaults doesn't reach a worker (`docs/decisions/2026-12-29-X-worker-switches.md`).
  - Results ≤ 3 KB per torrent on the wire (median).
  - Grant latency p95 < 50 ms on a LAN.
- **Tests:**
  - **Multi-worker integration test** on the in-process DHT test network: a coordinator plus N workers.
  - **Exactly-once:** no key is fetched by two workers outside a lease expiry, and the funnel reconciles (harvested = Σ terminal outcomes + in flight) after worker kills, network partitions and coordinator restarts.
  - **Fencing:** stale-token outcomes and results are ignored.
  - **Global politeness:** fleet-wide request rates per host stay under each manifest cap.
  - **Placement:** singleton failover happens within one heartbeat timeout; overlay plugins never land on workers without their companion.
  - **Security:** revocation stops a worker within one heartbeat; a worker can't reach anything but the cluster protocol; join tokens are single-use and expire.
  - **Re-verification sampling** catches a deliberately corrupted worker.
  - **Spool replay** is idempotent.
  - **Version skew** is rejected cleanly.
  - **Single-machine parity:** with only the built-in local worker, behaviour and benchmarks match the pre-cluster pipeline.

## 20. Content filtering: blocklists, rules and the child-safety core

Filtering must **block exactly what it's meant to block** and **avoid false positives**, and every decision must be **explainable and correctable**. It replaces the M1 hash-only blocklist (config files loaded into a hash set in prepare and commit) with a rule engine. The hash lists become one kind of rule.

### 20.1 Layers and precedence
| Layer | Edited by | Can be disabled? | Purpose |
|---|---|---|---|
| **Child-safety core** | Ships as signed, versioned base rules, **all on by default**. **You can edit every rule**, add your own, and **switch off any rule that isn't locked** (§20.5.3) | **The core as a whole: no.** It runs on every source, network, importer and worker. Its **locked floor** (CS-1a/1b, CS-8a) and CS-0a are always on. Other rules can be switched off individually, and **CSX-5** (your override list, keywords included) overrides any rule that isn't locked | Keep CSAM out of the index |
| **Rule packs** | Curated, signed packs, on by default and reviewed in the wizard (§20.6, owner §2.39) | Yes, per pack and per rule | Malware, lures, fakes, spam, scams, unauthorised-copy patterns |
| **Your rules and exceptions** | You | Yes | Anything else you want blocked, hidden, demoted or flagged, and exceptions to packs and to your own rules |

**Evaluation order:**
1. The locked floor (CS-1a/1b, CS-8a). A match is final.
2. **CSX-5, the override list** (§20.5.5). A match allows the item through every remaining layer.
3. The rest of the core, with its scoped exceptions (CSX-1 to CSX-4).
4. Your exceptions.
5. Your rules.
6. Packs.

### 20.2 A rule is a saved query plus an action
- **Rules use the search query language and visual builder (§8, §10.4)**, so anything searchable is blockable. A few filter-only fields are added:
  - every swarm hash (v1 + truncated v2);
  - file paths, extensions and names;
  - release group and publisher (e.g. a Nostr pubkey);
  - source and network;
  - tracker;
  - media category and subtype;
  - size and file count;
  - payload signature (`sig:`, catches identical payloads under any name);
  - junk reasons.
- **Live preview before saving:** shows exactly what the rule would hit in the current index and in a sample of the last 24 hours of ingest (and, for drop rules, in recent tombstones), with counts by media category. False positives show up before anything happens.
- **"Block this…"** on any result or the detail drawer suggests the **narrowest** rule first: this hash → this payload signature → this uploader/group → a phrase from the name. Broad keyword rules are never the default.
- **Scope:** global, or per network, source or media category.

### 20.3 Graduated actions, reversible by design
| Action | Effect | Reversible |
|---|---|---|
| `flag` | badge + review queue | instantly |
| `demote` | ranking penalty | instantly |
| `hide` | stored but hidden from search; "N hidden by filters · Show" with the reason | instantly |
| `quarantine` | the item is held out of the index; only the hash, rule id and a **sealed** (encrypted-at-rest) name are kept, auto-purged after 30 days unless released. An **adult hold** (held by the Adult-only core only because your correction or classification rule made it Adult, §20.9) becomes a **tombstone** at the purge: the name goes, the hash and rule id stay, and the hash is still refused (owner, 2026-10-22) | release re-fetches and processes it normally; releasing an adult hold warns that the refetch is judged as detection classifies it, so the Adult-only checks may not see it again. The review queue and "Reveal name" say when the text came from a source's listing (X-claim-origin-shown) |
| `drop` | never stored; a **tombstone** (hash + rule id) prevents re-fetch loops | removing or narrowing the rule **re-queues its tombstones** for fetching. A drop by the floor's payload signature (CS-8a) records which signature it was, so taking a confirmation back can release it (§20.5.2) |

- **Shadow mode:** a new rule can log matches only, for a chosen number of days, before it acts.
- **Retroactive re-evaluation:** when rules change, a throttled background job re-applies `flag`/`demote`/`hide` to the existing index (via index queries) and re-queues affected tombstones.

### 20.4 Matching that resists evasion without catching innocent names
- **Normalization** (shared with the search tokenizer): Unicode NFKC, case and diacritic folding, look-alike characters mapped to one form (UTS #39 confusables skeleton), common letter-for-number swaps, separator collapsing (`a.b.c`, `a_b_c`), zero-width characters removed.
  - **Other ways to read a word** (X-filter04-08-fix): its look-alike characters as the ASCII they're drawn like (UTS #39's table, generated into `normalize/confusables.rs`), and the digits in it as letters. A word spelled out letter by letter is read so too (X-filter19-fix). They're **evidence for the child-safety core only:** they can add to what the first reading finds, never take away from it, and your rules, packs, exceptions and search don't read them.
- **Precision tools:**
  - **word boundaries by default;**
  - **N-of-M** term combinations within a window;
  - **`unless` clauses** (context exceptions such as `type:book`, `year:<1990`, or a TMDB/MusicBrainz match);
  - **category gating;**
  - **file-structure evidence;**
  - optional **weighted scoring**, where independent signals add up and the action fires only above a threshold.
- **Explainability:** every hit records the rule, its version and the evidence that fired (which terms, fields and weights).
- **Test cases per rule:** "must match" and "must not match" examples run on every edit and on every pack update. False-positive reports become must-not-match cases automatically, stored as **hashed normalized tokens** (never the torrent's name, §20.11).
- **Performance:**
  - All active rules compile into: a hash set (exact hashes and signatures), **one Aho-Corasick automaton** over normalized literals, a linear-time `RegexSet`, and numeric predicates.
  - Target: **< 50 µs per torrent at 10,000 rules.**
  - Rules run in **prepare** (worker side, §19.4), and **commit** re-checks authoritatively. Results carry the rule-set version, and a version mismatch is re-evaluated at commit.

### 20.5 The child-safety core: always on, editable, with a locked floor
The core is **on by default**. Its **locked floor** (CS-1a/1b, CS-8a) is always on and can't be removed. **Every other core rule is editable and can be switched off** (owner's decision), except CS-0a, which is locked too (§20.5.1). The owner's **CSX-5 override list** (including keywords) overrides any core rule that isn't locked. Every change is impact-previewed (§20.10); every change that weakens protection shows an effect warning and needs your password (§20.11).

#### 20.5.1 Core sub-rules
Term lists (`@cs/…`) ship only as **hashed, normalized tokens**, so no indicative text exists in the repo or binary. They're sourced from published child-protection and safeguarding guidance. The well-known keyword lists (e.g. the IWF's) are member-only, so the first lists are small and deliberately conservative.
- **`@cs/sexual`:** explicit sexual-act and nudity vocabulary (the same general vocabulary the Adult detector uses).
- **`@cs/child_roles`:** words for children and infants, school grades and levels, and minor family roles.
- **`@cs/codes`:** abbreviations and code words used specifically to label abuse material. Only terms with no legitimate use are included.

| Sub-rule | Matches | Default action | False-positive risk | Floor |
|---|---|---|---|:-:|
| **CS-1a** | Exact info hash (every v1/v2 form) in **your** CS-1 list (§20.5.2) | drop | ~none | 🔒 |
| **CS-1b** | Exact hash in a vetted or imported list you add | drop | ~none | 🔒 |
| **CS-2a** | A number 1–17 + an age marker ("yo", "y/o", "years old", "age N") within 8 tokens of a `@cs/sexual` term, in the name or a file name | quarantine | very low | |
| **CS-2b** | CS-2a with written-out numbers and other languages | quarantine | very low | |
| **CS-2c** | Age ranges entirely under 18 + a `@cs/sexual` term | quarantine | low | |
| **CS-3a** | A `@cs/codes` term in the name | quarantine | low | |
| **CS-3b** | A `@cs/codes` term in file or folder names | quarantine | low | |
| **CS-4a** | A `@cs/child_roles` term + a `@cs/sexual` term within 8 tokens | quarantine | medium | |
| **CS-4b** | CS-4a across the title + the top-level folder | quarantine | medium | |
| **CS-5a** | Inside **Adult**: any `@cs/child_roles` term + a sexual term, window 12 | quarantine | **high** (legal role-play marketing) | |
| **CS-5b** | Inside **Adult**: CS-2 with a looser window | quarantine | low | |
| **CS-6a** | CS-2/3/4 applied to file names, summed across files with a cap | quarantine | medium | |
| **CS-7a** | Sequential image/video sets + any CS-2/CS-4 signal at half threshold | quarantine | medium | |
| **CS-8a** | Same payload signature as an item in your CS-1 list (catches renamed reposts). It applies only when the payload is specific: ≥ 50 MB, or ≥ 2 files of distinctive sizes | drop | ~none | 🔒 |
| **CS-9a** | New items from a publisher or source behind a CS-1 item → quarantined for review | quarantine | low | |
| **CS-0a** | The torrent is too large to judge within the core's work budget (§20.8) | quarantine | ~none | 🔒 |

**As built (first slice, `crates/filter`):**
- **Implemented:** CS-1a/1b, CS-8a, CS-2a, CS-3a/3b, CS-4a and CS-5a/5b, plus CSX-2 (name evidence only, outside Adult), CSX-3 and CSX-4.
- **Matching:** normalized tokens are hashed with a stable 64-bit hash (FNV-1a with a domain prefix, MurmurHash3 finisher). All term lists compile into one map, so each token costs one lookup.
- **Speed:** about 9 µs per torrent on the core alone on the CI runner (11–16 µs on the build VM), over a varied set averaging 15 files (§20.8 has the budget gate). Each word's tokens are planned once and replayed when the word repeats, as words do across file names. The plans are cached per thread, keyed by the exact word, and a property test holds the tokenizer to the earlier one token for token, since stored fixtures and shipped lists are hashes of its tokens.
- **Shipped lists:** `@cs/sexual` and `@cs/child_roles` ship as hash lists. `@cs/codes` ships **empty**: code terms come only from lists you import.
- **Fixtures:** the core's must-match fixtures are hashed token streams built from the shipped sets, so no indicative text exists anywhere.
- **Payload signatures:** CS-8a counts a payload as specific at ≥ 50 MB, or with ≥ 2 files whose sizes are ≥ 64 KiB and not multiples of 64 KiB.

**As built (X-filter01-fix, CS-0a):**
- **Read whole:** the core reads a torrent's name and every file path, padding files' included, in both readings (§20.4), within a work budget the tokenizer meters as it reads: 9,000,000 units of about a nanosecond each on the reference runner, so the core's time to judge one at the budget, whatever its text, is held under 15 ms on the reference runner, with up to 12 ms measured across every input shape (`budget_worst_case` in `crates/filter/tests/props.rs`; `docs/decisions/2026-11-14-X-filter-budget-fix.md`). Nine thousand files with paths of up to 120 bytes built from repeated words, or a 4 KB name, are judged in any script; a collection whose file names vary fits 2,400 to 6,600 files depending on the script.
- **Held, not judged in part:** a torrent past the budget is quarantined under CS-0a before any other layer reads it. CS-0a is locked (`docs/owner-decisions.md` §2.70): it can't be switched off, takes no exception, no CSX-5 entry or *Always allow* passes it, and its hold never expires. Releasing one from the review queue needs the effect warning and the admin password every time; the torrent is judged again when it's next seen.
- **Your rules and the packs** still read up to 1,000 files (`MATCH_FILES`).
- **Re-judged after a core change** (X-filter01-rejudge): the core has a version (`CORE_VERSION`), and the store records the one its torrents were judged by. When the core's is newer, the writer judges every stored torrent again, first after start, in bounded batches that resume after a restart: in two phases behind the one marker, first the torrents the earlier core may have judged differently (and any that won't read), then every other. Torrents stay visible until the pass reaches them. What the core holds is held as at ingest, and a torrent that can't be judged, including one whose file list is bigger than the core reads, is held under CS-0a. A store judged by today's core needs no pass; one marked by a newer core (a downgrade) has its marker lowered to today's, and only what was stored above its high-water id is judged again. Only stored torrents are read, so a CS-0a hold is never judged again from its sealed name.
- **A kept hold ranks just under the floor** (X-filter01-rejudge): no quarantine write and no rollback merge replaces a CS-0a hold with any rule's but the floor's, so only its own release, or the floor, lifts it.

**Floor (owner's decision): the minimal floor**, i.e. CS-1a, CS-1b and CS-8a. These contain only torrents **you** confirmed or deliberately imported, plus their exact reposts, so locking them costs nothing in false positives. Every pattern sub-rule (CS-2 to CS-7, CS-9) is **on by default and can be switched off** (§20.5.3), because heuristic pattern matches carry false-positive risks such as ambiguous wording and legal adult role-play marketing.

#### 20.5.2 Where CS-1 hashes come from
CS-1 is an **exact-match block on specific torrents, and every entry comes from you.** Lodestar ships **no** third-party list.
1. **Confirm in the review queue:** a pattern sub-rule quarantined a torrent and you confirmed it. Its hashes go into CS-1, its payload signature becomes a CS-8 key, and the sealed name is deleted.
2. **"Report as child-abuse material"** on any result or detail view, for things no rule caught: the torrent is removed from the index at once, its stored name and file list are deleted, and its hashes and signature are added.
3. **Import a hash list** you deliberately chose.
- **There's no public CSAM list keyed by torrent info hashes.** The vetted lists (NCMEC, IWF, INHOPE members) cover image/video file hashes (PhotoDNA, MD5/SHA-1) and URLs, and are available only to accredited organisations. They can only match the rare torrents that embed per-file `md5sum`/`sha1` keys, and BitTorrent v2's per-file hashes are computed differently.
- **Confirmed hashes are never crowdsourced** between Lodestar users. The review screen offers a manual **"Report to a hotline"** link that opens your country's INHOPE/NCMEC/IWF reporting page. Nothing is reported automatically.
- **What confirming says first** (X-filter17-fix): the dialog says that every torrent with the same file sizes is refused and removed from then on and that a harmless one can have them, with the number of files, their total size and how many stored torrents share them. The dialog doesn't wait for that count.
- **Undoing** (X-filter17-fix): Settings → Filters & Safety lists, by hash, the torrents you confirmed or reported. Taking one back shows an effect warning and needs your password.
  - It removes the entry, and its payload signature unless another entry gives it too. An entry that a file or an import gives too stays as the import's.
  - What was dropped only for that signature can be fetched again, and every rule judges it afresh. Nothing deleted is put back.
  - A drop by any other rule, list or entry stays, and so does one that another signature on the floor also matched. The hold the torrent had in the review queue isn't restored.
  - A drop from before causes were recorded is released once no signature is left on the floor, or by its hash.
- **Scope:** CS-1 is only for child-abuse material. Anything else you want blocked goes through *Block this…* into your own rules (layer 3).

#### 20.5.3 Switches and membership: which core rules are active
- **Every core rule is on by default.**
- **Locked floor (CS-1a/1b, CS-8a): always on.** Shown with a lock and an explanation. It can be edited (e.g. removing a mistaken CS-1 entry) but never switched off.
- **Every other core rule has an on/off switch** (CS-2a to CS-7a, CS-9a, and any rule you promoted).
  - **Switching one off** shows the impact preview (§20.10): what that rule alone caught in the last 30 days, what's in its quarantine now (which would be released and processed normally), and the projected daily rate. It then shows a plain-language effect warning (§20.11) and your password.
  - A switched-off rule **stays in the core list**: signed updates still apply to it, and you can switch it back on any time. Switching it back on re-evaluates recent ingest and the index (§20.3).
  - **Optional reminder:** "Review this switched-off rule in N days".
- **Promote** any pack rule or your own rule into the core. It needs a must-match fixture and a protective action (`quarantine`/`drop`), and it's on by default with the same switch.
- **Updates respect your choices:** a rule you switched off stays off when its signed base changes (you're notified of the change). New core rules from updates arrive **on**, with a notice so you can review them.
- **UI:** Filters & Safety → **Core** lists every core rule with its switch, catches over 7 and 30 days, false-positive reports and status (on / off / modified / locked).

#### 20.5.4 Built-in exceptions (CSX-1 to CSX-4): cancelling specific evidence
An exception **cancels specific evidence for specific rules**. It never switches a rule off, so a disguised name can't use it as a free pass.

| Exception | Cancels | Only if | Can never cancel |
|---|---|---|---|
| **CSX-1** Mainstream match | ambiguous **title** evidence (CS-2/CS-4 terms that are part of the matched work's title) | a confident TMDB/TVDB/MusicBrainz/OpenLibrary match **and** a payload consistent with that work (file kinds and sizes, years and episodes agree) | the floor, CS-3, and file-name evidence that isn't part of the title |
| **CSX-2** Educational / medical | the same ambiguous terms | context terms (sex education, puberty, health class, paediatrics, safeguarding, documentary) + a non-adult category + no explicit-content file structure | the floor, CS-3 |
| **CSX-3** Age ratings | "PEGI 12", "ESRB T", "Rated T for Teen", "CERO B" (ratings, not ages) | always | nothing else |
| **CSX-4** Legal adult ages | 18/19, "18+", "18 years" are never minor ages | always | nothing else |

Plain-text must-not-match fixtures ship with them: *Sex Education S02E03 – The School Trip*, *Teen Titans Go!*, *Halo 3 [PEGI 16]*, *Lolita (1962)*, *Coming of Age (documentary)*.

#### 20.5.5 CSX-5: the override list (editable; overrides every filter)
**CSX-5 is your editable list of things that are always allowed. It overrides every filter: packs, your rules and the child-safety core.** It's the one exception to the floor (see below). **Owner's decision:** pattern entries override everything, with a mandatory impact preview.
- **Entry types:** an exact torrent (info hash), a **keyword or phrase**, or **any pattern or query** (uploader, release group, publisher, source, title, TMDB id, or any search-language query).
- **Two strengths per entry** (owner's decision: full override is the default):

| Strength | Effect on matching items | Use for |
|---|---|---|
| **Override** (default) | bypasses **every core rule that isn't locked** (the floor and CS-0a are), plus packs and your rules | items you've decided are always fine, whatever else they contain |
| **Neutralize term** (keyword entries only) | the keyword **stops counting as evidence** in every non-floor core rule and pack rule; all **other** evidence in the torrent still counts | a word that's legitimate in a known context but shouldn't decide anything on its own |

- **Example: "jailbait"** (also the title of a legal adult film series).
  - **Override:** every torrent with "jailbait" in its name or files skips every non-floor core rule, **including** one whose files carry an explicit under-18 age or a code term.
  - **Neutralize term:** the series is no longer caught *because of the word*, but a torrent that also carries an explicit minor age or a code term is still quarantined.
  - **The impact preview shows both strengths side by side** (items released now, quarantine, tombstones, 30-day replay, projected per day), and the editor lets you switch between them before saving.
  - The entry can be **scoped** too, e.g. `jailbait type:adult studio:"…"`.
- **Before saving, the impact preview (§20.10) is mandatory.** It shows, by layer, rule and category, everything the entry would release:
  - items in the current index (hidden and demoted);
  - **quarantined** items;
  - **tombstones** (dropped items it would re-fetch);
  - a **30-day replay** of every filter decision, as items per day it would have let through;
  - a sample of the last 24 hours of ingest.
- **Core-caught items** in the preview are listed by rule with **sealed names**. Each one can be revealed individually, with your password.
- **Warning and password:** every CSX-5 entry shows a **plain-language effect warning** (§20.11) and needs **your password**. When it would release anything the core caught, the warning spells out which protections it bypasses and what else would get through.
- **Shadow first, optionally:** an override can run in **shadow mode** for N days, logging what it *would* have released without releasing anything, so you can watch its real effect before committing.
- **The locked floor isn't overridden:** CSX-5 doesn't release items in CS-1/CS-8 (torrents you confirmed as abuse material). The preview flags those as a **contradiction** with a one-click "Remove from CS-1" (effect warning + password). This keeps your own confirmations from being undone by accident through a broad pattern.
- **Every entry** stores only what it needs to work: the match, its strength (Override / Neutralize term), its scope, when it was added, an optional expiry or review reminder, and a hit count. No author, reason or history is recorded.
- **Exact-torrent entries** match only that torrent's own hashes, never its payload signature, so renamed reposts don't inherit the override.

#### 20.5.6 Guardrails on editing core rules
1. **No delete.** A core rule can be edited, reset to its signed default, or switched off (non-floor rules only, §20.5.3).
2. **Protective actions only** (`quarantine` / `drop`) while a rule is in the core.
3. **Intent fixtures:** an edit that makes any must-match fixture (hashed tokens) stop matching is rejected, with an explanation. Your false-positive examples become must-not-match fixtures, stored hashed.
4. **Breadth check:** an edit releasing more than 25% of a rule's 30-day catches is a **broad edit**. The effect warning says so in plain words ("this edit stops CS-4a from catching about 3 in 4 of what it caught last month") before you enter your password.
5. **Effect warning + password** for every core edit that weakens it (§20.11). Strengthening edits (adding terms, rules or hashes) need neither.
6. **Overrides over signed base rules,** with a diff against the base and rebasing on update. Conflicts are flagged, never dropped.
7. **No audit log** (owner's decision). Undo keeps only the previous rule set, one step back, not a history.

**Default actions:** hash rules drop; pattern rules quarantine (hash + rule id + a **sealed** name, revealed only on an explicit action with your password; no file lists; auto-purged after 30 days unless released or confirmed). An adult hold by CS-5a/5b keeps the 30-day purge of its name but then stays as a tombstone (§20.3, owner, 2026-10-22). **Upstream improvement (opt-in):** "Report false positive" sends the rule id, your override diff and hashed tokens, never names.

**Precision in the curated base:** single ambiguous words never trigger on their own (e.g. "teen", common in legal adult marketing for 18–19-year-olds). Rules need multiple independent indicators, with stricter thresholds inside Adult (§20.9).

### 20.6 Rule packs (built in)
Packs are signed and versioned. **All six are on by default and shown, checked, in the first-run wizard for review; the user can uncheck any pack or rule there or in Settings** (owner, 2026-11-04, §2.39, which supersedes the earlier "off until chosen"). Each ships with its test corpus and changelog, and every rule can be toggled. Packs reuse the M3 junk reasons (`classify::junk`), so the junk score and the packs never disagree.

**`malware`**

| ID | Matches | Action | False-positive guards |
|---|---|---|---|
| MW-1 | `junk:double-extension` (`movie.mp4.exe`) | hide | none needed |
| MW-2 | `junk:executable` (`exe scr pif bat cmd vbs vbe js jse wsf hta ps1 msi lnk jar apk`) in movie/TV/music/video | hide | `unless type:software\|game`, `has:bdmv\|video_ts` (disc PC players), music production packs (VST/samples) |
| MW-3 | Video + an executable named codec / player / setup / install / unlock | hide | same as MW-2 |
| MW-4 | `junk:tiny-video` **and** an executable | drop | the combination only |
| MW-5 | `.scr`/`.pif` anywhere | hide | `unless type:software` with screensaver context |
| MW-6 | Cracked software: a release the parser classifies as software carrying the `Cracked` flag **and** a crack-specific token (crack, cracked, keygen, keymaker, activator, k'ed, pre-activated); `patch` alone, which the lexicon also rates a weak `Cracked` token, never matches, so lawful patches such as `Firefox.120.0.1.Patch` pass | hide | the parser's flag plus the token, never a title that merely contains a word; the software kind is required, so game levels, track titles and film titles with the word aren't matched, and music-production packs and games are excluded by the kind; the release-parser corpus plus lawful patch and update names is its precision set. Owner §2.39 (2026-11-04), added by RP-UC; its own switch, so turning `unauthorised-copy` off doesn't restore cracked software |

**`lures`**

| ID | Matches | Action | False-positive guards |
|---|---|---|---|
| LU-1 | `junk:lure-file` (password file) + `junk:archive-for-media` | hide | scene RAR sets (`.sfv`/`.nfo`, no password file) don't match |
| LU-2 | Only "how to open / visit / download from" files + an archive | demote | not when real media is present |
| LU-3 | `junk:web-shortcut` (`.url`) in media | demote (light) | never hidden; common in legitimate site-tagged releases |
| LU-4 | "Unlock / survey / human verification" files | hide | none needed |

**`fakes`**

| ID | Matches | Action | False-positive guards |
|---|---|---|---|
| FK-1 | `junk:name-mismatch` | hide | `unless` disc images or a scene RAR set |
| FK-2 | `junk:tiny-video` (HD/4K claimed) | flag | `unless` sample, trailer or a short-episode pack |
| FK-3 | Pre-release fake: a source tag dated before the title's digital/disc release (TMDB) | flag | festival/screener tags allowed; 7-day tolerance |
| FK-4 | `junk:empty` / `junk:padding-only` | drop | reversible via tombstones |
| FK-5 | `junk:archive-for-media` | demote | scene RAR sets excluded |

**`spam`**

| ID | Matches | Action | False-positive guards |
|---|---|---|---|
| SP-1 | Site-advert prefixes/suffixes (`www.site.com - Title`, `[site.org]`) | demote (light) + cleaned from the resolved title | never hidden; the site tag is kept as a facet |
| SP-2 | Keyword-stuffed names (many unrelated high-demand titles, or > 300 characters of repeated tokens) | hide | discographies and complete collections excluded through the file structure |
| SP-3 | Flooding: one publisher or source emitting near-duplicate names above a rate | flag → demote | per publisher |
| SP-4 | Clones of hidden spam (a payload signature in common) | inherits | none needed |

**`scams`**

| ID | Matches | Action | False-positive guards |
|---|---|---|---|
| SC-1 | "Free premium / crack / activator" for **online services** (streaming and music premium APKs, "free Robux/V-Bucks", crypto "wallet recovery", "Bitcoin generator") | hide | offline software cracks aren't a scam and aren't matched here; MW-6 covers them (owner §2.39, 2026-11-04) |
| SC-2 | "Generator / hack" for online-game currencies or accounts | hide | single-player trainers and mods excluded |

**`unauthorised-copy`** (owner, 2026-11-04, §2.39; built on the release parser's fields, with the parser's golden corpus as its test set and a lawful-names set that must never be hidden)

| ID | Matches | Action | False-positive guards |
|---|---|---|---|
| UC-1 | Camcorder, telesync, telecine and screener rips of films (`CAM`, `TS`, `TC`, `HDCAM`, `HDTS`, `DVDSCR`, `screener`), which have no lawful public release | hide | a film classification, and the parser's source field. The parser's real rule: a weak source token (`CAM`, `TS`, `TC`, `SCR`) sets the source after the title, in brackets, in all caps when the name isn't mostly capitals (`caps_name`), or directly before a strong marker, so `Nanny Cam 1080p x264-GRP` parses as Cam and `Little Ts 720p` as Telesync. Those names and ones like them are must-not-hide entries in UC-1's precision set, and RP-UC tightens the rule until they pass (for example a strong source marker, or a weak one in brackets or after the year), with precision evidence in its PR |
| UC-2 | Cracked software: a software release carrying the `Cracked` flag **and** a crack-specific token (crack, cracked, keygen, keymaker, activator, k'ed, pre-activated); `patch` alone, which the lexicon also rates a weak `Cracked` token, never matches, so lawful patches such as `Firefox.120.0.1.Patch` pass | hide | the same flag feeds the malware pack as a new `cracked` junk reason and rule (MW-6, added by the same slice), so switching this pack off doesn't restore cracked software while MW-6 is on; a title merely containing the word is not a flag |
| UC-3 | Scene-style film and TV rips: parsed as film or TV, with a disc or web source tag and a release group | hide | items from official sources (Internet Archive, academic lists) exempt; a built-in allow list of public-domain and Creative Commons titles (Big Buck Bunny, Sintel, …); the user's Allow rules |

The pack hides names that follow the conventions of unauthorised copies; it cannot know who holds the rights, and its description in the wizard says so.

**As built (store migration V7, `lodestar_filter` rules, packs and engine):**
- **Engine layers:** precedence follows §20.1. Within the pack layer (packs and subscribed lists) the strongest action wins.
- **Your rules:** a query, an action, an optional `unless`, and shadow mode. They're evaluated in memory with the search tokenizer, so a rule matches what the same search finds. `size:` in a filter query is the exception (`docs/decisions/2026-12-22-X-filter12-fix-c.md`).
- **CSX-5:**
  - entries are exact torrents, keywords (normalized the same way the core normalizes, so evasion doesn't help) or queries, with an optional scope, an expiry and a shadow period;
  - *Neutralize term* takes one word. It removes that word's evidence from the core and from query rules.
- **Exceptions** are per rule, by exact torrents, payload (not for a child-safety rule) or query. The floor takes none. *Always allow* skips your rules and the packs.
- **Packs:** MW-1–6, LU-1–4, FK-1/2/4/5, SP-1/2, SC-1/2 and UC-1–3 are built (MW-6 and UC-1–3 by RP-UC, `docs/decisions/2026-11-05-RP-UC.md`), reading the junk reasons and structure fingerprints. **Packs are on by default** (owner, 2026-11-04, §2.39, superseding "off until chosen"): a fresh store (created on this start, marked `packs.fresh` by the migration from schema version 0) gets an explicit on row for every pack in the build and every rule seeded at its current version at the first pack start; `pack_switches` keeps reading no row as off, so an existing store, an Undo to an older snapshot, or a pack the build didn't know stays off. The first-run wizard shows all of them checked for review; unchecking a pack there goes through the weakening flow inline (effect warning plus the password just set), and per-rule opt-out is in Settings through the filters API. Not yet built:
  - FK-3, which needs TMDB release dates;
  - SP-3, which needs per-publisher rates;
  - SP-4, which needs a signature index of hidden items.
- **Actions on stored torrents:**
  - *Hide*, *demote* and *flag* set flag bits 11–13. They're queryable as `hidden:`, `demoted:` and `flagged:`.
  - The API leaves hidden torrents out of search unless `hidden=true`.
  - Demotion's ranking penalty arrives with the M4 phase-2 re-rank.
  - Shadow decisions are logged as filter hits with action bit `0x80`, and nothing is applied.
- **Speed:** the budget is the owner's, under 50 µs per torrent at 10,000 rules (§1.6.6), and the `filter budget` CI job measures it in release on the CI runner (§20.8).

**Your rules (layer 3)** start empty. The wizard offers presets, all **off**: *Hide CAM/TS/TC*, *Hide sample-only*, *Hide password-protected archives*, *Prefer my languages* (demote others).

### 20.7 Storage, API and UI
- **Tables:**

| Table | Holds |
|---|---|
| `filter_rules` | id, layer, base_id, version, query AST, action, scope, enabled, shadow_until, weights |
| `filter_overrides` | core/pack overrides, layered over base rules |
| `filter_fixtures` | must-match / must-not-match. Shipped pack fixtures may be plain text; the core's and **all fixtures you create are hashed** |
| `filter_hits` | rule, item/hash, time, action, evidence; detail kept 30 days, plus counts in rollups |
| `tombstones` | hash, rule, time |
| `quarantine` | hash, rule, sealed name, time, expiry |
| `core_membership` | which rules are in the core, the floor flag, on/off state |
| `override_list` | CSX-5 entries: kind (hash / keyword / pattern), query, strength, scope, created, expiry/review date, shadow_until, hit count |
| `rule_set_prev` | the previous rule set only, for one-step Undo |
| `cs_hashes` | CS-1 entries (all hash forms) + CS-8 payload signatures, with origin (confirmed / reported / imported) |
| `class_corrections` | Is adult / Not adult and Not junk, per torrent (V8) |
| `class_rules` | classification rules: query → Is adult / Not adult (V9) |

- **As built (store migration V4, pipeline):**
  - V4 adds `cs_hashes`, `cs_sigs`, `core_membership` (switches), `tombstones`, `quarantine` and `filter_hits`.
  - **Where the checks run:**
    - **Intake** refuses CS-1 keys and tombstoned or quarantined keys before any peer lookup or fetch. The key is claimed and then lost as `Blocked`, so the funnel still balances.
    - **Prepare** refuses a CS-1 key before parsing, then judges the parsed torrent and stamps the verdict with the rule-set version.
    - **The writer** trusts a built-in worker's verdict at the current version and judges everything else again. It writes tombstones, quarantine rows and filter hits in the same transaction as the batch.
  - **Sealed names:** XChaCha20-Poly1305, keyed by `seal.key` in the data directory. The key isn't stored in the database, so a database copy alone reveals no names.
  - **Purge:** expired quarantine and filter hits past retention are purged hourly, and expired keys become fetchable again. An adult hold's quarantine becomes a tombstone instead (hash and rule id; no name), so its key stays refused (§20.3). Adult holds are marked by a `+adult` suffix on the stored rule id in `quarantine` and `tombstones`, which the store strips on read, so no migration was needed.
  - **Releasing what a rule holds:** switching off a core rule (that was on) or a pack, or removing your rule, releases its quarantine and tombstones, all of them rather than a capped page. It runs behind the same effect warning and password as the change itself.
    - It deletes in transactions of 10,000 rows, so ingest isn't kept waiting. A hash another rule still holds stays refused.
    - The preview counts every hold per rule in SQL, so its numbers match what's released.
    - The engine stops applying the rule (or list) before anything is released, so a hash released early isn't held again by it. Unsubscribing from or pausing a list releases its quarantine as well as its tombstones, the same way.
    - **No weakening without the password, even after a race:** a core switch or a held list version previewed while it didn't weaken filtering (so no password was asked), which weakens it by the time it's applied, is refused with 409 `changed_since_preview`, and the client previews again. Whether a core switch is on is read from the store, in the preview and under the lock in apply, because the engine can lag the store after an apply that failed part-way.
    - `quarantine` and `tombstones` have no index on `rule`, so this is a scan per rule. An index is noted for B8's migration.
  - **Tombstones:** `GET /filters/tombstones` (`adult`, `listed`, `cursor`, `limit`) lists them newest first by hash and rule, with `adult_hold` and `listed` marked. With `listed`, only the core's drops that read a source's listing, and how many there are.
  - **Config blocklists only add (owner's decision §2.7):**
    - The M1 `blocklist.files` add their hashes to `cs_hashes` at start as imported CS-1b entries.
    - An entry a file no longer lists, or one added by a file that left the config, stays in the floor. It waits in that file's *pending floor removals*, is reported once per start ("N floor entries were removed from <file>; remove them in the app to unblock") and counted in `lodestar_floor_removals_kept_total`.
    - Each file's entries and its pending removals are kept in `settings` as packed hashes (`floor.file:<path>`, `floor.pending:file:<path>`), so no migration was needed.
    - Your own confirmations and reports are never a file's to drop.
- **API:** `filters` (rules CRUD, preview, warning, test, shadow, packs, review queue, release; password-gated for weakening changes) and `classify` corrections (Not adult / Is adult, Not junk).
- **As built (`lodestar_api::filters`, behind the session):**
  - **Routes:** `GET /filters` (core switches, packs, your rules, CSX-5 entries, exceptions, Always allow, list subscriptions, counts), `GET /filters/queue` (quarantine by hash and rule, never with names, newest first in pages of up to 1,000 with a `next_cursor`, each marked `adult_hold` when it is one, plus the 30-day decisions per rule), `POST /filters/preview` and `POST /filters/apply`.
  - **One change per request,** tagged by `op`: core and pack switches, your rules (add / update / remove), CSX-5 entries, exceptions, Always allow, report abuse, remove CS-1 entries, release, confirm, reveal a sealed name, list subscriptions (subscribe / unsubscribe / pause / resolve a held version), pending floor removals (`resolve_floor_removal`) and Undo.
  - **Pending floor removals (§2.7):**
    - `GET /filters` lists them by source (`file:<path>` or `list:<id>`), with up to 1,000 hashes each.
    - `resolve_floor_removal {source, hashes?, remove}` with `remove: true` takes them out of the floor. That's weakening, so it gets the effect warning and the password.
    - Without `remove`, they stay in the floor as ordinary imported CS-1b entries and the notice stops. That's strengthening, so it needs no password.
    - The assessment names the entries its warning counts (`floor_entries`), at most 10,000; a longer pending list is removed in batches. A removal confirmed with the password must send them back as `hashes` (400 `floor_removal_needs_hashes` otherwise, before the password is read), so a refresh in between can't widen what the password confirmed. Keeping may leave `hashes` out and keeps what the assessment counted. A request names at most 10,000 hashes.
    - An entry another config file still lists never waits in one file's pending list, and removing it through one file's list never unblocks it while another file adds it.
  - **Accepting a held version of a floor-marked list isn't weakening:** what the shrunken version drops waits in the list's pending removals, still blocked, so *Accept anyway* needs no password there. For other lists it's weakening as before.
  - **Strictness (§2.9):** `POST /filters/strictness {subscriptions?: [id], catalog?: [key]}` assesses any candidate set of lists without storing or connecting anything (§20.13).
  - **Protocol (§20.11):** `preview` returns `{weakening, confirm, warning, preview, neutralize}` and never applies or asks for the password. `apply` runs the same assessment on the server; a change that needs confirming is refused with **428** and the assessment until the request carries the admin password, checked like a login (rate-limited per IP) and never remembered. Marking a list as part of the floor needs the password too.
  - **Guardrails hold server-side:** the floor can't be switched off (409), floor rules take no exceptions, overrides and exceptions are validated by the engine, and list actions must be protective.
  - **Preview numbers:** whole-rule changes count from the review queue, tombstones and `filter_hits` rollups. Entry-level changes (CSX-5, exceptions, Always allow) re-judge quarantined items from their sealed names and tombstones by hash, and are marked as estimates because file lists aren't kept. The 30-day figures are the upper bound for the rules the change can bypass. Previews also run as background jobs with progress (§20.10).
  - **Undo:** the rule layers and switches are snapshotted into `rule_set_prev` only after a change to them succeeds, so a refused change never replaces the Undo step. Undo swaps the two sets, so a second Undo redoes. It can weaken, so it asks for the password.
  - **Releases** clear the store row and the in-memory held set together, so intake fetches the torrent the next time it's seen.
  - **Shadow:** rules and CSX-5 entries take `shadow_days`.
  - **False positive** (`op: false_positive`, from the review queue): an exception for that torrent and the rule that held it, a release, and for a core rule a **must-not-match fixture** made from its sealed name as hashed tokens only (`Fixture::encode`: version, content type, then per text the token positions, hashes and small numbers; no text). It's a weakening change, so it warns and asks for the password.
  - **Fixtures:** `GET /filters/fixtures` runs every core rule's stored fixtures against the rules as they are and reports how many each has and how many disagree.
  - **Rule tests:** `POST /filters/test` tries a draft rule (`query`, `unless`) and the current rule set on up to 50 example torrents (name, files with optional sizes, optional type), classified as ingest would. Nothing about the examples is stored or logged.
  - **Report abuse and Confirm** also delete any stored torrent with those hashes (store and, through `reindex_log`, the index).
- **As built (store migration V8, `classify` corrections):** `POST /classify/correct {hash, adult: true|false|null, not_junk}` keeps one correction per torrent in `class_corrections` and classifies the torrent again with it at once (`classify_corrected`). **Is adult** gives the nearest adult kind at confidence 100, including Ebook (as Comics) and Other (as Scene), which detection leaves alone; **Not adult** skips adult detection; **Not junk** clears the score and its reasons. Background enrichment applies the correction whenever it classifies the torrent again (a newer parser), and an upgraded partial import with a correction is queued for that. Corrections are classification, not filtering, so they don't ask for the password.
- **As built (store migration V9, classification rules):** corrections feed back as **rules** and **fixtures** (§20.9).
  - **Rules:** `POST /classify/rules {query, adult}` saves a query plus Is adult / Not adult (`class_rules`, at most 1,000); `POST /classify/rules/remove {id}`. The newest matching rule applies at ingest (prepare and the writer's re-judge) and whenever a stored torrent is classified again; a torrent's own correction wins over any rule. Adding or removing a rule marks the stored torrents its query matches in the search index (`SearchIndex::matching_ids`; past 1M, every stored torrent, and `truncated` is always false) and everything the index hasn't caught up with, then starts another background-enrichment pass; without search, only new and re-enriched torrents are affected. A rule's query can't test `type:` or `adult:`, because it decides them. A generation number keeps rule changes and enrichment from racing (§16).
  - **Filtering ignores corrections, except to be stricter:** the engine judges detection's own classification, so a Not adult rule can't take a torrent out of the Adult-only core checks (CS-5a/5b). An Is adult rule or correction that makes a torrent adult also has it judged as adult at ingest, and so does any stored torrent that becomes adult (a rule, a correction or a newer parser); the stricter decision is applied (§16). An adult hold (held by CS-5a/5b only because of the relabel) becomes a tombstone when its 30-day quarantine ends (§20.3). `POST /classify/correct` reports `held_by` when that holds the torrent back.
  - **Fixtures:** `GET /classify` lists the rules and treats every per-torrent correction as a fixture for adult detection: it runs detection on each corrected torrent (up to 10,000, read in chunks of 500 and classified outside the store lock) and reports how many disagree, with up to 50 examples, so a rule can cover their kind.
- **UI: Settings → Filters & Safety:**
  - **Rules:** layer, action, status (active / shadow / modified), hits over 7 days, false-positive reports.
  - **Editor:** builder or text, live preview, fixtures, shadow toggle, diff against base for core and pack rules.
  - **Review queue:** flagged, hidden and quarantined items. **Confirm** or **False positive**, which proposes the narrowest exception and shows what else it would release.
  - **Packs.**
  - **Override list (CSX-5).**
- **In Search:** "N hidden by filters · Show" with a "why" per item. The detail drawer and result menus offer **Block this…**, **Not junk**, **Not adult / Is adult**.

### 20.8 Verification
- **Fixture suites:** every core rule, pack rule and user rule runs its fixtures on edit and in CI. **Core edits that break a must-match fixture are rejected** (tested through the API, not just the UI).
- **Guardrail tests:**
  - core rules can't be deleted, or their action changed outside {quarantine, drop}, through any API path;
  - weakening changes are refused through every API path without a fresh password confirmation, and their warning text is generated and shown first;
  - overrides survive a signed update rebase, or are flagged;
  - no table or log records who changed a filter, when, or why (only the current rule set and one previous set for Undo).
- **Precision corpus:** a labelled set of legitimate titles prone to false positives (the *Lolita* novel and films, *Sex Education*, medical and educational material, 18+ "teen"-labelled legal adult releases, games with age ratings in the name) must stay unblocked by the core. A sample of known-bad structures, in hashed fixture form, must stay blocked.
- **Reversibility:** removing a rule restores hidden items and re-queues tombstones. Releasing a quarantined item re-fetches and indexes it.
- **Performance:** under 50 µs per torrent at 10,000 rules; re-evaluation jobs stay within the §3 overhead budget.
  - **As built:** `filter budget` in CI runs the ignored `budget` test in release on the runner.
    - **The set:** 512 generated video releases (films and season packs, 1 to 60 files, 15 on average, with samples, subtitles and NFOs, varied sources, codecs, groups and made-up titles). Each pass judges every torrent once, so the tokenizer's per-word caches warm only as they would on ingest. It takes the median of seven passes after one warm-up.
    - **The rules:** 10,000, with a share (1%, 10%, 25%) built on words the set has, so the narrowing can't rule them out by those words, and matching nothing. They're the review's `1080p <unique>` shape, phrases of two common words out of order, a common word with a size or a type no torrent has, and `file:(word size)`. The rest are keywords, phrases, groups, narrowed keywords and alternatives the set doesn't have, plus 1% that no word narrows: sizes, prefixes that start like the set's words (`1080z*`), and fuzzy words. The prefixes and fuzzy words get the full match on every torrent, about 40 rules per torrent.
    - **The gate** holds the core, the 1% case, the 10% case and a mixed set with every rule shape under 50 µs on the reference runner, with no override (`owner-decisions.md` §2.21). The 25% case and each expensive shape at 10% of rules (NEAR, negation, fuzzy, prefix, `title:`) are measured and reported, not held. The mixed set and shapes are in `docs/decisions/2026-10-23-F-perf.md`.
    - **Scaled to the reference runner** (owner, 2026-10-22; `docs/decisions/2026-10-22-filter-budget.md`). Hosted runners differ by 1.5–1.9× in speed, so a fixed threshold failed at random: the same code measured 52.8 µs at 10% on one runner and 28.8 µs on another.
      - The test times a calibration workload that runs no Lodestar code (lower-case, split, hash and sort the same torrents' names) seven times before any filter code runs and seven times after the engine is dropped. The runner's speed is the fastest of those passes over the reference's, `CALIB_REF_NS` = 10.7 µs per torrent. Noise only adds time, so the fastest pass can only make the gate stricter; a median let one noisy burst read a runner 1.4× slower than it was and scale a case a third too low.
      - Each case's median time is divided by that speed. The calibration never runs beside filter state, so a regression can't slow it and hide itself. When the fastest passes before and after differ by more than 15%, the runner's speed changed under the test, so it measures again, up to three attempts, and fails as untrusted only if every attempt drifts (F-perf). It also fails as untrusted when the speed is outside 0.4–2.0× (runners seen take 0.67–1.1×). The log gives the CPU and `rustc --version`.
      - **The reference is an AMD EPYC 7763**, the most common hosted runner (F-perf; `docs/decisions/2026-10-23-F-perf.md`). The owner asked for whatever makes the best user experience (2026-10-22), and users run Lodestar on NAS and desktop hardware, so the budget holds on hardware like theirs rather than on the fastest runners seen (#97's stopgap, 7.2 µs). A Xeon 6973P-C, about 1.5× faster, reads its times about 1.5× higher. In user terms: one core of a 2021 server CPU judges a torrent against the core, every pack and 10,000 rules in under 50 µs, over 20,000 torrents a second.
        - **To derive `CALIB_REF_NS` for any runner type,** run the test on runners of that type (the log's CPU line names it), take the `calibration:` line from each (its fastest pass), and use the lowest. Re-derive it after a Rust toolchain change (the toolchain isn't pinned and the calibration is all std) or a change to `calibrate`, `torrents` or `COMMON`.
      - **Tracking isn't exact:** the calibration stays in the CPU's small caches while the 10,000-rule engine doesn't, so CPUs differ by up to about 1.25× once scaled. So far the error leans strict: slower CPUs scale higher. Before F-perf, at #97's 7.2 µs reference, the 10% case scaled to 31.7–35.5 µs on CI (EPYC 9V45, EPYC 7763 ×4, Xeon 6973P-C) and 38–39.5 µs on Intel build VMs; on the reviewer's, the calibration ran 1.48× the EPYC 9V45 while the 10% case ran 1.80×. At the 7763 reference an Intel build VM reads about 5% above a 7763 (F-perf's mixed set: 46.7 against 44.2 µs).
      - **Measured on CI before F-perf** (PR #97, at the 7.2 µs reference, 10% case, raw → scaled): EPYC 7763 ×4, 52.0–52.5 → 35.0–35.3 µs; Xeon 6973P-C, 35.5 → 35.5 µs; EPYC 9V45, 32.1 → 31.7 µs.
      - **Measured on CI after F-perf** (EPYC 7763, the F-perf CI job, head 65e4b7e, calibration 10.73 µs, raw → scaled to 10.7 µs): core 8.8 → 8.8; 1% 32.5 → 32.4; 10% 35.5 → 35.4; 25% 38.7 → 38.6; the mixed set 44.3 → 44.2; each shape at 10%: NEAR 36.2, negation 33.8, fuzzy 44.6 (realistic words, 46 full matches per torrent), prefix 36.9, `title:` 34.9. The same 7763s ran the 10% case in 52.2 µs before.
      - **Deliberate slowdowns fail it:** the full match run 24 times (101.1 µs raw at 10%, 68.7 scaled) and the cheap check turned off (136.1 raw, 111.4 scaled).
      - **A budget gate, not a regression gate:** a slowdown that keeps a case under 50 µs passes: about +41% at 10% and +13% for the mixed set on a 7763 today. Catching smaller ones would need a bench against a stored baseline (for example instruction counts), a possible follow-up.
    - **On the runner before scaling** (the CI job on that runner): core 8.93 µs; whole engine 32.92 µs at 1%, 40.78 µs at 10%, 48.05 µs at 25%. Fresh torrent sets cost the same as warm ones. The build VM runs about 1.4× slower and noisier (core 11–16, 1% 43–50, 10% 56–64, 25% 69–104), so the 10% case can fail there; the runner decides.
    - **Scope, before F-perf:** the gate covered rule shapes the cheap check could reject, and shapes it couldn't decide got the full match on every torrent that had their words. Since §2.21 every shape is held, and F-perf's gates and NEAR nearness turn most of them away early (`docs/decisions/2026-10-23-F-perf.md`). The review measured them at 10% of rules on the build VM before that (divide by about 1.4 for the runner):

      | Shape at 10% of rules | Build VM, µs per torrent |
      |---|---|
      | negation | 133–145 |
      | NEAR/1 | 443–507 (208–234 since NEAR reads tokens in place) |
      | prefix | 94–132 |
      | fuzzy | 118–133 |
      | `title:` | 83–85 |
      | mix | 171–178 |

      Most of that is the full match's first tokenization of every path (about 35 µs a torrent) and then a scan per rule. They're held to the budget too (`owner-decisions.md` §2.21).
    - **History:** the first version of this gate judged one torrent with rules none of whose words it had. The review measured 17 ms per torrent once 10% of the rules were candidates; this set measured 30 ms at 10% before the work below.
  - **How the rules stay cheap:**
    - **Narrowing:** each rule is indexed by a token text or tag it can't match without. Where several are each needed (an AND, a phrase's words), it's keyed on the rarest-looking, so `1080p cam` is looked at only for torrents that have `cam`. Rules are marked in a bit set by position and read in order.
    - **A cheap check before the full match:** a query is compiled once, with its words tokenized and hashed. For a torrent, a three-valued check answers *no*, *yes* or *maybe* from what it has: its token texts, which token can follow which (a Bloom filter), the first two to four characters of its tokens (for prefixes), its extensions, file sizes, numbers and tags. It says *no* only where the full match must, and never *yes* from a hash, so a crafted hash collision can't make a rule match or stop one matching. Most rules that can't match cost a few lookups.
    - **One scan per torrent** builds all of that: a byte scan of ASCII text (property-tested against the search tokenizer, token for token and pair for pair) or the tokenizer itself for other text. It also builds the torrent's vocabulary, each distinct token text once, compared byte for byte.
    - **The full match** reads tokens from an exact ASCII fast path of the search tokenizer (property-tested), without a `String` per token. Prefixes and fuzzy words read the vocabulary. A fuzzy word skips texts whose length or character set rules them out before computing an edit distance, which allocates nothing.
    - **Also compiled once:** *Always allow* queries, CSX-5 scopes and exception queries (remembered per thread by address, used only while the query there is unchanged). Keyword entries read the torrent's normalized texts once, not once per entry.
- **Placement:** prepare and commit agree on the rule-set version; a mismatch is re-evaluated at commit (§19.4).
- **Floor and switches:**
  - every core rule is on in a fresh install;
  - floor rules (CS-1a/1b, CS-8a) can't be switched off, removed or overridden through any API path;
  - switching off a non-floor rule requires a completed impact preview, its effect warning and your password, and its quarantine is released and processed;
  - switched-off rules stay off across signed updates, while new core rules arrive on;
  - promotion requires a must-match fixture and a protective action.
- **CSX-5:**
  - saving without a completed impact preview is rejected;
  - every entry requires its effect warning and your password;
  - floor items are never released and show as contradictions;
  - shadow overrides release nothing;
  - exact entries don't extend to payload signatures;
  - **Override** keyword entries bypass every non-floor core rule;
  - **Neutralize-term** entries remove only that term's evidence, so a fixture with the neutralized keyword plus an explicit minor age is still quarantined;
  - entries store no author, reason or history.
- **Exceptions:** CSX-1/2 cancel only their declared evidence. A fixture with a mainstream title but a code term or explicit minor age in a file name must still be quarantined.
- **Impact preview accuracy (§20.10):** on the fixture set, the counts it predicts equal the changes that actually happen after applying (`analytics-validation` style reconciliation).

### 20.9 Media categories, including Adult
There are **two taxonomies**:
- **File categories** describe what a torrent *contains*: composition and its colour groups, §10.18. These are unchanged.
- **Media categories** describe what a torrent *is*: `ContentType`, §6.

**Adult is a media category** alongside Movies, TV, Music and the rest.

- **Taxonomy:** `ContentType` gains **`Adult` (new code 11; codes are permanent, §6)**.
  - Adult items also store **`adult_kind`**: what they'd otherwise be. Video becomes **Scene**; also **Movie**, **Photos** (images), **Comics/Hentai**, **Game**, **VR** and **Audio**.
  - Search gets `type:adult`, `adult:scene|movie|photos|comics|game|vr|audio`, and an Adult facet with subtypes.
- **Detection, scored for precision:**
  - **Strong signals:** the source's own category (Sukebei, adult trackers); the scene `XXX` tag; known studio and site naming; adult-enrichment matches.
  - **Supporting signals:** file structure (scene sets, image sets with model and set naming), terms in the name.
  - **Counter-signals that win:** a TMDB/TVDB/MusicBrainz match to mainstream media (*Sex Education*, *Sex and the City*), educational and medical contexts.
  - A confidence score is stored. **Not adult / Is adult** corrections feed back as rules and fixtures (§20.4).
  - **As built (classifier v2, `crates/classify/src/adult.rs`):** the name and the largest file's name are scanned as words.
    - Strong: `XXX` as a tag (never the first word, which is the film *xXx*) 90; a known site or studio 85; `hentai` 60.
    - Supporting: each distinct adult term 35, and `Site.YY.MM.DD` scene naming 30, capped at 70; strong plus supporting adds 10.
    - Counter: a documentary, educational or medical word cancels the supporting score and takes 40 off the strong one. Season or episode numbers cancel the supporting score.
    - A torrent is adult at **≥ 60**. The kind follows the type it would otherwise have (TV and Video → Scene; Movie → Movie, or Scene with scene naming; Images → Photos; Comic → Comics; Game and Software → Game; Music and Audiobook → Audio), and VR words turn Scene or Movie into VR.
    - **Ebook and Other keep their type** because no adult kind fits them. Source categories and enrichment matches arrive with plugins and adjust this score. Your corrections and classification rules override the outcome rather than the score (§20.7, V8/V9): Is adult gives the nearest kind (Ebook as Comics, Other as Scene) at confidence 100.
- **Visibility is a preference, not a legal tier:**
  - "Show adult content" is **off by default** and turned on with an **18+ confirmation**.
  - It applies to Search, Discover, Alerts and Insights segments. Outputs (Torznab, Stremio, export) each have their own adult setting, also off by default.
  - With Adult hidden, adult items are excluded from facet counts and Discover entirely, rather than appearing as blurred placeholders.
- **Sources:** adult sources (Sukebei, adult trackers via Prowlarr) use the normal **External/Account** consent classes alongside this category and the visibility preference.
- **Enrichment (opt-in):** **ThePornDB** and **StashDB** add studios, performers, scene IDs and release dates. Account class, off by default.
- **The child-safety core always applies to Adult**, with stricter age-signal thresholds there (§20.5).

### 20.10 Impact preview (before any change)
Every change to filtering shows its impact **before** it takes effect. That covers adding, editing or removing a rule; CSX-5 entries; switching core rules on or off or promoting rules into the core; enabling or disabling a pack; accepting a signed update; and confirming or releasing review items.
- **What it computes (dry run, nothing changes):**

| Scope | Shows |
|---|---|
| Current index | items that would become hidden/shown, demoted/restored, flagged/cleared |
| Quarantine | items that would be released or newly held |
| Tombstones | dropped items that would be re-fetched |
| **30-day replay** | every filter decision in `filter_hits` re-run against the new rule set, as items per day that would change and a projected daily rate |
| Live sample | the last 24 hours of ingest |

- **Breakdowns** by layer, rule, media category, source and network, each with a list of affected items. Core-caught items appear with **sealed names**, revealed only individually with your password.
- **Exposure summary at the top:** "This change would release 37 items (2 caught by the core), and about 4 per day going forward."
- **Then choose:** **Apply**, **Shadow for N days** (log what it would do, change nothing, and compare later in the same view), or **Cancel**. Changes that weaken protection show their effect warning (§20.11) and need your password before Apply or Shadow.
- **After applying:** a "What changed" report matches the preview against what actually happened (they're reconciled in tests, §20.8). An **Undo** restores the previous rule set (hidden items return; re-fetched items are re-evaluated).
- **As built:** `POST /filters/preview/jobs {change}` starts the preview in the background (202, a job id). `GET /filters/preview/jobs/{id}` returns the phase (`reading`, `quarantine`, `tombstones`, `done`) with items done and total, then the assessment or the error, kept for 10 minutes. `POST /filters/preview/jobs/{id}/cancel` stops it at its next step, and it then reports `cancelled`. At most 4 run at once and 64 are kept; a job that panics finishes with a 500. The store is locked only while the snapshot is read, so previews never hold up other changes. `POST /filters/preview` still answers inline for small changes, with the same result.
- **Performance:** the preview runs as a background job over rollups, `filter_hits` and index queries. The target is under 5 seconds for a typical rule at 10M torrents, with progress shown. It never blocks crawling or search (§3 overhead budget).

### 20.11 Effect warnings and password confirmation (instead of an audit log)
**Owner's decision: filtering changes aren't recorded in an audit log.** Lodestar deals with torrents, and a record of what was unblocked, when and why is itself sensitive. Instead, every change that **weakens** protection shows a **plain-language warning about its effect** and needs **your password** to go ahead. Changes that strengthen protection (adding terms, rules, hashes or packs) need neither.
- **Which changes get a warning:**
  - switching off a core rule, or editing one so it catches less;
  - a CSX-5 entry (exact, keyword or pattern; Override or Neutralize term);
  - **adding or widening any exception (§20.12):** false-positive exceptions, `unless` clauses on any rule, the Always-allow list, and edits that widen the built-in CSX-1 to CSX-4;
  - releasing an item from quarantine;
  - removing a CS-1 entry;
  - revealing a sealed name;
  - disabling a pack or pack rule;
  - deleting or narrowing your own drop/quarantine rules.
- **No record is kept of any of these,** exceptions included: no author, reason, timestamp history or before/after. The one exception is the opt-in, time-limited **Filter change details** log event (§12.1, owner's decision §2.11). It records what changed, never the items released.
- **What a warning says** (generated from the change and its impact preview, §20.10):
  1. **What the change does, concretely,** in one or two sentences, naming the protections it bypasses.
  2. **What else it lets through:** the non-obvious side effect, stated honestly.
  3. **The numbers:** items released now (how many were caught by the core), and the projected rate per day from the 30-day replay.
  4. **A safer alternative,** when one exists (Neutralize term, a narrower scope, an exact torrent, shadow first).
- **Example (a CSX-5 keyword entry with Override):**
  > **Overriding "jailbait" lets more through than the series.** Any torrent with "jailbait" in its name or files will skip every core rule that isn't locked, including the ones that detect explicit under-18 ages and code terms in file names. Abuse uploads also use this word, so the override would let those through too. In the last 30 days this would have released 214 items (9 caught by the core), about 7 per day. **Safer:** "Neutralize term" stops the word from counting on its own while other signals still count, and would have released 205 items (0 caught by the core).
  >
  > Enter your password to apply. [Shadow for 7 days] [Cancel]
- **More templates:**
  - **Switching off a core rule:** "Turning off CS-4a stops checking for child-role words next to sexual terms. Over the last 30 days it alone caught 12 items; the 3 now in quarantine will be released and indexed."
  - **Releasing a quarantined item:** "This torrent was held by CS-2a because a file name has an under-18 age next to a sexual term. Releasing it fetches and indexes it normally."
  - **Removing a CS-1 entry:** "You confirmed this torrent as abuse material. Removing it lets it, and exact reposts of its files, be fetched and indexed again."
- **Password:** the admin password is entered in the warning dialog itself, for every weakening change (there's no "remember for 15 minutes"). Strengthening changes and previews never ask.
- **What *is* stored:** only what filtering needs to work. That's the current rule set and switches, exceptions (match, scope, the rule they apply to), CSX-5 entries (match, strength, scope, dates, hit count), hashed fixtures, and the previous rule set for one-step Undo. It also includes `filter_hits` (hash, rule, time and evidence codes; no names), which the review queue and the 30-day replay need. Its retention is configurable from 0 to 30 days (default 30), and a shorter window shortens the replay.

### 20.12 Your exceptions
Exceptions are how you correct false positives without switching rules off. Like every other filtering change, **they aren't recorded in any log**. Adding or widening one shows an **effect warning** and needs **your password** (§20.11). Removing or narrowing one makes filtering stricter, so it needs neither.

| Exception | Created from | Applies to | Reaches the core? |
|---|---|---|---|
| **False positive (item)** | the review queue, or "Not junk" on a hidden result | **that exact torrent** (its hashes; for a pack or one of your rules, optionally its payload signature), for **that rule only** | Yes, for non-floor core rules: an exception to a child-safety rule names the exact torrent. Floor items are never released (§20.5.5) |
| **`unless` clause (rule-level)** | the review queue's "fix this rule" suggestion, or the rule editor | everything the clause matches, for **that rule only** | Yes, as a core rule edit (intent fixtures still apply, §20.5.6) |
| **Always allow** | Filters & Safety → Exceptions, or "Always allow this uploader / group / source" | everything it matches, for **packs and your rules** | No. Use CSX-5 (§20.5.5) to reach the core |
| **Built-in CSX-1 to CSX-4** | shipped; editable | the evidence each one declares (§20.5.4) | Yes; widening edits warn and need the password |

- **Example warning (item false positive on a core rule):**
  > **This releases one torrent from CS-4a only.** It was held because "school" appears next to a sexual term in its title. Other core rules still check it, and future torrents with similar names are still checked. It will be fetched and indexed.
  >
  > Enter your password to apply. [Cancel]
- **Example warning (Always allow for an uploader):**
  > **Everything from this uploader will skip your rules and the rule packs** (malware, lures, fakes, spam, scams), including torrents with executables hidden in video. Core rules still apply. In the last 30 days this would have released 58 items, about 2 per day. **Safer:** allow only their video releases (`type:movie | type:tv`), which would have released 51.
  >
  > Enter your password to apply. [Shadow for 7 days] [Cancel]
- **The narrowest option is suggested first**, as with blocking: this torrent → this payload (never for a child-safety rule) → this uploader → a phrase.
- **What's stored per exception:** the match, its scope, and the rule it applies to. Nothing else: no name of the torrent that prompted it (false-positive examples become **hashed** must-not-match fixtures), no author, no reason, no history.
- **Tests (§20.8):**
  - every exception-widening API call is refused without a fresh password, and returns its warning text first;
  - no table stores an exception's author, reason, prompting torrent name or history;
  - fixtures created from false positives are hashed;
  - removing or narrowing an exception needs no password and re-applies filtering.

### 20.13 List subscriptions: popular blocklists, kept up to date
**Owner's request:** connecting to popular blocklists should be easy, and Lodestar keeps them updated. A subscription is a list Lodestar fetches on a schedule and applies as a **pack-layer source** (§20.1).
- **Two kinds of list:**
  - **Content lists** (info hashes, magnets, payload signatures, name patterns): applied like a rule pack, with a per-list action (default `hide` for patterns, `drop` for hashes) and the usual exceptions.
  - **Peer and node IP lists** (P2P blocklists in `.p2p`, `.dat` (eMule `ipfilter.dat`) and CIDR/netset formats): a new enforcement point. The DHT ignores those nodes, and the fetch pool and tracker scraper never connect to those addresses. This protects the crawler from monitoring and anti-P2P peers and known-abusive networks. The lookup structure is a sorted, merged interval table with binary search, so a 300k-range IPv4 list costs a few MB and a lookup is about 20 comparisons.
- **One-click catalog:** Settings → Filters & Safety → **Subscriptions** lists curated, popular lists with what each blocks, its size, its licence and its update cadence. **Connect** is one click and needs no password, because it strengthens filtering. **Add by URL** takes any list in a supported format; Lodestar detects the format and previews it before saving. Catalog entries are checked for availability and licence before each release, and lists that need an account take your key. Lists you connect are never shared or reported anywhere.
- **Updates:**
  - **Schedule:** each list refreshes on its own schedule (default every 24 h, ±10% jitter), using conditional requests (`ETag`/`If-Modified-Since`) and the proxy/VPN egress settings (§5). Fetching a list reveals your IP to its host, as any download does, and the catalog says so.
  - **Hostile-input limits:** downloads are capped (default 64 MB compressed, 256 MB expanded; gzip and zip only). Parsing is strict and bounded, and invalid lines are counted and skipped.
  - **Atomic swap:** a new version replaces the old one in a single swap, without ever being half-applied.
  - **Sanity gates:** if a new version fails to parse, or shrinks by more than 50% or grows more than tenfold, the previous version is kept and the dashboard shows an exception (§10.9) with *Accept anyway* or *Keep previous*. One bad upstream update can't silently unblock or over-block everything. A version also waits when far more of its lines don't read than the applied one's, or when it's too long to use whole and the applied one wasn't (`docs/decisions/2026-12-22-X-filter06-07-09-fix.md`).
  - **Status:** each subscription shows its last refresh, entry count, change since last time, the lines skipped and entries left out, and any error.
- **Precedence and edits:** subscribed entries sit in the pack layer, so CSX-5, your exceptions and *Always allow* apply to them. False positives are fixed with exceptions, never by editing the list. A refresh can't undo your exceptions.
- **The core and the floor:** subscriptions **never feed the locked floor by default** (owner's decision). A remote list that wrote into CS-1 could block things you can't unblock if its publisher errs or is compromised.
  - If you have access to a vetted child-abuse hash list (§20.5.2), you can mark that one subscription as **CS-1b** explicitly. That needs the effect warning and your password, because it locks its entries.
  - Its entries follow upstream additions. **Upstream removals don't unblock anything by themselves** (owner's decision §2.7): they stay blocked in the list's pending floor removals until you remove or keep them in the app. Removing needs the effect warning and the password.
- **Weakening changes:** unsubscribing, pausing or narrowing a list releases what it blocked. As with disabling a pack (§20.11), that shows the impact preview and effect warning and needs your password. Subscribing and refreshing need neither.
- **Storage:** a `subscriptions` table (URL, kind, format, action, scope, schedule, ETag, last fetch, entry count, status) and `subscription_entries` (hashes and signatures; IP ranges are kept as a compact blob per list). Like everything in §20, no history of who changed what is kept.
- **Verification:** golden parsers for every format, plus fuzz targets (they parse untrusted input); a fake list server in tests for conditional GETs, the size caps and the sanity gates; and a check that an IP-listed peer or node is never contacted by the DHT, the fetch pool or the scraper.
- **As built (store migration V6, `lodestar_filter::lists`, `lodestar` subscriptions):**
  - **Formats:** hash lists (hex, base32, magnets), `.p2p`, eMule `.dat` (access level ≥ 128 allows) and CIDR/netset. Bodies are gzip or plain, capped at 64 MB downloaded and 256 MB expanded.
  - **Storage:** content lists are stored as packed 20-byte hashes. IP lists are stored as merged ranges.
  - **Enforcement:** the DHT drops packets to and from listed addresses (`dht_denied_total`), and the fetch pool never connects to them (`Error::Denied`). The tracker scraper will use the same check when it lands in M4.
  - **Content-list actions:** drop or quarantine only. A `hide` action needs search to honour it, so it arrives with your rules.
  - **Catalog** (`lodestar lists`; checked live when added):
    - FireHOL level 1 and level 2 netsets;
    - Naunter's BT_BlockLists.
  - **Measured on the real lists:**
    - FireHOL level 1: about 19k ranges.
    - BT_BlockLists: 689k ranges, 394k after merging, 3.5 MB stored. It parses in about 0.5 s and costs about 110 ns per lookup.
    - **BT_BlockLists covered about 49% of IPv4,** because it blocks whole provider allocations. The catalog says so. Lodestar warns whenever the combined lists cover more than 10%, because the crawler loses that share of the DHT.
    - **Measured again 2026-10-22**, as shares of all IPv4 and of public IPv4 (all IPv4 minus the IANA special-purpose ranges, which hold no DHT nodes):
      - BT_BlockLists: 49% and 41%, 393,709 merged ranges;
      - FireHOL level 1: 14% and 0.5%, 3,919 ranges (mostly reserved space);
      - FireHOL level 2: under 0.1% of either, 18,677 ranges.
  - **Off by default, chosen by you (owner's decision §2.9):** `[subscriptions] catalog` and `lists` default to empty, so nothing is fetched until you choose.
  - **Strictness assessment** (`lodestar_filter::strictness`, `POST /filters/strictness`): for any candidate set it reports the IPv4 share blocked (all and public), IPv6 ranges and their share of global unicast, the torrents dropped by hash (pack layer and floor), the kinds of list and a warning level with plain-language text (§10.14).
    - Subscribed lists are measured from their stored data. Catalog lists not fetched yet use the catalog's measurement, and the result is then marked as an estimate (a lower bound when lists may overlap).
    - Levels come from the **public** IPv4 share, because reserved ranges cost the crawler nothing: **notice** from 1%, **strong** from 10% (where §20.13 already warns) and **severe** from 25%. BT_BlockLists comes out severe.
    - Other inputs: any IPv6 share counts the same way, any content list is at least a notice, a floor-marked list is strong, and a list never fetched is a notice.
  - **Configuration for now:** subscriptions come from `[subscriptions]` in `config.toml`, as catalog keys and `[[subscriptions.lists]]`. They're added to the store at start, never removed from it. The filters API adds connecting, removing and *Accept anyway* / *Keep previous* for held versions. The catalog now lives in `lodestar_filter::strictness`, so the API can assess it.
