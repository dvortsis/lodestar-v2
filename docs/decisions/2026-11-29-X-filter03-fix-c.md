# X-filter03-fix-c decisions

FILTER-03, blocking, child-safety core, part 3: a hybrid swarm's two hashes are held as one, the floor-marked lists' per-connection copy follows additions by what they add, and the re-judge classifies with your Not junk correction. The detail stays held under `docs/security/v1/README.md` §5. Calls were made by message.

## Scope
- The runner granted, beside the slice's owns:
  - `crates/sources-importers/src/**`: an import's decision carries the hash a hash rule matched, and the test constants;
  - `crates/search/tests/import_verified.rs`, `crates/store/tests/import.rs`, `crates/store/tests/workers.rs` and `crates/store/tests/import_insights.rs`: their test constants;
  - `crates/store/tests/swarm.rs`: its V4 fixture drops the V19 objects.
- One schema version (V19) holds the pairing record and the floor-list sync, with their tests, in one PR (the runner's call).

## Calls
- **A hybrid's v1 hash and truncated v2 hash are recorded as one swarm (`swarm_pairs`) when proven:** an info dict verified on this node, in the write's own transaction (`Store::write` of a torrent with its dict's bytes, `commit_live` for a fetched result, and `promote_from`). A remote worker's result, a torrent without its dict's bytes, a partial file list and a single hash record nothing.
  - `swarm_pairs` holds one row per hybrid verified on this node, whether or not it's still stored, and isn't pruned: hashes only, two per row.
- **A hold under either hash of a pair holds the other.** One store-side check (`pairs::held_hashes`) reads a write's hashes and the hashes paired with them against the floor's hash entries, what floor-marked lists hold, tombstones and quarantine. Every write path asks it: fetched results, imports, promotions and the torrent cache's hand-off.
- **A worker's floor report skips a hash with anything stored, unverified or a candidate under it or under a hash paired with it,** as under the hash itself.
- **Intake refuses a hash paired with a held one:**
  - `Store::held_among`, which intake's held set and the cluster's held answers read, counts a hold on a hash paired with it;
  - a start seeds intake's set with every held hash's partner (`Store::held_partners`);
  - a write the store holds puts its hashes in the set;
  - the writer brings its floor-list copy up to date before taking intake's lock, so the checks under it don't rebuild.
- **Whatever deletes under a held hash deletes under its partner,** in the same transaction:
  - every floor addition, Report and Confirm;
  - the start-up sweep, from either side it walks;
  - the unverified items and import candidates under it. A hold row's own triggers clear those under the partner as under the hash.
- **A dropping list's put-aside reaches what's stored under a listed hash's partner,** and a stored torrent is judged under the hashes paired with its own (`reclassify::Stored::partners`).
- **A write whose torrent is paired with a hash it doesn't carry waits to be judged with that hash,** whatever its engine's version.
- **A release lifts the copy of a hold that a held hybrid gave its other hash** (same rule and time), in the same transaction: by hash, in a batch, by row and by a rule's hashes. So does a confirmation, sealed name and all: the floor entry holds the pair. A hash is reported free only once no tombstone or quarantine row holds it or its partner.
- **An import's decision names the hash a hash rule matched (`Decision::matched`), from the engine (`Engine::matched_hash`).** A candidate that pairs the stored row with a v2 hash it claims is held by a hash rule when the rule matched the candidate's own hash: its hold and hits are written under that hash, and what's stored under it is deleted. A match on the claimed hash is judged as a content rule's.
- **The snapshot purge loses what's under a held hash's partner** as under the hash.
- **A rollback's copy takes the pairs:**
  - A copy with `swarm_pairs` takes the live store's pairs, and its build's checks follow them.
  - A dropping list's put-aside or hold in a copy reaches what's under a listed hash's partner, by the copy's pairs or, in an older copy, by the live store's.
  - In a copy whose build doesn't read the pairs, a torrent under a dropping list only through a listed hash's partner is held as the list holds (tombstone or quarantine, deleted and logged), whether or not that build knows the put-aside.
  - An older copy, whose build doesn't know them, has them applied. For a pair with one hash held there, the other gets a copy of the hold's tombstone or quarantine row. A floor hash's partner gets a tombstone under the floor's rule, never a floor entry. Whatever is stored under either hash is deleted and logged for the indexer.
- **The floor-marked lists' copy (`temp.floor_lists`) follows a change that only adds by what it adds:**
  - Each such change keeps the hashes it added under its generation (`floor_lists_delta`), and only the latest few are kept. A very large addition keeps none: adding it costs about what a rebuild does.
  - A copy behind by such changes, all still kept, adds them.
  - A change that takes something away writes none: switching a list off, removing it, or settling its pending removals. A copy behind one, or further behind than what's kept, is rebuilt from the lists.
- **The re-judge classifies a stored torrent with your Not junk correction,** as the stored row was classified. A junk-score rule doesn't mark a torrent you corrected.
- **Schema V19 adds `swarm_pairs`, its triggers and `floor_lists_delta`.**
  - Hashes only, no names.
  - The migration records the pairs of the stored hybrids this node fetched and verified (no import, partial file list or remote worker's row): a subset of the hybrids stored, which the pairs of later verified fetches add to. It deletes nothing; the start-up sweep, which runs before the API serves, applies the holds through the pairs.
  - An older build refuses the V19 store as too new and changes nothing.
  - The pre-V19 snapshot restores and opens under either build.
  - The snapshot purge's plan for V19 is V18's.

## Costs
Measured on the build VM (4 cores), release build, with half the stored torrents hybrids with their pairs and 10,000 tombstones (`pair_costs_on_1m_and_10m_stores` and `floor_version_costs_at_100k_and_1m` in `pair_tests.rs`, both `#[ignore]`):
- **The start-up sweep walking the held hashes,** the side it takes while the holds are fewer than the stored torrents: 0.3 s at 1M torrents, 0.4 s at 10M.
- **The sweep walking the stored torrents,** the side it takes once the holds outnumber them: 6.3 s at 1M, 145 s at 10M. Each hash is one statement that also reads its partners' holds.
- **Intake's seed of held hashes' partners at a start** (`held_partners`), driven from the held hashes: 17 ms at 1M, 52 ms at 10M.
- **A floor-marked list version adding 100k or 1M hashes, each with a partner,** in its one transaction: 1.4 s and 14.7 s.

## Tests
- **Store:**
  - `pair_tests.rs`:
    - only a dict verified here records a pair;
    - every hold kind on either hash removes what's stored, unverified or a candidate under the other;
    - the sweep reaches a partner from either side;
    - a write under a held hash's partner is held;
    - a failed floor add keeps the partner's row;
    - every release kind lifts the partner's copy, and leaves a partner's own hold;
    - a dropping list puts aside what's under a listed hash's partner;
    - a write paired outside its own hashes waits;
    - Report deletes under the partner;
    - intake reads a held hash's partner as held, and a start lists every such partner;
    - a confirmation takes the partner's copy;
    - a release keeps a hash whose partner the floor holds;
    - a worker's report skips a hash whose partner has rows.
  - `floor_tests.rs`: a copy behind only additions catches up by them, and one behind a removal, a very large addition, or too far behind is rebuilt. A property test: over any sequence of list versions, switches, settled removals and removals, a copy brought up to date at any point holds exactly what the lists hold.
  - `schema.rs`: V19 on a populated V18 store, down to the snapshot under a V18 build, and up again. Older builds refuse the store.
  - `snapshots.rs`: a rollback's copy takes the live store's pairs, as a current copy and as an older one, and follows a dropping list through them: put aside where the build reads the pairs, held as the list holds where it doesn't.
  - `import.rs`: a claimed pair's hash-rule hit holds only when the rule matched the candidate's own hash.
- **Pipeline:**
  - `core_rejudge/tests/pending.rs`: a waiting torrent is judged under its partners, and the re-judge classifies with a Not junk correction;
  - `writer.rs`: a result paired with a held hash is blocked, and intake refuses its hash after.
- **API** (`floor_invariant.rs`): the property test gains a hybrid's row left with one form only. Over the same interleavings, no stored or indexed row is under a floor hash through its pair, and none is served or, once judged, stored under the dropping list through its pair. A fixed case covers each way the floor grows, for either form.
