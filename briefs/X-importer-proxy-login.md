# X-importer-proxy-login: the Bitmagnet importer signs in to a SOCKS5 proxy with the source's saved login

Runner brief, 2026-12-18. Opus, core, security-sensitive (credentials). Slot 4.

## What
`docs/decisions/2026-12-17-X-sec-S3-20.md` routes a Bitmagnet import through the importer's saved egress (`sources.egress.bitmagnet`), and a proxy that asks for a user name and password refuses with `route_unavailable (proxy_needs_login)`. Sources already keep a sealed SOCKS5 login per source (`crates/sources/src/consent.rs`: `SourceCredentials::socks5_now`, the `SOCKS5_USERNAME` / `SOCKS5_PASSWORD` credentials) and `lodestar_integrations::net` already speaks RFC 1929 (`SocksAuth`).

Make the importer use the Bitmagnet source's saved login, the way other sources' egress does:
- A saved pair is sent when the proxy offers user/password. Half a pair refuses, as `socks5_now` does. No pair, and a proxy that wants one, keeps `proxy_needs_login`.
- The credential is read through the existing sealed-credential path (no new storage, no plaintext copy, no new key file). `Zeroizing` for the request bytes, as `net.rs` does. `Debug` never prints it.
- Both callers: the server's import job and the CLI verbs (`lodestar import`, `lodestar import-bitmagnet`). The CLI opens the store exclusively; say in step 0 how it reaches the key file and whether that's the same rule the server uses (data folder only; no new path).
- A credential that won't open (key file lost or replaced) refuses with a fixed reason and nothing sent.

## Public text
This is a feature. Name it as one ("The Bitmagnet importer signs in to a SOCKS5 proxy with the login saved for the Bitmagnet source"). Don't cite any security finding id in the slice, commits, PR, decisions file, tests or comments, and don't describe it as fixing anything. Update the S3-20 decisions file's "No credentials" line only through your own decisions file (don't edit the S3-20 file); the user guide line about the Bitmagnet route, if one exists, gets one sentence (follow `.claude/skills/user-docs/SKILL.md`).

## Slice
- **Branch:** `slice/X-importer-proxy-login`. **PR title:** `X-importer-proxy-login: <title>`.
- **Owns:** `crates/lodestar/src/cli/import/**`, the importer route code in `crates/sources-importers/**`, the read-only use of `crates/sources/src/consent.rs` (ask before changing it), tests, `docs/decisions/*-X-importer-proxy-login.md`, one user-guide sentence if needed. Ask before editing anything else.
- **Overlaps:** slot 1 (X-import-verify-refetch) is in `crates/pipeline`, `crates/store`, `crates/cluster`; it doesn't touch `cli/import`. Tell the runner if you find otherwise.
- **Never** add a dev-dependency on a `testing` feature to `crates/lodestar/Cargo.toml`.
- **Step 0:** send the plan, how each caller gets the credential, the key-file question above, new strings, file list, tests, and a size estimate. No code before the ruling.
- **Tests:** a SOCKS5 fake that requires a login accepts the saved pair (server path and CLI path); half a pair refuses with nothing sent; a pair that won't open refuses; a proxy without auth gets no login offered (method 0 only when no pair is saved, both methods when one is); the credential never appears in `Debug`, logs or the error text (log_canary-style check). No fixed sleeps.
- **Bar:** `runner/standards.md`. fmt, clippy `-D warnings`, tests per crate touched; `/security-review` on the diff, then a fresh self-review.
- **Process:** `.claude/skills/steward/SKILL.md`. `ready-local <sha>` (diff stat, test names, decisions text, PR body) before the first push, then `ready <PR> <full sha>`. The runner merges.
