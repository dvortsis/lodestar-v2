# X-update-failure-words decisions

- **A rollback that didn't happen says so on Settings → Updates (Windows, the installer's version).** It used to read "The install failed." The page now says that the rollback didn't happen, that nothing was changed, which version runs, why, and what to do.
- **The page tells the two apart by the version named.** The helper's answer to a rollback names the running version; an install names the newer one. So the server sends nothing new for this.
- **"Nothing was changed" holds for each of them.** The helper refuses before its journal is in place, and it stops the service before it touches the program or the library.
- **A rollback the helper never answers is published too,** as `failed` with `helper_unanswered` and the running version, after the 30 minutes the service already waited. Until then the page stayed at "Restarting". This is the only change to the server.
  - Some refusals end this way: the helper leaves without an answer when the data folder or its own folder isn't private (`bin_unchecked`, `staging_not_private`), or when it can't read the request. Those codes never reach the page, so it has no words for them.
  - They aren't in Event Viewer either. The text names Task Scheduler, which shows whether the helper ran, and the installer's Repair, which makes the data folder private again.
- **The words for a refusal before it's sent are the same ones,** with two that were missing: the update files can't be read or written (`io`), and Windows can't start the helper's task (`helper_unavailable`). A failed install uses the second one too; its other words stay.
- **Two of the helper's codes have no words of their own:** `request_stale` needs an hour, and the service stops waiting after 30 minutes; `request_version` needs a helper of another version than the service. If one ever came, the page says that the rollback was refused for a reason it doesn't describe, and that nothing was changed.
- **What the helper accepts or refuses doesn't change.**
