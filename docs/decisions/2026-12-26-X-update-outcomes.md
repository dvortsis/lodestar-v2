# X-update-outcomes decisions

- **Every end of an update or a rollback on Windows is told, once** (runner). The service used to publish only a refused rollback. Now each answer of the update helper that means "not done" is published as `failed`: a refused, failed, blocked or interrupted install, and a rollback that was refused, stopped before its first step, or waits for Windows. So the Updates page leaves "Installing" and "Restarting" in every case where the service still runs, and a notification goes out.
- **Nothing new from the helper.** `result.json` already had these outcomes. The page of an older version shows its general sentence for a code it doesn't know.
- **Once, also over a restart:** `<data>\bin\told.json` names the answer that was told last. It's a file of its own because `updater.json` refuses fields it doesn't know, and an older version may read that one after a rollback. An answer older than a day isn't told at a start, nor one for a version that was installed since.
- **An install the helper never answers** is told after the 30 minutes too, as a rollback is. Its request stays, as before, so the helper may still do it at the next start of Windows.
- **A rollback that waits for Windows (`rollback_pending`) has a notice, not an error banner.** The helper leaves the service disabled until Windows restarts, so it has to be there after a reload as well. It goes when the helper answers again.
- **`rollback_halted`:** the page only ever shows the kind that stopped before its first step, with nothing changed. After a later stop Lodestar doesn't run, and Event Viewer tells it.
- **Notifications say what happened to a rollback:** it didn't happen, Windows has to restart, or it's done as asked. A rollback that worked used to be sent as "Lodestar couldn't update". All three stay under "When an update fails or is rolled back".
  - A queued one keeps `what: failed` and gains an optional field, `rollback`. An older version ignores it and sends its own words; a kind of its own would have been dropped there.
  - To tell them apart, `rolled_back` on Windows now carries why: `manual` or `selftest`.
- **A log event of its own, `update.rollback_failed`** ("Rollback didn't happen"), with the code. It used to be written as "Update install failed". Only codes this build knows are logged, as the answer's file is one the service can write.
- **The Updates page numbers its requests,** so of two refreshes at once the newer answer wins. A new try ends the banner of the last one.
- **On Linux and Docker only that last point changes.** There, a rollback that worked is still notified as an update that didn't finish.
