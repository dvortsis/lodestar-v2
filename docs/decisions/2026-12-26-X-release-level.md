# X-release-level decisions

- **A release with `migrates` or `reindex` true can't be a `fix`** (runner, 2026-12-26). The app promises for "Fixes only": "Bug and security fixes. No data migrations." (architecture §12.2). Nothing checked it, and v0.6.1's file said `fix` with `migrates: true`.
- **It's checked with the metadata file,** in the release's first job and, through that, in `release_ready.py` before the tag. A release candidate is held to it too: its file is the final version's.
- **A security fix that migrates** is graded `feature` with `security: true`. "Always install security fixes" then still installs it; "Fixes only" without that choice doesn't.
- **Only the release being made is asked.** v0.6.1's entry is published and signed. Later update lists carry it on unchanged, and a test builds one from the real file.
- **A changed setting isn't checked,** though §12.2 counts it too: the file has no field for it.
