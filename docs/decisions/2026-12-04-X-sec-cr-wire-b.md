# X-sec-cr-wire decisions (part B)

WIRE-01 (important, wire parsers) and the wiring of part A's fixes. The detail of part A's findings stays held under `docs/security/v1/README.md` §5. Part A's file is `2026-12-04-X-sec-cr-wire.md`. The runner made these calls by message.

- `crates/metainfo` granted by the runner at step 0.

## Calls

- **WIRE-01: a fetched dict is parsed under the node's own bound.**
  - The prepare stage's limits come from the bound its fetcher uses: `fetch.max_metadata_mib` on the main node (held to `MAX_METADATA_MIB`), `MAX_METADATA` on a worker. A hash-verified dict over 16 MiB but within the setting is stored, as the setting says.
  - A dict refused for its size is lost as oversize, not invalid (architecture line 138): its bytes, its decode's memory, its file count or its item count. Name and path lengths, and anything else, stay invalid. An oversize loss after the fetch is a funnel loss, as a fetch's oversize is, and isn't counted at the gate.
  - Every later parse of a stored dict uses `parse::STORED_LIMITS` (64 MiB, the setting's ceiling), so whatever was admitted reads again. Compile-time checks hold each node's fetch bound to it. Re-verification parses under it, and counts a dict too large for its own limits as unverifiable, never as the worker's fault.
- **Part A's budget, wired in: one parse pool per node.**
  - The prepare stage, torrent-cache files, uploads (the file, then its info dict) and re-verification reserve room before they parse, and give it back when the parse ends, on success, error, panic or a cancelled caller. Reserves are served in the order they ask, so a large one isn't overtaken by small ones.
  - A parse reserves 2.75 times its decode budget (`Limits::decode_budget`): the parse and the store's preparing of it, the raw archive's decode included. Measured with peak resident set per shape (`crates/pipeline/tests/parse_reserve.rs`), the largest legal file lists reached 2.51 times. Part A's `Limits::parse_reserve` covers the parse alone.
  - The main node's pool holds the largest reserve its limits allow, and never less than the largest upload's or cached file's, which don't follow the fetch setting (319 MiB at the defaults, transient). A fetched dict that can't get room within 30 s is lost as oversize and logged with its own reason (`parse_busy`); a held cached file stays held; nothing is parsed unreserved.
  - An upload too large to read within its limits is answered as too large, not malformed.
  - A worker's pool is 32 MiB, and its decodes are capped to fit it (`Limits::max_decoded_bytes`, new in metainfo). A dict whose decode really needs more is lost as oversize, which hands it back to the main node (the existing hand-back). A dict whose per-byte budget is over the pool but whose decode fits is parsed on the worker.
  - A worker's `ram_mb` now sets aside the 32 MiB before counting fetch-pool keys, about 34,000 fewer keys for a given `ram_mb`. At the defaults a worker stays within §3's 256 MB read as 256,000,000 bytes (168 + 44 + 32 MiB, about 244 MiB).
- **LAN trackers named by host name are scraped again.**
  - A single-label name, or one under `.lan`, `.local`, `.home.arpa`, `.internal` or `.localdomain`, is on the user's own network: public DNS doesn't answer for those. Such a name may be reached at its private-network addresses (RFC 1918, IPv6 unique-local) as well as public ones; never loopback, link-local or any other special range, and never a blocklisted one.
  - Its redirects follow part A's rule for a tracker named by a private address, unchanged: private-network addresses only, and no name.
  - No other tracker's redirect may name such a host: its private answers are for the user's own tracker only.
  - The same rule now applies over UDP: a tracker named by host is reached at the addresses above only. A tracker named by address is reached as named.
  - With an interface set (X-vpn-bind), no name is looked up, a LAN name included.
- **Pipeline health:** a scrape target refused as not public logs as `not_public`, not `other`.
