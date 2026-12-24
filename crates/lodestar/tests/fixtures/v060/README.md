# A data folder the 0.6.0 binary wrote

`data/` is a Lodestar data folder as the released 0.6.0 binary left it: the library of `../v051`, updated by one start of 0.6.0, signed in to once to accept the Legal Notice, and stopped cleanly. `tests/upgrade_v060.rs` starts this build on a copy of it and checks the update a 0.6.0 user's first start makes, and the way back.

## What it holds
- **The store**, schema 26, as `data/lodestar.db.gz` (gzip of `lodestar.db`). The test gunzips it into its copy.
- **0.6.0's search index** (`data/index/v9-t2/`), its hot-column snapshots (`data/hot/`) and the import's cursor.
- **`seal.key` and `auth.json` are throwaway fixture data**, those of `../v051`, with the password `v051 fixture password`.
- `.gitignore` leaves out every `seal.key`, so after a regeneration add this one with `git add -f`.
- **The torrents are the six synthetic ones of `../v051`.** Nothing real.
- **Left out:** `logs/` (it names the work folder), the snapshot of v0.5.1's store that 0.6.0 took, the empty write-ahead log, the shared-memory index and the empty lock files.
- `.gitattributes` keeps every file's bytes as committed on every OS. `SHA256SUMS` lists each file under `data/`, and the test checks every file against it, and that it lists them all, before it starts.

## Where the binary came from
- **Release:** the `v0.6.0` tag's GitHub release, `lodestar-0.6.0-x86_64-linux-musl.tar.gz`.
- **sha256:** `d044991cbbaa4c1c4ad4e87059c2d04a7265513fe4515e2be2e7ae7967d76a76`, the same as the release's `SHA256SUMS`.
- **Signature:** the release's `SHA256SUMS.minisig` verifies against `packaging/keys/lodestar-release.pub` (key ID `02910813433E81E0`, trusted comment "Lodestar v0.6.0 SHA256SUMS"), checked the same way as for `../v051`.

## How it was made
`make-fixture.sh <tarball>` (Linux x86_64, as root) regenerates `data/` and `SHA256SUMS`. It checks the tarball's sha256, then runs everything in a new network namespace with only loopback, so 0.6.0 can't crawl or reach any outside host. It waits until the new index serves, v0.5.1's index is gone and every torrent is judged, then stops the server and checks the store: schema 26, six torrents, SQLite's own integrity check.

A rerun gives different bytes (times, index segment names), so the test checks behaviour, never the fixture's exact contents beyond `SHA256SUMS`.
