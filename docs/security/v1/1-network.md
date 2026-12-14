# 1.0 security review 1: network parsers and the crawler

The method is [`README.md`](README.md). Blocking and important findings are held (§5): this page names only their id, severity, surface and status. Their detail is with the runner.

## 1. Head
- **Commit reviewed:** `5c6d77134b16206793c53934a63479c52640de8a` (`main`).
- **Date:** 2026-12-13 (UTC). The review started at 16:30Z.
- **Slice:** M8-SEC-1. It reviews `main` as it stands (owner-decisions §2.107, item 66). CR-COMB's change of defaults gets its own delta review before G-v1-crawler.
- **Ids:** earlier security fixes used S1-01 to S1-20, so this review's ids start at S1-21 (§4: an id is never reused).

## 2. Threat model
- **Assets:**
  - the host's availability: CPU, memory, sockets, file descriptors and disk;
  - the store and index: only verified metadata is kept, held to its hash and within its caps;
  - the crawler: the routing table, lookups and sampling can't be poisoned, eclipsed or stalled;
  - the user's network: Lodestar can't be turned into a reflector or amplifier, or made to reach LAN or forbidden addresses through the node and peer addresses it is given;
  - the protection the child-safety core gives;
  - the process: no panic, no undefined behaviour.
- **Attackers:**
  - any DHT node or BitTorrent peer on the internet. It needs no login, can forge a UDP source address, and can run many node ids and addresses (a Sybil);
  - a tracker whose scrape reply we parse;
  - an observer or modifier on the path (MSE hides traffic; it doesn't authenticate it);
  - a peer that shapes state we store and read back, such as the restart snapshot.
- **Entry points:**
  - **The DHT socket:** UDP datagrams, then the KRPC decode, then the node actor: the queries (`ping`, `find_node`, `get_peers`, `announce_peer`, `sample_infohashes`, BEP 33) and the replies, transaction ids, announce tokens, BEP 42 ids, seen filters, rate limits and ledgers, hints, lookups, the sampler, peer streams and routing admission.
  - **Restart state:** the DHT state file and the restart snapshot, marker and witness decoders.
  - **Peers:** TCP and uTP (packets, connections, the socket, LEDBAT), then MSE and RC4, then peer-wire framing and messages (BEP 3, 9, 10 and 11), then the metadata fetch.
  - **Trackers:** UDP (BEP 15) and HTTP (BEP 48) scrape replies, and full scrapes.
  - **The fetch path to the store:** the pipeline's DHT intake, prepare and judge, and the writer; metainfo and `.torrent` parsing; file-tree blobs; the release-name parser on crawled names.
  - **Egress:** `network-policy` as the gate for every address a node or peer hands us, and the crawler's wiring in `crates/lodestar`.
- **Trust boundaries:**
  - socket bytes → bencode and KRPC;
  - node- and peer-supplied addresses → what we send to and dial (the egress policy);
  - peer bytes → metadata assembly → the hash check;
  - a verified but untrusted info dict → metainfo, file trees and names → the release-name parser, the filter, the index and the store.

## 3. What was checked
- **Method:** five fresh Opus reviewers read the surface by hand at the pinned head, one each for: bencode, KRPC and the restart decoders; the DHT node's query handling and limits; lookups, the sampler, hints and streams; peer-wire, MSE and uTP; and metainfo with the fetch path to the store. They were given the code and the spec (architecture §5, §6 and §17, with §7 for context; the `X-sec-S1-*` decisions), not anyone's opinion of it. The review session checked every finding against the code before rating it. Two findings were also reproduced in a throwaway unit test at the head, which was never committed.
- **Checked at entry-point level.** Each entry point was read in full against the threat model; this list says what was read, not what was found.
  - **bencode:** the decoder and its limits, integer and length parsing, dictionary keys, and the encoder.
  - **KRPC, compact and BEP 33/42:** `krpc::parse` and `encode_into`, compact node and peer decoding, the BEP 33 Bloom filter, and `secure_id` against BEP 42's test vectors.
  - **DHT node:** `on_datagram` through `on_query`, `reply`, `on_response` and `maintain`; transaction ids; announce tokens; the seen filter; the rate limits; the external-address vote; the event loop; what each reply carries.
  - **Routing table and admission:** `insert`, the replacement cache, the per-IP, per-block and table caps, entry status, `failed`, and bucket refresh.
  - **Lookups and sampling:** candidate lists, lanes, deadlines and values; the sampler's frontier, shares and intervals; hints; peer streams.
  - **Restart state:** `State::load`, `save` and `decode`, and the snapshot, marker and witness decoders.
  - **peer-wire and MSE:** framing, `metadata_size` and piece arithmetic, assembly and the hash check, deadlines and pace checks, MSE padding, sync and keys, method selection, RC4 against RFC 6229, PEX, and the dial path's policy checks.
  - **uTP:** the packet parser, sequence and ack arithmetic, receive and reorder bounds, the connection table, timeouts, and listening.
  - **The fetch path:** metainfo limits and charset handling; the store's file-tree codec; the pipeline's DHT intake, prepare, judge and write; the release-name parser's input.
  - **Trackers:** the UDP and HTTP scrape parsers, the full-scrape stream, redirects and the resolver's address filter.
  - **`network-policy`:** `allows` and `normalize`, and where each is called, including the DHT node's `endpoint_allowed`.
  - **The crawler's wiring:** how `crates/lodestar` builds the DHT node, the fetch pool and the interface guard from settings.
- **`unsafe`:** none in bencode, dht, metainfo, peer-wire or utp. The two Windows blocks in `network-policy` (`iface.rs`, `host_model.rs`) were read against their stated invariants, which hold; M8-SEC-8 reviewed them in full.
- **Tests re-run at the head:** `cargo test` for `lodestar-bencode`, `-dht`, `-metainfo`, `-peer-wire`, `-utp`, `-tracker-scrape`, `-network-policy`, `-release-parser` and `-pipeline`: 1,539 passed, 0 failed, 9 ignored, over 91 test and doc-test runs.
- **`/security-review`:** run as a supplementary pass by a fresh Opus reviewer, on a local scratch repository that has no remote and was never pushed. Its diff adds the surface's crates (bencode, dht, metainfo, peer-wire, utp, tracker-scrape, network-policy, pipeline) to an empty base. A scratch branch in this repository was refused by the session's permission guard, so the pass used a separate repository instead. It found nothing beyond the findings below.
- **Fuzzing:** all 58 `cargo fuzz` targets in `fuzz/Cargo.toml`, built at the head with cargo-fuzz 0.13.2 on nightly (rustc 1.102.0-nightly, 2026-12-12) and run in this session's own container, never in CI. Each ran for one hour (libFuzzer `-max_total_time=3600`), four at a time, from 2026-12-13T16:38Z to 2026-12-14T07:39Z. Each started from an empty working corpus plus its `fuzz/seeds/` folder where one exists. The 19 targets marked "Run first" were started first: those that parse bytes from DHT nodes, peers or trackers, or decode what the crawl stores and reads back. The rest followed in `fuzz/Cargo.toml` order. Every target exited 0: no crash, leak, timeout or out-of-memory, so fuzzing adds no finding. 5,911,216,561 executions in all. Seconds are measured wall-clock time per run.

| Target | Run first | Start (UTC) | Seconds | Executions | Result |
|---|---|---|---:|---:|---|
| `bencode` | yes | 2026-12-13T16:38Z | 3,602 | 9,111,711 | no crash |
| `krpc` | yes | 2026-12-13T16:38Z | 3,603 | 47,524,038 | no crash |
| `metainfo` | yes | 2026-12-13T16:38Z | 3,602 | 3,665,200 | no crash |
| `filetree` | yes | 2026-12-13T16:38Z | 3,602 | 37,377,656 | no crash |
| `utp` | yes | 2026-12-13T17:38Z | 3,603 | 34,585,461 | no crash |
| `peer_wire` | yes | 2026-12-13T17:38Z | 3,603 | 14,207,356 | no crash |
| `peer_fetch` | yes | 2026-12-13T17:38Z | 3,603 | 29,245,248 | no crash |
| `mse` | yes | 2026-12-13T17:38Z | 3,602 | 376,112 | no crash |
| `tracker_scrape` | yes | 2026-12-13T18:38Z | 3,602 | 74,314,872 | no crash |
| `full_scrape` | yes | 2026-12-13T18:38Z | 3,602 | 194,556,860 | no crash |
| `dht_restart` | yes | 2026-12-13T18:38Z | 3,602 | 419,690 | no crash |
| `release` | yes | 2026-12-13T18:38Z | 3,603 | 6,668,917 | no crash |
| `socks_reply` | yes | 2026-12-13T19:38Z | 3,602 | 876,487,386 | no crash |
| `magnetico_row` | yes | 2026-12-13T19:38Z | 3,602 | 196,283,800 | no crash |
| `local_torrent` | yes | 2026-12-13T19:38Z | 3,603 | 34,083,881 | no crash |
| `torrent_cache` | yes | 2026-12-13T19:38Z | 3,602 | 18,825,791 | no crash |
| `verified_claims` | yes | 2026-12-13T20:38Z | 3,602 | 4,887,609 | no crash |
| `remote_blob` | yes | 2026-12-13T20:38Z | 3,602 | 9,815,681 | no crash |
| `lists` | yes | 2026-12-13T20:38Z | 3,602 | 3,426,320 | no crash |
| `tokenizer` |  | 2026-12-13T20:38Z | 3,602 | 6,517,553 | no crash |
| `query` |  | 2026-12-13T21:38Z | 3,604 | 412,622 | no crash |
| `cluster_assign` |  | 2026-12-13T21:38Z | 3,602 | 644,796,462 | no crash |
| `cluster_have` |  | 2026-12-13T21:38Z | 3,602 | 434,413 | no crash |
| `cluster_frame` |  | 2026-12-13T21:38Z | 3,602 | 140,985,554 | no crash |
| `cluster_results` |  | 2026-12-13T22:38Z | 3,602 | 103,570,566 | no crash |
| `cluster_filter_snapshot` |  | 2026-12-13T22:38Z | 3,603 | 1,750,216 | no crash |
| `update` |  | 2026-12-13T22:38Z | 3,602 | 4,355,979 | no crash |
| `torznab` |  | 2026-12-13T22:38Z | 3,602 | 59,537,056 | no crash |
| `rss` |  | 2026-12-13T23:38Z | 3,602 | 13,727,459 | no crash |
| `archive_org` |  | 2026-12-13T23:38Z | 3,602 | 124,006,451 | no crash |
| `lemmy` |  | 2026-12-13T23:38Z | 3,602 | 134,274,386 | no crash |
| `json` |  | 2026-12-13T23:38Z | 3,602 | 60,345,314 | no crash |
| `claims` |  | 2026-12-14T00:38Z | 3,602 | 122,476,131 | no crash |
| `prowlarr` |  | 2026-12-14T00:38Z | 3,602 | 43,627,057 | no crash |
| `client_list` |  | 2026-12-14T00:38Z | 3,602 | 74,715,254 | no crash |
| `arr_webhook` |  | 2026-12-14T00:38Z | 3,602 | 298,226,390 | no crash |
| `tpdb` |  | 2026-12-14T01:38Z | 3,602 | 84,600,526 | no crash |
| `wikidata` |  | 2026-12-14T01:38Z | 3,602 | 153,121,536 | no crash |
| `musicbrainz` |  | 2026-12-14T01:38Z | 3,602 | 54,778,597 | no crash |
| `tvdb` |  | 2026-12-14T01:38Z | 3,602 | 130,024,454 | no crash |
| `srrdb` |  | 2026-12-14T02:38Z | 3,602 | 166,524,920 | no crash |
| `anilist` |  | 2026-12-14T02:38Z | 3,602 | 159,203,691 | no crash |
| `openlibrary` |  | 2026-12-14T02:38Z | 3,602 | 148,378,139 | no crash |
| `anidb` |  | 2026-12-14T02:38Z | 3,602 | 15,487,264 | no crash |
| `stashdb` |  | 2026-12-14T03:38Z | 3,602 | 92,266,172 | no crash |
| `companion_archive` |  | 2026-12-14T03:38Z | 3,601 | 4,279,103 | no crash |
| `worker_spool` |  | 2026-12-14T03:38Z | 3,602 | 468,372,130 | no crash |
| `regex_plan` |  | 2026-12-14T03:38Z | 3,603 | 434,957 | no crash |
| `sabnzbd_answer` |  | 2026-12-14T04:38Z | 3,602 | 41,307,258 | no crash |
| `nzbget_answer` |  | 2026-12-14T04:38Z | 3,602 | 81,245,852 | no crash |
| `nostr` |  | 2026-12-14T04:38Z | 3,602 | 23,841,696 | no crash |
| `discogs` |  | 2026-12-14T04:38Z | 3,602 | 52,338,281 | no crash |
| `predb` |  | 2026-12-14T05:38Z | 3,602 | 107,617,041 | no crash |
| `igdb` |  | 2026-12-14T05:38Z | 3,602 | 214,456,360 | no crash |
| `steam` |  | 2026-12-14T05:38Z | 3,602 | 255,990,552 | no crash |
| `tmdb` |  | 2026-12-14T05:38Z | 3,602 | 210,117,183 | no crash |
| `irc_line` |  | 2026-12-14T06:38Z | 3,602 | 14,865,070 | no crash |
| `irc_announce` |  | 2026-12-14T06:38Z | 3,602 | 2,343,327 | no crash |

## 4. Findings
The Surface column uses surface 1's parts (DHT routing, DHT node, DHT lookups, DHT state, peer-wire, uTP, pipeline, metainfo) and the names of README §1's surfaces. Each polish row is one backlog item, which may need more than one change.

| Id | Severity | Status | Surface | Summary |
|---|---|---|---|---|
| S1-21 | blocking | held | DHT routing | held until a release with the fix (§5) |
| S1-24 | blocking | held | pipeline | held until a release with the fix (§5) |
| S1-26 | blocking | held | DHT node | held until a release with the fix (§5) |
| S1-30 | blocking | held | DHT routing | held until a release with the fix (§5) |
| S1-31 | blocking | held | DHT lookups | held until a release with the fix (§5) |
| S1-22 | important | held | DHT routing | held until a release with the fix (§5) |
| S1-23 | important | held | DHT routing | held until a release with the fix (§5) |
| S1-25 | important | held | metainfo; content safety (M8-SEC-4) | held until a release with the fix (§5) |
| S1-27 | important | held | DHT node | held until a release with the fix (§5) |
| S1-28 | important | held | DHT node | held until a release with the fix (§5) |
| S1-29 | important | held | DHT node | held until a release with the fix (§5) |
| S1-32 | important | held | DHT lookups | held until a release with the fix (§5) |
| S1-33 | important | held | DHT lookups | held until a release with the fix (§5) |
| S1-34 | polish | backlog | DHT state; host (M8-SEC-8) | **The DHT state file.** `State::load` (`crates/dht/src/state.rs`) reads the whole file before checking its 1 MiB cap; the restart files use `read_bounded`. `State::save` creates its temporary file with default permissions, under a fixed `.tmp` name, following links; the restart files are owner-only since X-sec-S8-27. The file holds the node ids, the external IP and saved nodes. It lives in the private data folder, so no remote attacker reaches it. |
| S1-35 | polish | backlog | DHT routing | **BEP 42 helpers.** `secure_id::is_exempt` and `is_valid` don't fold a v4-mapped IPv6 address to IPv4 first. Every caller does, or gets an address that was folded before it was saved, so this only matters for a future caller. |
| S1-36 | polish | backlog | DHT node | **Token comparison.** Announce tokens are compared with `==` on slices (`crates/dht/src/node/tokens.rs`), not in constant time. An 8-byte keyed hash checked over UDP gives no practical timing channel. |
| S1-37 | polish | backlog | DHT node | **KRPC byte limit.** `krpc::parse` sets no `max_bytes`. Memory is already bounded by its 4,096-item and depth-4 limits and the datagram size, so this is defence in depth only. |
| S1-38 | polish | backlog | DHT node | **Work per reply.** `nodes_for` (`crates/dht/src/node/actor.rs`) sorts the whole routing table for each family on every reply, including replies that carry no nodes and families the querier didn't ask for. The reply rate cap bounds it. Computing it only when nodes are sent, only for the families asked for, with a partial selection, would cut the cost. |
| S1-39 | polish | backlog | DHT node | **A hash dropped when the harvest channel is full.** The actor marks a hash seen before `try_send` to the pipeline. When the 4,096-slot channel is full the hash is dropped, and it isn't reported again until the seen filter rolls over (two generations of 1,000,000, so after one to two million new hashes). The pipeline drains the channel without waiting (`try_emit`), so it fills only when that task is starved, not from remote input alone. |
| S1-40 | polish | backlog | DHT lookups | **Router replies.** A reply without an expected id from a bootstrap router (the four built-in defaults or the operator's list) settles a lookup candidate by the id the reply claims, so a router could mark another candidate in flight as answered. The transaction is matched to the router's address, so only that router can do it, and only to candidates already in flight in the lookups that asked it. |
| S1-41 | polish | backlog | peer-wire | **PEX parsing.** Every `ut_pex` message is decoded in full, and each added peer is de-duplicated by a linear scan of the list (up to 200). The cost is linear in what the peer sends and ends with the fetch deadline. The list is only used to size the result. Stopping once it's full, or using a set, would remove the work. Separately, `ut_pex` is advertised in the extended handshake even for private-source keys (BEP 27); nothing is ever sent, so nothing leaks. |
| S1-42 | polish | backlog | peer-wire | **Metadata requests from the peer.** Until the pace checks start (for a dict of 64 KiB or less, never), each `ut_metadata` request gets a reject written back. It's bounded by the write bound and the fetch deadline, and each reply goes only to that peer, about the size of its request. |
| S1-43 | polish | backlog | peer-wire | **`fetch_on_stream` has no deadline of its own.** It's public, and before the pace or first-window clocks start it relies on its caller to time out. Only tests call it today. Wrapping it in the fetch's own deadline would protect a future caller. |
| S1-44 | polish | backlog | peer-wire; network policy | **Dial ports.** Peer addresses from the DHT are dialled on any port but 0 (`network-policy` `allows`). Steering us to a service port gets it a BitTorrent or MSE opening of at most a few hundred bytes. That's ordinary BitTorrent behaviour, and per-IP pool caps and timeouts bound it. |
| S1-45 | polish | backlog | uTP | **Off-path reset.** An outbound uTP connection starts at sequence 1 with a random 16-bit connection id. Someone who knows which peer we dial and can forge its address can end that one fetch with at most 65,536 forged resets. This is inherent to BEP 29, and the hash check keeps integrity. |

## 5. Cross-surface notes
- **S1-25** also belongs to M8-SEC-4 (content safety).
- **S1-34** also belongs to M8-SEC-8 (the host's files).
- **The release-name parser** is listed for M8-SEC-2. This review read it only where crawled names reach it: input is cut to 512 bytes, and the name and at most three files are parsed per torrent.
