# R-sec-cut decisions: a release's update metadata is checked before anything is built

The update manifest of a release reads `docs/releases/v<version>.update.json` from the tagged commit. That job runs last, after the owner has published the release, and a re-run reads the same commit. A file missing there could never be added, and a candidate didn't show it: without the file, a candidate gets cautious default values.

- **`package-gate` now fails a tag whose metadata file is missing or invalid** (`update_manifest.py check-metadata`). Every image and package job needs that job, so nothing is published. A candidate such as `v0.6.0-rc.1` needs the file of the release it's a candidate for.
- **A release with manual steps must be `major`** (architecture §12.2: a feature release never needs manual steps). The check refuses anything else.
- **0.6.0's values:**
  - `level: major`, `manual_steps: true`: someone who opens Lodestar by a dotted name has to allow that name.
  - `security: true`.
  - `migrates: true`, `reindex: true`: store schema 12 to 26, and the search index is rebuilt once.
  - `reindex_bytes: 13400000000`: the indexes' extra disk measured at 10 million torrents (rebuild-10m, r4), the largest library measured. It's one number for every library, so a small one is asked for more free space than it uses. The store's snapshot is counted by the installer itself.
  - `min_from: 0.5.1`: the only earlier release, and the only one the upgrade is tested from. v0.5.1 has no updater, so these values are read only by later versions and development builds.
- **A change to one of these files alone runs the update manifest's tests** (`ci_changes.py`), which check every committed one.
