# To name to the owner with 1.0, and in the release notes

Collected by the runner until 2026-12-28. "(told)" means the owner has read it; it still belongs in the release message if people will notice it. The private notes add a few more.

## Release notes
- **Scripted setups** have to answer the VPN question (`POST /api/v1/crawler/start`), or crawling stays stopped.
- **Balanced asks more of the network:** up to 250 DHT questions a second with 128 lookup slots (was 200 and 80); `low` helps when the home network gets slow (sentence in X-cr-balanced-rate's decisions file). About 7,100 router entries against 6,000 (estimate).
- **`serve` gives freed memory back sooner on Linux;** after an update from inside the app only once the image or package is updated too.
- **The first update from 0.6.x changes the store's format and rebuilds the search index;** every stored torrent is judged again (told). Going back needs the saved copy (told).
- **The health check** no longer turns red for a source other than the crawler (told).
- **Linux service users** must install the new `lodestar.service` (daemon-reload, restart); guide 8.5. Its `ExecPaths=` also lifts an administrator's own `noexec` mount for the two folders, for this service only.
- **Imported torrents without file lists** filled in only a few an hour on 0.6.x (measured 1.6); 1.0 is much faster.
- **A rollback puts back your library, not your choices:** own filter rules follow; alerts, collections, marks on torrents and API keys added since are lost; a setting that made a new version fail is kept. A large library takes 2 to 4 minutes longer.
- **Prowlarr always asks for a login.** On Linux it can be signed in to.
- **A torrent whose judging failed** stays or is held instead of being deleted.
- **A local mail server or proxy under another account** needs TLS or is refused; a Postgres login for a reader uses SCRAM or TLS, and a password set for a server that doesn't ask for one is refused.
- **Copied Unraid templates** have `:0.6.1` pinned. The portable version's new launcher comes only with the new ZIP (check).
- **Pause also stops tracker requests** (within about 20 s). "Lodestar has stopped saving" shows only when something waits.

## Behaviour the owner should hear about
- An install that always ran with DHT off and whose password was reset by removing `auth.json` is asked the VPN question.
- Going back to 0.5.1: an alert whose search it can't read is paused with its older search; torrents a child-safety list names are taken out of a 0.5.1 copy.
- An approval of a program on this computer can also be kept for the Prowlarr and Jackett source's port (told).
- v10's file search also finds files marked hidden.
- As root in a container whose first process hides its program, and always on macOS, the command answers `listener_unverified` for one's own proxy.
- Windows' guided qBittorrent steps need 5.3.1 or a later 5.3. qBittorrent can't be installed under the Linux service (told).
- Workers' limits leave the screen and the API refuses them (told); a worker's CPU share and memory limit do less than their names say.
- A torrent hidden by a filter rule is still scraped when opened by direct link.
- An address in Compare stays saved while Lodestar runs its own install.
- Insights: harvested, invalid and blocked counts are slightly higher; the digest says "−3.2 points"; the printed layout is new; below 1024 px a compact Pause stays in view (told).
- Search's layout changes (told); a line above the results may change in the frame a new query's rows replace the old; disabled controls at 60 %; no Help link on Search.
- An empty Unraid Intensity means "not set" (told); setup texts no longer advise forwarding the DHT port (told); 24 bytes a torrent id, so the 1 GB line is for 10 million torrents (told).
- Settings saves are synced to disk. Writes for the funnel at 200,000 keys are 398 MB an hour against 324. The workers' send queue is 4 MiB, was 8 (told).
- Judging one torrent from a source marked always adult takes up to about 55 µs against a 50 µs budget.
- The paired crawl window with bitmagnet runs after the release (told).
- A release that migrates or rebuilds can't be marked `fix`.
- `docs/legal/operator-guidance.md` section 3 was corrected.

## Raised page-size limits
In the r65 decisions file and in each pull request's own. Newest: first load 80,770 of 80,780 B; Insights overview 52,739; Discover 37,801; Welcome 13,355; First-crawl question 10,899 (new); Wizard steps 65,938; Updates 46,895; Sources first view 36,647, dialogs 43,958, listener and approval 19,901 (new); Filters first view 33,328, dialogs 37,052, marked torrents 4,623 (new), review queue 3,575, drops on a listing 2,346 (new); integrations' event names 1,653; pipeline's 4,690; listener approval 5,518; Connection screens 17,490.

**With 1.1:** the CSS part of the first load may pass 20 KB; the 100 KB total stays.
