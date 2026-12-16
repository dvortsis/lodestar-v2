# Runner records r60 decisions

Covers #1503.

## Slices
- **X-sec-S6-11 (#1503):** S6-11 (blocking), S6-12 (important) and S6-23 (polish); surface: the cluster's connections and sessions (M8-SEC-6). Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5).
  - It joins R-sec-cut's deps, since S6-11 is blocking, and G-v1-security's, as r59 said it would once its entry landed.
  - Its behaviours and numbers are in `docs/decisions/2026-12-15-X-sec-S6-11.md`.

## §2.26 calls (the runner's)
- **#1503's connection limits:**
  - 8 pending connections per address, 32 per IPv4 /24 or IPv6 /56, 64 per IPv6 /48, and 256 in all;
  - a ClientHello deadline of 3 s and a `Hello` deadline of 5 s;
  - at most 2 connections per worker authenticated and not yet registered;
  - a 1 s bound on the `Stop` and close of a revoked, replaced or silent session.
- **A full table:**
  - it takes the slot of the oldest unauthenticated connection in the busiest group;
  - in a tie, the slot comes from a group other than the newcomer's.
- **A join token not in memory** reloads the PKI only for a live record in the store, so a token another process just made redeems at once.

## Follow-up candidates (not sliced yet)
- Exposing the cluster's prefix caps in `[cluster]`.
- An eviction counter in `FleetSnapshot`.
