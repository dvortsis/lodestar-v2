# X-sec-cr-filter-ui decisions

Fix for APIFEAT-02 and WEBFEAT-02 (important, content safety). Surfaces: the filters API and store, and the Filters & Safety screen. Detail is held until a release with the fix is published (`docs/security/v1/README.md` §5). The runner made the calls below at step 0 (2026-12-18Z).

## Filters API and store
- **Quarantine actions find their row by hash.** False positive (its preview and its apply), Confirm and Reveal name read the one quarantine row for the hash by its key (`Store::quarantine_row`). A hash with no quarantine row is `not_in_quarantine` in a False positive preview and `entry_not_found` in an apply.
- **Release's preview reads its hash's own rows** (`Store::quarantine_row`, `Store::tombstone_row`). Its counts and its child-safety flag come from them.
- **The floor previews count every tombstone among their hashes.** Removing CS-1 entries and removing pending floor entries count each distinct tombstoned hash once, each looked up by its key (`Store::tombstones_among`).
- **The overview's `quarantine` counts every row** (`Store::quarantine_count`).
- **No new limit (runner).**

## Filters & Safety screen
- **Filters & Safety shows the server's pack conditions.** When `GET /filters` reports any `pack_conditions` or a `packs_seeded_over_rules` time, one warning sits at the top of the screen (runner):
  - it words each condition from its code, names the rule a condition names with its plain name and code, and shows the date of the seeding report through `src/lib/format`;
  - a code the screen doesn't know is shown as it came, in mono, under a generic line;
  - when a condition puts a rule in its interim mode, or the two copies of the version record differ, a line says what interim mode means.
- **Each pack a condition reaches is marked** "Not as accepted" beside its On/Off state: the pack of a rule a condition names, the spam pack for a spam signature row, and every pack when the version record is lost or its two copies differ. One notice per screen, no repeat in the Packs section (runner).
- **The notice loads only when there's a condition to show**, as its own part; the packs list loads only which packs a condition reaches (`pack-marks.ts`).
- **The notice's part that fails to load shows an error** in its place.
- **Size limits, runner call (§2.26):** the notice is placed where a user lands, so its on-demand load sits in the screen's first view. Settings FiltersScreen (first view) 31.87 → 32.0 KB (measured 31.98 kB); Filters packs list 1.56 → 1.92 KB (measured 1.91 kB); Filters pack panels 7.92 → 8.27 KB (measured 8.26 kB), which import the packs list's chunk.
- **Words:** "interim mode" is added to `docs/ui-glossary.md`. Strings are in en and zh, as the feature ships both.

## Tests
- `crates/store/src/filter.rs`, module `tests`: `quarantine_row_finds_any_row_by_hash`, `tombstone_row_finds_any_row_by_hash`, `tombstones_among_counts_a_hash_set`, `quarantine_count_counts_every_row`.
- `crates/api/src/filters.rs`, module `tests`: `quarantine_actions_find_their_row_by_hash`, `release_assessment_counts_its_hash_rows`, `floor_previews_count_every_tombstone`, `overview_counts_every_quarantined_row`.
- `web/src/lib/features/filters/screens/pack-conditions.test.ts`: every known code, the marker codes worded once, unknown and incomplete codes, the seeding report, and which packs each condition marks.
- `web/src/lib/features/filters/screens/pack-conditions-screen.test.ts`: the notice and the marks with a non-empty fixture, a rule-scoped condition marking one pack, the seeding report alone, and nothing shown for an empty fixture.
