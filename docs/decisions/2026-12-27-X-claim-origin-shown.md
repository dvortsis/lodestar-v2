# X-claim-origin-shown decisions (PR pending)

The owner asked for both parts (2026-12-26). No verdict changes, and nothing is released.

- **The review queue says when a text came from a source's listing** (architecture §20.3). "Reveal name" says so too, before the password and beside the name.
- **A listing is** what a source claims about a torrent, or an import's record. The name of a stored torrent counts as one while it's an import's and nothing has verified it.
- **A hold by the hash alone** (the floor's entries, a list) reads no text, so it's marked only when a listing's name was sealed with it.
- **A text can join both:** a source's details are judged beside the torrent's own name, and that hold is marked. So the words are "may not be the torrent's own name".
- **What a remote worker fetched** counts as the torrent's own metadata, except on an import it completed.
  - **Limit:** when the crawl fetched the torrent for itself and an import of it was stored meanwhile, a hold made as that fetch is stored counts it as the torrent's own.
- **Each hold keeps the mark** (`listed` on `quarantine` and `tombstones`, schema V30). A hold from before V30 has none: the API answers null, and the screen says nothing about it.
- **The core's drops that read a listing can be listed** under the review queue, with their count, by hash, rule and time (`GET /filters/tombstones?listed=true`). No name is kept, so none is shown. Drops by your own rules, packs and lists aren't in it. Adult holds are left out while "Show adult content" is off.
- **A hash with two holds** has the mark of the one whose rule it shows. A copy of a hold on a paired hash that an older copy's restore writes has no mark.
- **A rollback carries the marks** with the holds. A copy from before V30 has no place for them.
- **The guide's sentences for this are M8-DOC-3b-5's.**
- **Schema V30 only adds:** the two columns, and an index of the drops the list shows.
