# X-release-sheet decisions

- **One page for the owner's release day:** `docs/operations/release-day.md`. It has only what nobody else can do: one script, four approvals, what to read before two of them, and when to stop. The reasons and the failures stay in `release.md`.
- **The owner's script isn't in it.** The runner makes it for the day; the page says what it does and what should appear. `release_ready.py` prints the three values it needs.
- **Approvals 3 and 4 in one sitting.** Between them the Docker images are public and the release page isn't.
- **The rehearsal, `v1.0.0-rc.1`, ends with a rejected approval 4** (runner, 2026-12-25). A candidate offered on Beta would change the library of everyone who installs it. The page says that the run then ends red and that it isn't a fault.
- **The tests between the candidate and the release run on testerbox** (owner, 2026-12-25), one after another. The 24-hour Linux test and the crawl's new measurement are one run (runner). About 3 days, and one in reserve: since CR-0w (`2026-11-27-CR-0w.md`) a start no longer pauses sampling for 6 hours; the day for the 10M benchmark and the search-quality run is an estimate.
- **The release text is read before the script.** The tag uses up the version number, so a mistake found at approval 3 would cost it.
