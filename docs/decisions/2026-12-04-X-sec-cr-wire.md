# X-sec-cr-wire decisions (part A)

WIRE-02, WIRE-03 and WIRE-04, blocking, wire parsers. The detail stays held under `docs/security/v1/README.md` §5. The runner made these calls by message.

## Scope

- Part A changes the parser crates and the scrape client only: `crates/bencode`, `crates/metainfo`, `crates/tracker-scrape`, `fuzz`. Wiring in `crates/pipeline` and `crates/lodestar` is part B.

## Calls

- **HTTP scrapes reach public addresses only.**
  - Every routed HTTP scrape client resolves a tracker's name to its public addresses only, less blocklisted ones; a name with none fails (`Error::NotPublic`).
  - A redirect may not leave https for http, nor go to a literal address that isn't public or is blocklisted, and is refused when its history can't be read.
  - A tracker the user named by a private address (one on their own network) may follow redirects to private-network addresses only (RFC 1918, IPv6 unique-local), and to loopback only when it is on loopback itself.
  - A LAN tracker named by host name stops being scraped until part B; one named by address keeps working.
- **Decoding has a memory budget.**
  - A bencode decode can be given a budget for the memory it holds (`DecodeOptions::max_bytes`). Each container's growth, and the scratch a duplicate-key check needs, is charged before it's allocated, and a decode past the budget fails (`ErrorKind::MemoryLimit`). `decode_sized` reports the most it held at once. Containers grow by doubling from one slot.
  - Every metainfo decode gets a budget proportional to its input with a fixed ceiling: `min(32 × input + 64 KiB, ceiling)` (`DECODED_PER_BYTE`, `DECODED_SLACK`, `Limits::decode_ceiling`). The ceiling is derived from the limits: room for `max_files` files with 8-segment paths, rounded up to a MiB and never under 64 MiB (116 MiB at the defaults). File lists whose path segments are at least a byte long fit the proportional part, and a torrent at `max_files` fits the ceiling. A torrent whose decoded form exceeds the budget is refused as oversize (part B reports it so).
  - A metainfo parse refuses a top-level value that isn't a dictionary before decoding it.
  - A `.torrent` is decoded once whole and its info dict once on its own, never both held at once, and an info dict's decoded tree is dropped before its file list is built.
  - `Limits::parse_reserve` is the memory one whole parse may hold at once, for a caller to reserve: the ceiling times 1.6, rounded up to a MiB (186 MiB at the defaults), from a measurement recorded beside it.
- **A parse's legacy text is bounded.**
  - A name is held to the name limit in both its forms.
  - Encoding detection reads at most its cap of text in all.
