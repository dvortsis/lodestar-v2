# A data folder the v0.6.0 binary wrote

`data/` is a small Lodestar library as the published v0.6.0 left it. `packaging/smoke/upgrade.sh` and `upgrade.ps1` update a copy of it with this build, go back to v0.6.0, and forward again.

- **The store** is schema 26, as `data/lodestar.db.gz` (gunzipped sha256 `3ab1a3b5b6f8618fe5f1aa5beed3698bc625238bf19c6da458809d642618ee6d`). The rest is v0.6.0's search index (`v9-t2`) and hot-column snapshots, 40860 bytes in all.
- **Six synthetic torrents,** the same as in `../v051`: hashes are one byte repeated, names and file lists are made up.
- **`seal.key.fixture` and `auth.json` are throwaway fixture data** that belong to this library only: a random key from the sandbox (stored under this name because no `seal.key` is ever committed; the update test gives it its own name back), and the account v0.6.0's setup made, with the password `v060 fixture password`.
- **Left out:** the logs, the empty write-ahead log, the shared-memory index and the empty lock files.
- `SHA256SUMS` lists each file (its own sha256: `cf59429813054a8248f3a244b3662e21bae9c61d05a6139561bdbe62ec1cac22`). The bytes are never edited: a rerun gives different ones.

## How it was made
`../make-library.sh v060 <tarball>` (2026-12-25), without any network but loopback: a first start with the setup, `lodestar import start --source bitmagnet` from a throwaway PostgreSQL through a read-only role, then a start that built the search index, and a clean stop.

- **The binary:** `lodestar-0.6.0-x86_64-linux-musl.tar.gz` from the `v0.6.0` release, sha256 `d044991cbbaa4c1c4ad4e87059c2d04a7265513fe4515e2be2e7ae7967d76a76`, which the script checks. It's the one in the release's `SHA256SUMS`.
- **Checked before committing:** every file and the gunzipped store were searched for the sandbox's paths, host name, addresses, `postgres`, the import role, time-zone offsets and the password. Nothing matched.
