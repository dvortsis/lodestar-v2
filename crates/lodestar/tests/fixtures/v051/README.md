# A data folder the v0.5.1 binary wrote

`data/` is a Lodestar data folder as the released v0.5.1 binary left it: six synthetic torrents imported, then one start that did the first-run setup and built its search index, and a clean stop. `tests/upgrade_v051.rs` starts this build on a copy of it and checks the upgrade a v0.5.1 user's first start makes.

## What it holds
- **The store**, schema 12, as `data/lodestar.db.gz` (gzip of `lodestar.db`). Raw, it's 1.19 MiB of mostly empty 16 KiB pages (sha256 `23d851030b028dd0a6e0124862014ceddfd3800ac38228ca96748feb2723aa57`); gzipped, 9 KB (sha256 `fe50344b28c3d1ca244360e21ff9d781b524ae65126175d0a9bff738b7fed2d7`). The test gunzips it into its copy.
- **v0.5.1's search index** (`data/index/v5-t1/`), its hot-column snapshots (`data/hot/`) and the import's cursor.
- **`seal.key` and `auth.json` are throwaway fixture data:** a random key from the sandbox, and the account v0.5.1's setup made, with the password `v051 fixture password` and Legal Notice 3 accepted. The test signs in with it.
- **Left out:** `logs/` (it names the sandbox's work folder), the empty write-ahead log, the shared-memory index and the empty lock files. v0.5.1 and this build recreate them.
- **The torrents are synthetic:** hashes are one byte repeated (`a1…a1` to `a6…a6`), with made-up names ("Fixture Quokka Documentary 1080p" and so on) and file lists. Nothing real.
- **Size:** 29,676 bytes in `data/`.
- `.gitattributes` keeps every file's bytes as committed on every OS. `SHA256SUMS` lists each file under `data/` (its own sha256, which pins the whole fixture: `1ff19a04261811de273e24e46026f76a2bb1b666c576893273575b3210377cab`), and the test checks every file against it, and that it lists them all, before it starts.

## Where the binary came from
- **Release:** the `v0.5.1` tag's GitHub release, `lodestar-0.5.1-x86_64-linux-musl.tar.gz`.
- **sha256:** `f0271d1e3c5beaae52a5204b55ab3f5121f60da42f651fde91ae8b9d688284ba`, the same as the release's `SHA256SUMS`.
- **Signature:** the release's `SHA256SUMS.minisig` verifies against `packaging/keys/lodestar-release.pub` (key ID `02910813433E81E0`, trusted comment "Lodestar v0.5.1 SHA256SUMS"). minisign wasn't installed, so it was checked with a short Ed25519 check of the same format (the BLAKE2b-512 prehash, then the global signature over the trusted comment).

## How it was made
`make-library.sh v051 <tarball>`, one folder up, regenerates `data/` and `SHA256SUMS`. The committed files were made on 2026-12-13 (Linux x86_64, as root) by the script it grew out of, with the same steps:
1. It checks the tarball's sha256, then re-runs itself in a new network namespace (`unshare -n`). Only loopback exists there, so v0.5.1 can't crawl or reach any outside host.
2. It starts a throwaway PostgreSQL 16 on a Unix socket only, holding bitmagnet 0.10's three tables with the six synthetic torrents.
3. It runs `lodestar import-bitmagnet` from it with the DHT off: 6 read, 6 new.
4. It runs `lodestar serve` once: it does the setup through `POST /api/v1/setup` with the logged token, the password and notice 3, as the browser would; then, once `lodestar stats` reports the index ready, it stops it with SIGTERM. The log says it stopped cleanly; its HTTP-client and blocklist errors show there was no network.
5. It copies out what's listed above, from a short-lived folder under `/tmp`.

A rerun gives different bytes (times, the key, index segment names), so the test checks behaviour, never the fixture's exact contents beyond `SHA256SUMS`.

## Checked before committing
Every file, and the gunzipped store, was searched for the sandbox's paths (`/tmp`, the work folder's name, `scratchpad`, `home`), its hostname and user name, `postgres`, the socket path in its URL form (`%2F`), `localhost`, `127.0.0.1` and time-zone offsets (`+00:00`, `+0000`), and for the password. Nothing matched but the word "user" in the store's own table names. The store's `settings` rows hold only a hot-column stamp and the first start's time; `sources` names bitmagnet and v0.5.1; `trackers` holds v0.5.1's built-in scrape list.
