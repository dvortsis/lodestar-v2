# X-sec-PURGE-H1-H5 decisions

A source purge removes the source from every record that names it, including the index, key scope, attribution, Insights' counts and import records. A search total is computed from the index and corrected by the rows the page itself had to leave out. Calls were made by message with the runner, and are flagged to the owner under §2.19.

Owns:
- the purge's stages, `PurgeStep`'s and `PurgePreview`'s fields, and their helpers in `crates/store/src/unverified.rs`;
- by the runner's grants:
  - `import::repair::LEFT_BEHIND` in `crates/store/src/import.rs`, and its reading in `upgrade_unverified` (`crates/store/src/lib.rs`);
  - `plugin_names` and `plugin_name`'s public rule in `crates/api/src/torrents.rs`;
  - `/search`'s total in `crates/api/src/search.rs`, and one doc line on `total_approx` in `crates/api/src/dto/search.rs`, with `web/src/lib/api/openapi.json` and `schema.d.ts` regenerated;
- their tests (`crates/store/tests/purge_records.rs`, `crates/store/tests/purge_imports.rs`, `crates/api/tests/provenance.rs`, `crates/api/tests/search_keys.rs`), and this file.

## The index and key scope
- **A torrent the purge keeps is logged for the index** (`reindex_log`), as one it deletes is: its document names its sources, and the next pass writes it without the purged one.
- **A source that's purged, or being purged, is no source a key names:** `source:` from a key gets the refusal any non-public source gets (`key_source`), and a key's source facet doesn't list it.

## Attribution and Insights
- **A torrent the purged source was first to find names a remaining source:** the one with the lowest id, since no source's own time is stored, or none when it has no other. `discovered_at` stays.
- **Its funnel goes whole:** every `cohort_hour` and `cohort_day` row of the source, and its `rollup_hour` and `rollup_day` rows of the metrics counted by source (harvested, rediscovered, dropped and newly stored). A (cohort, source) group goes as one, so every other source's cohorts keep their counts.
- **Its newly-stored count follows its first source,** at its `metadata_at` hour, or that hour's day once compacted.
- **The store mirrors those metric codes** (1 to 4), as `lodestar_api::insights::codes` does: the pipeline persists them, append only (`lodestar_pipeline::metric`).

## Import records
- **Every candidate of the source's import jobs is deleted, except a private one,** and every membership of its jobs. A private candidate keeps its hash and privacy, with its name and size cleared: candidates fold into the oldest row, so the claim may be another job's, and a later import of that hash is private by it (IMP-4).
- **A torrent no other job holds, whose info was verified, loses the import's marks:** its `import_quality` row and `flags::IMPORTED`, logged for the index. Insights' imported total takes it off, and its newly-stored count adds it, as a repair would count it.
- **A torrent the purged source alone described keeps its hash and is fetched again.** It stays an import whose info is unknown: its name becomes its hash in hex; its file list (and file count), parsed record, extra data and any raw info go; what was derived from them (content type, junk score, group, composition) is cleared and the classifier's generation moves; its quality reads partial and unknown, its privacy kept. The verify feeder wants it (`wanted.rs`); a private one is never fetched.
- **A row that a source removal leaves behind becomes a plain row once a fetch here verifies it** (`import::repair::LEFT_BEHIND`, a quality value outside `repair::ALL`: no repair reads or runs it, and any other quality write drops it). Insights counts it as newly stored at that fetch. A remote worker's record leaves the row marked. Every other import keeps its mark through a fetch.
- **Your own records stay:** notes, labels, favourites, collections and corrections, as `remove_import_job_records` keeps them.
- **This stage runs after the torrents stage,** so a torrent only the source found is gone with its memberships, and the move of newly-stored counts sees the imported flag. It pages by job, and every step that deletes or clears text, a private candidate's strip included, scrubs the WAL (`docs/decisions/2026-10-22-runner-secure-delete.md`).

## The preview
- **`PurgePreview` counts all of it,** field for field with the purge's summed steps, in the same short paged reads: candidates deleted and kept stripped, memberships, marks cleared, torrents fetched again, newly-stored counts moved and added, rollup and cohort rows, and first sources moved. Store-only: no API, DTO or schema change.

## A page's total
- **A search total is computed from the index and corrected by the rows the page itself had to leave out:** an estimate (`total_approx`) when more matches lie past the page. A `/…/` pattern that ran out of time says so with `stopped`, never with `total_approx`.
