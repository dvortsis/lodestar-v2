# Pinned upstream keys

One public key per file, named by its full primary-key fingerprint: `<FINGERPRINT>.asc` (40 or 64 upper-case hex digits). `upstream.py` names the fingerprints each artifact may be signed by.

The pin tool imports a file only if it holds exactly that one primary key, into a throwaway `GNUPGHOME`, and refuses a signature by any other key. Pinned by fingerprint in `upstream.py`, and committed here:
- **`D8F3DA77AAC6741053599C136E4A2D025B7CC9A2`**, qBittorrent's release key (sledgehammer999). It signs the Windows installers on SourceForge and the release tags on GitHub.
  - The fingerprint is confirmed by two GitHub sources: the release tag's signature issuer and sledgehammer999's published keys. Both rely on GitHub. Neither relies on SourceForge, which is the threat this check covers.
  - Two sources outside GitHub agree (2026-12-23, #1693's reviewer): `keyserver.ubuntu.com` serves the same key, with no expiry date and no revocation, and Debian's packaging of qBittorrent 5.3.1-1 in Ubuntu's archive names the same fingerprint.
  - The file comes from qBittorrent's own repository (`docs/decisions/2026-12-23-X-cmp-pins-key.md`). A pin run uses it and looks nothing up, so **it wouldn't notice a later revocation**: a pin PR's reviewer looks for one on a key server.

Adding a key is a reviewed change. The PR says where the fingerprint came from, with at least two independent sources (the project's own site and its release announcements, for example), never only the key server that served the key.

Never commit a private key. The tests make their own keys in a temporary home.
