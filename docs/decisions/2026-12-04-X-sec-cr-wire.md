# X-sec-cr-wire decisions (part A)

WIRE-02, WIRE-03 and WIRE-04, blocking, wire parsers. The detail stays held under `docs/security/v1/README.md` §5. The runner made these calls by message.

## Scope
- Part A changes the parser crates and the scrape client only: `crates/bencode`, `crates/metainfo`, `crates/tracker-scrape`, `fuzz`. Wiring in `crates/pipeline` and `crates/lodestar` is part B.

## Calls
- **HTTP scrapes reach public addresses only.**
  - Every routed HTTP scrape client resolves a tracker's name to its public addresses only, less blocklisted ones; a name with none fails (`Error::NotPublic`).
  - A redirect may not leave https for http, nor go to a literal address that isn't public or is blocklisted.
  - A tracker the user named by a private address (one on their own network) may follow redirects that stay on that network, and reaches loopback only when it is on loopback itself.
  - A LAN tracker named by host name stops being scraped until part B; one named by address keeps working.
- **Decoding has a memory budget.**
  - A bencode decode can be given a budget for the slot memory of the value it builds (`DecodeOptions::max_bytes`). Each container's growth is charged before it's allocated, and a decode past the budget fails (`ErrorKind::MemoryLimit`). Containers grow by doubling from one slot.
  - Every metainfo decode gets a budget proportional to its input with a fixed ceiling: `min(32 × input + 64 KiB, 64 MiB)` (`DECODED_PER_BYTE`, `DECODED_SLACK`, `MAX_DECODED`). Every legal shape fits the proportional part; a torrent whose decoded form passes the ceiling is refused as too large to read, which part B reports as oversize.
  - A metainfo parse refuses a top-level value that isn't a dictionary before decoding it.
  - A `.torrent` is decoded once whole and its info dict once on its own, never both held at once.
- **A parse's legacy text is bounded.**
  - A torrent's `name` is held to the name limit in both its forms.
  - A labelled path is compared as encoding evidence only when its legacy form fits a path's byte limit.
  - Encoding detection reads at most its cap, within each piece of text as well as between them.
