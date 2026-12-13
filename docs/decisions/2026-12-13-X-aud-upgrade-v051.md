# X-aud-upgrade-v051 decisions (#1447)

From the 2026-12-12 audit (F-011, runner records r50): R-sec-cut must upgrade a real v0.5.1 data folder safely, so one test now starts this build on a data folder the released v0.5.1 binary wrote. Decided by the runner, 2026-12-13.

## The fixture is written by the released binary, offline
- **The binary:** `lodestar-0.5.1-x86_64-linux-musl.tar.gz` from the `v0.5.1` release, sha256 `f0271d1e3c5beaae52a5204b55ab3f5121f60da42f651fde91ae8b9d688284ba`, matching the release's `SHA256SUMS`.
  - That file's `SHA256SUMS.minisig` verifies against `packaging/keys/lodestar-release.pub` (key `02910813433E81E0`).
  - minisign isn't installed here, so it was checked with a short Ed25519 check of minisign's format.
- **No network:** the whole run is in a new network namespace (`unshare -n`), with loopback only. v0.5.1's own log shows its HTTP clients couldn't be built.
- **The data:** six synthetic torrents (made-up names and hashes) through v0.5.1's offline import, `import-bitmagnet`, from a throwaway local PostgreSQL on a Unix socket. Then one `serve` that did the first-run setup (a fixed password, Legal Notice 3) and built its index, and a clean stop.
- **Committed** in `crates/lodestar/tests/fixtures/v051/`: `data/` (29,676 bytes, the store gzipped), `SHA256SUMS` for every file in it (sha256 `1ff19a04261811de273e24e46026f76a2bb1b666c576893273575b3210377cab`, which pins the whole fixture; the gunzipped store is `23d851030b028dd0a6e0124862014ceddfd3800ac38228ca96748feb2723aa57`), the script that made it (`make-fixture.sh`), a README with the same provenance, and `.gitattributes` (`* -text`).
- **Fixture hygiene:** every file and the gunzipped store were searched for the sandbox's paths, hostname, user name, PostgreSQL URL and socket path, `localhost`, `127.0.0.1` and time-zone offsets before committing. Nothing matched; the README lists the search.
  - `logs/` is left out (it names the work folder), as are the empty WAL, the shared-memory file and the empty lock files.
  - `seal.key` and `auth.json` are throwaway fixture data.

## The test drives the first start a user makes
- **`a_v051_data_folder_upgrades_and_its_torrents_are_found`:**
  - copies the fixture, checking `SHA256SUMS` against its sha256 in the test and each file against `SHA256SUMS`, and runs this build's `lodestar serve` on it, with the DHT and scrape off and loopback on any port;
  - signs in with the password v0.5.1's setup set. The newer Legal Notice (v0.5.1 accepted 3) is asked for first, as for any user after a notice change, and accepted;
  - searches: `fixture` finds all six torrents, `quokka` both quokka ones, `pangolin ext:flac` only the FLAC one, and `size:>1.5GB` and `quokka size:<1.5GB` split torrents on either side of the bound;
  - stops it with SIGTERM and checks the clean stop (on Windows, where a console run has no stop signal a test can send, it's ended instead);
  - checks the store is at this build's schema, and the snapshot taken before the first migration holds v0.5.1's schema 12. The rebuilt index's folder (`IndexVersion::CURRENT`) is there, and v0.5.1's `v5-t1` is gone;
  - starts again on the rebuilt index as it is on disk: the account signs in with the notice already accepted, the same queries find the same torrents, and nothing is rebuilt.
  - A start whose swap logged but left readers on v0.5.1's index fails this test (a local mutation of the swap, checked for #1447).

  One start does the migration from 12 to the latest schema and the index rebuild (v0.5.1's index serves until the rebuilt one swaps in).
- **`a_damaged_v051_store_is_refused_and_left_as_it_was`:**
  - **The behaviour asserted is what `main` does, checked first:** a store that can't be read stops the start with exit status 1 ("failed", as `lodestar --help` documents) and `app.command_failed`. The start never serves or panics, the store's bytes are unchanged, and no snapshot is taken.
  - It covers four kinds of damage, each with SQLite's own words in the log: the `settings` and `torrent_files` root pages overwritten (read from `sqlite_schema`) and a truncated file ("malformed"), and the header overwritten ("not a database").
  - **The refusal comes from SQLite reading those pages at start, not from an integrity check,** so damage deeper in the store isn't covered here. The runner tracks that as a follow-up.
- **Every wait is a condition with a 90 s deadline.** The test runs on every OS; paths are joined by component, and the fixture's bytes don't change on a Windows checkout.
- **The per-migration tests are unchanged.**
