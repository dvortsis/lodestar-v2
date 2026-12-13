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
  - the inputs to the child-safety core: crawled names and file lists reach the filter whole and bounded;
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
- **Method:** five fresh Opus reviewers read the surface by hand at the pinned head, one each for: bencode, KRPC and the restart decoders; the DHT node's query handling and limits; lookups, the sampler, hints and streams; peer-wire, MSE and uTP; and metainfo with the fetch path to the store. They were given the code and the spec (architecture §5, §6 and §17, with §7 for context; the `X-sec-S1-*` decisions), not anyone's opinion of it. The review session checked every finding against the code before rating it. Two of the routing findings were also reproduced in a throwaway unit test at the head, which was never committed.
- **Checked at entry-point level:**
  - **bencode:** the iterative decoder (depth, item and byte limits, slot memory charged before allocation), integer and length parsing, duplicate keys, sorted-dict lookup, and the encoder.
  - **KRPC, compact and BEP 33/42:** `krpc::parse` and `encode_into`, compact node and peer decoding, the BEP 33 Bloom filter, all of `secure_id` against BEP 42's test vectors.
  - **DHT node:** `on_datagram` through `on_query`, `reply`, `on_response` and `maintain`; transaction ids (a keyed 63-bit permutation, matched to the exact source address); announce tokens; the seen filter; every per-source and global rate limit; every per-IP, per-block and global table cap; the external-address vote; the event loop's priorities; reply sizes against request sizes for every query type.
  - **Lookups and sampling:** candidate lists, lanes, deadlines and value caps; the sampler's frontier, table, per-IP and per-block shares and intervals; hints; peer streams; the pipeline's DHT intake.
  - **Restart state:** `State::decode`, and the snapshot, marker and witness decoders (checksum, exact key set, counts and spill words validated before use, read caps).
  - **peer-wire and MSE:** framing (lengths checked before allocation, the 17 KB extended cap, skipped messages read through a fixed buffer), `metadata_size` and piece arithmetic, assembly and the SHA-1 or truncated SHA-256 check, deadlines and pace checks, MSE padding and sync limits, degenerate DH keys, method selection, RC4 against RFC 6229, and the dial path's policy checks.
  - **uTP:** the packet parser, sequence and ack arithmetic, receive and reorder bounds, the connection table (4,096 in all, 8 per IP), timeouts, and the absence of a production listener.
  - **The fetch path:** metainfo limits (size, items, depth, files, path depth and bytes) and charset handling; the store's file-tree codec and its shape pre-pass; prepare, judge and write in the pipeline; the release-name parser's input cap.
  - **Trackers:** the UDP and HTTP scrape parsers, the full-scrape stream, redirects and the resolver's address filter.
  - **`network-policy`:** `allows` and `normalize` (only 2000::/3 for IPv6; Teredo, 6to4, documentation, ORCHID and AS112 excluded; v4-mapped addresses folded; scoped IPv6 refused).
- **`unsafe`:** none in bencode, dht, metainfo, peer-wire or utp. The two Windows blocks in `network-policy` (`iface.rs`, `host_model.rs`) were read against their stated invariants, which hold; M8-SEC-8 reviewed them in full.
- **Tests re-run at the head:** `cargo test` for `lodestar-bencode`, `-dht`, `-metainfo`, `-peer-wire`, `-utp`, `-tracker-scrape`, `-network-policy`, `-release-parser` and `-pipeline`: 1,539 passed, 0 failed, 9 ignored, over 91 test and doc-test runs.
- **`/security-review`:** not run. It reads a branch's diff against `origin/HEAD`, and setting up the scratch branch the README describes was refused by this session's permission guard. The hand review above covers the surface on its own.
- **Fuzzing:** FUZZ_PLACEHOLDER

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
| S1-35 | polish | backlog | DHT routing | **BEP 42 helpers.** `secure_id::is_exempt` and `is_valid` don't fold a v4-mapped IPv6 address to IPv4 first. Every current caller does, so this only matters for a future one. |
| S1-36 | polish | backlog | DHT node | **Token comparison.** Announce tokens are compared with `==` on slices (`crates/dht/src/node/tokens.rs`), not in constant time. An 8-byte keyed hash checked over UDP gives no practical timing channel. |
| S1-37 | polish | backlog | DHT node | **KRPC byte limit.** `krpc::parse` sets no `max_bytes`. Memory is already bounded by its 4,096-item and depth-4 limits and the datagram size, so this is defence in depth only. |
| S1-38 | polish | backlog | DHT node | **Work per reply.** `nodes_for` (`crates/dht/src/node/actor.rs`) sorts the whole routing table for each family on every reply, including replies that carry no nodes and families the querier didn't ask for. The reply rate cap bounds it. Computing it only when nodes are sent, only for the families asked for, with a partial selection, would cut the cost. |
| S1-39 | polish | backlog | DHT node | **A hash dropped when the harvest channel is full.** The actor marks a hash seen before `try_send` to the pipeline. When the 4,096-slot channel is full the hash is dropped, and it isn't reported again until the seen filter rolls over (about a million inserts). |
| S1-40 | polish | backlog | DHT lookups | **Router replies.** A reply without an expected id from an operator-configured router settles a lookup candidate by the id the reply claims. A router could mark another candidate in flight as answered. Routers are the operator's choice, and the effect is small. |
| S1-41 | polish | backlog | peer-wire | **PEX parsing.** Every `ut_pex` message is decoded in full, and each added peer is de-duplicated by a linear scan of the list (up to 200). The cost is linear in what the peer sends and ends with the fetch deadline. The list is only used to size the result. Stopping once it's full, or using a set, would remove the work. Separately, `ut_pex` is advertised in the extended handshake even for private-source keys (BEP 27); nothing is ever sent, so nothing leaks. |
| S1-42 | polish | backlog | peer-wire | **Metadata requests from the peer.** Until the pace checks start (for a dict of 64 KiB or less, never), each `ut_metadata` request gets a reject written back. It's bounded by the write bound and the fetch deadline, and each reply goes only to that peer, about the size of its request. |
| S1-43 | polish | backlog | peer-wire | **`fetch_on_stream` has no deadline of its own.** It's public, and before the pace or first-window clocks start it relies on its caller to time out. Only tests call it today. Wrapping it in the fetch's own deadline would protect a future caller. |
| S1-44 | polish | backlog | peer-wire; network policy | **Dial ports.** Peer addresses from the DHT are dialled on any port but 0 (`network-policy` `allows`). Steering us to a service port gets it a BitTorrent or MSE opening of at most a few hundred bytes. That's ordinary BitTorrent behaviour, and per-IP pool caps and timeouts bound it. |
| S1-45 | polish | backlog | uTP | **Off-path reset.** An outbound uTP connection starts at sequence 1 with a random 16-bit connection id. Someone who knows which peer we dial and can forge its address can end that one fetch with at most 65,536 forged resets. This is inherent to BEP 29, and the hash check keeps integrity. |

## 5. Cross-surface notes
- **S1-25** also belongs to M8-SEC-4 (content safety).
- **S1-34** also belongs to M8-SEC-8 (the host's files).
- **The release-name parser** is listed for M8-SEC-2. This review read it only where crawled names reach it: input is cut to 512 bytes and at most three files are parsed per torrent.
