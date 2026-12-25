# A data folder the v0.6.1 binary wrote

`data/` is a small Lodestar library as the published v0.6.1 left it. `packaging/smoke/upgrade.sh` and `upgrade.ps1` update a copy of it with this build, go back to v0.6.1, and forward again.

- **The store** is schema 27, as `data/lodestar.db.gz` (gunzipped sha256 `1d4f62fc8051f37e83c51ae87a8ba88a95e88d60501403616acda91f05f35603`). The rest is v0.6.1's search index (`v9-t2`) and hot-column snapshots, 40951 bytes in all.
- **Six synthetic torrents,** the same as in `../v051`: hashes are one byte repeated, names and file lists are made up.
- **`seal.key.fixture` and `auth.json` are throwaway fixture data** that belong to this library only: a random key from the sandbox (stored under this name because no `seal.key` is ever committed; the update test gives it its own name back), and the account v0.6.1's setup made, with the password `v061 fixture password`.
- **Left out:** the logs, the empty write-ahead log, the shared-memory index and the empty lock files.
- `SHA256SUMS` lists each file (its own sha256: `62840c9ee54d0d323245e74c02cb2ca67647d2679fc3bd13bc681341bd201470`). The bytes are never edited: a rerun gives different ones.

## How it was made
`../make-library.sh v061 <tarball>` (2026-12-25), without any network but loopback: a first start with the setup, `lodestar import start --source bitmagnet` from a throwaway PostgreSQL through a read-only role, then a start that built the search index, and a clean stop.

- **The binary:** `lodestar-0.6.1-x86_64-linux-musl.tar.gz` from the `v0.6.1` release, sha256 `ffe054617889161577e38944a2c6d3bce53ecf896b66137886d253bb6ee2694a`, which the script checks. It's the one in the release's `SHA256SUMS`, whose signature verifies against `packaging/keys/lodestar-release.pub`.
- **Checked before committing:** every file and the gunzipped store were searched for the sandbox's paths, host name, addresses, `postgres`, the import role, time-zone offsets and the password. Nothing matched.
