# X-verify-opened-first decisions (PR pending)

A large imported library takes months to verify beside a busy crawl (`2026-12-25-X-verify-feed-share.md`). So an imported torrent that somebody opens is asked for next, before those the crawl sees again and before the rest of the walk (runner).

- **What counts as opening:** a signed-in person opens the torrent's details, in the drawer or on its page. The web app says so itself, once per opening and beside the details' request: `POST /torrents/{hash}/opened`, a session's alone, never an API key's. It does so for every torrent, and the server passes over those with nothing to ask for.
  - **Why a request of its own:** loading the details doesn't mean that anybody opened them. The app also does that when the pointer or the focus rests on a result, and to copy a magnet. A drawer opened after that uses what was loaded and sends no second request. So counting loads would have asked for every import somebody moved past, and missed those they opened.
- **What's asked:** only what the feeder would ask for anyway. It checks that the import still wants its metadata, isn't private, and isn't held or on the floor, as for every row.
- **Once a day** for each torrent, however often it's opened, and not within a day of the crawl's having seen it again. The feeder's memory of that ends with the process.
- **Bounded:** at most 256 ids wait. Past that one is dropped, uncounted, and opening the torrent again asks again. Opening never waits.
- **The same share of lookups,** and no change in the fetch pool. A place frees every two seconds or so at Balanced beside a busy crawl; the keys already in the pool go first, up to about a minute.
  - The walk's reserved place (one in four) is filled first, so opening many can't hold it up. That costs an opened torrent a few seconds at most.
- **Privacy: with scraping switched off (`scrape.enabled`), opening a torrent asks for nothing.** Then opening one sends nothing out, unless the torrent cache or adult enrichment is on, which have switches of their own and are off by default. With it on, trackers were already asked about an opened torrent. The guide says both. The walk over all imports goes on either way: it says nothing about what anybody looks at.
- **The page promises nothing.** One lookup finds nothing when nobody shares the torrent, and then it looks as before.
- **Metric:** `verify_feed_queued_total{via="opened"}`.
- **Size:** the drawer grows by 28 B, to 29,070 B in CI (gate 29,064 to 29,082 B, as the runner granted). `/t` and the first load stay within their gates.

## From #1783's review

- **No save of the queue without the pool.** After a panic of the built-in worker's fetch pool the server runs on, and the pool's queue read as empty. A periodic save could then delete that worker's saved keys, if the queue's changes had been dropped before. The pool now says that it's gone, and that save is skipped, as a stop's already is. The rows stay as last saved until the next start.

## Tests

- `an_opened_row_goes_first_and_once_a_day`, `the_opened_queue_is_bounded_and_never_blocks` (the feeder).
- `an_opened_import_is_queued` and `an_opened_torrent_on_the_floor_is_never_queued` (a real pipeline).
- `only_a_signed_in_person_opens_a_torrent` (the API): with a key, without either, signed in; and in `api.rs`, loading the details isn't opening.
- `an_opened_torrent_is_asked_for_only_while_scraping` (the server's link to the feeder).
- `model.svelte.test.ts`: once per opening, at once, and never for a result the pointer only rested on; a failure changes nothing.
- `no_queue_is_saved_once_its_pool_has_ended`: no save is sent once the pool has ended; one that runs is saved, with an empty queue too.
