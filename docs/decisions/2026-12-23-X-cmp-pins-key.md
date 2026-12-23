# X-cmp-pins-key decisions

Commits the public key that signs qBittorrent's Windows installer, so that the pin tool can check it. It carries out what `2026-11-12-X-cmp13-installer-pins.md` planned: once the key is in `tools/companion-pins/keys/`, nothing is fetched. What Lodestar trusts doesn't change: `upstream.py` already pins this full fingerprint, and the tool refuses a key file that doesn't match it. The runner approved it on 2026-12-23.

## Why now
- **The first qBittorrent run for 1.0 was refused** (run 51414700176, from `main` by `workflow_dispatch` at `e422e083ce8b178b4c7ec624892d13ef412ec5ca`, 2026-12-23): `unknown_key: github.com doesn't serve the pinned key D8F3DA77AAC6741053599C136E4A2D025B7CC9A2`. Nothing was written.
- **What the two sources answered:**
  - `github.com/sledgehammer999.gpg` returned a block with no key in it, and the note "The keys with the following IDs couldn't be exported and need to be reuploaded 6E4A2D025B7CC9A2" (read on 2026-12-23).
  - `keyserver.ubuntu.com`: the log doesn't name it. The tool asks it first and stops at the first source without the key, so it served the pinned one.

## The key
- **File:** `tools/companion-pins/keys/D8F3DA77AAC6741053599C136E4A2D025B7CC9A2.asc`, SHA-256 `5d84e10657cf3d8b72a76ff16f2e5f23cdcec4b9b4fa11e3ff77399c88678a1a`.
- **Source:** `5B7CC9A2.asc` in `qbittorrent/qBittorrent` at tag `release-5.3.1`, commit `f3cfbccd42dc07e7aa174b525f6d6dfd2d0595a0`, blob `344f51ccfcfe697888c739f93f3b798508c5da11`. The project's `README.md` there names this fingerprint as "the key currently used".
- **Fingerprint computed from the committed file:** `D8F3DA77AAC6741053599C136E4A2D025B7CC9A2`.
- **It verifies the annotated tags `release-5.2.0`, `release-5.3.0` and `release-5.3.1`** ("Good signature", by that primary key).
- **Expiry and revocation:** neither the key nor its subkey has an expiry date, and nothing in the file revokes either. One old user ID is revoked, by the owner in 2016. A later revocation that only a key server has wouldn't show here: this session couldn't look at one.
- **What's in the file:** a minimal export with gpg 2.4.4. It holds the RSA-4096 primary key (2016-04-12), its three user IDs (two valid, one revoked), one subkey, and the owner's own signatures on them. No one else's signatures, and no private key.
- **The limit:** everything checked here comes through GitHub (the source, its README and the tags), so it's one channel of evidence. A reviewer who can reach a source outside GitHub should compare the fingerprint there.

## To repeat it
```sh
git clone --depth 1 --branch release-5.3.1 https://github.com/qbittorrent/qBittorrent qbt && cd qbt
git fetch --depth 1 origin tag release-5.2.0 && git fetch --depth 1 origin tag release-5.3.0
export GNUPGHOME="$(mktemp -d)"
gpg --import <lodestar>/tools/companion-pins/keys/D8F3DA77AAC6741053599C136E4A2D025B7CC9A2.asc
gpg --with-colons --list-keys
git verify-tag release-5.2.0; git verify-tag release-5.3.0; git verify-tag release-5.3.1

# The committed file, made again from the project's own copy (gpg 2.4.4):
export GNUPGHOME="$(mktemp -d)"
gpg --import 5B7CC9A2.asc
gpg --armor --export-options export-minimal --export D8F3DA77AAC6741053599C136E4A2D025B7CC9A2 | sha256sum
```

## Tests
- `tools/companion-pins/test_pin.py`, `CommittedKeys`: every key file holds exactly the one primary key it's named for, `upstream.py` pins that fingerprint, and it holds no private key.
- The READMEs in `tools/companion-pins` still say that this file isn't committed yet. X-cmp-pins updates them with the pins.
