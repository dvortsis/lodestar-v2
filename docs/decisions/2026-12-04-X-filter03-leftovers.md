# X-filter03-leftovers decisions

The fixture data directory is judged by the filter a server on it starts with. Calls were made by message with the runner.

## Scope
- The runner granted `bench/src/fixture.rs` and one line in `bench/Cargo.toml` (the workspace crate `lodestar-filter`), beside the slice's owns.

## Calls
- **The fixture's store is what today's filter makes of it.** Every filter change on a served directory has the stored torrents judged again, and the re-judge gives each torrent exactly the marks today's filter gives (§20.3). So the fixture is built with the filter a server on it loads, and the build judges every stored torrent by it, as the writer's re-judge does. The build fails if any torrent's flags would change or any would be held. A server on the fixture then judges nothing differently after a filter change that ends where it started.
- **The fixture seeds the packs as a fresh store's first start does, then keeps `unauthorised-copy` off,** as an install that was offered the packs and left that one off has it (owner-decisions §2.39: existing installs are offered packs, not flipped). It's test data, not a product default (the runner's call). The fixture's visible count stays 2,196, and no spec baseline changes.
- **The fixture's five filter-hidden torrents are hidden by a stored rule of yours** (`HIDE_RULE`), not by a flag written with no rule behind it.
- **The fixture's format is 4.** A folder built by an earlier build is refused, and `serve --fixture` asks for it to be deleted.

## Tests
- `bench/src/fixture.rs`: a server's start on the fixture, then a core rule switched off and on again. Every torrent is judged again, no flags change, nothing is held, and only the fixture's own five are hidden.
- `crates/pipeline/src/core_rejudge/tests/toggle.rs`:
  - a property test over generated stores (names your rules, the packs and the core act on; your rules; packs new, seeded by an earlier build or never seeded; one pack off or not; marks kept from commit): once the store is judged, a core rule switched off and on again leaves every stored torrent, mark, kept mark and hold as it was;
  - a store an earlier build seeded keeps its packs off through its first re-judge, and nothing gets a pack's mark, while a new store's packs mark the same torrents.
