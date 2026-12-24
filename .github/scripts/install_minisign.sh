#!/usr/bin/env bash
# Downloads the pinned upstream minisign release (Linux x86_64), checks it
# against its SHA-256 and prints the folder that holds it, for PATH. Not the
# Ubuntu package: it lives only in the security pocket, which a DNS outage
# took down for hours on 2026-11-11 (#694). The download is tried again after
# any error; a file that doesn't match fails.
#
#   minisign_dir=$(bash .github/scripts/install_minisign.sh)
#   PATH=$minisign_dir:$PATH
set -euo pipefail
url=https://github.com/jedisct1/minisign/releases/download/0.12/minisign-0.12-linux.tar.gz
sha256=9a599b48ba6eb7b1e80f12f36b94ceca7c00b7a5173c95c3efc88d9822957e73
dir=$(mktemp -d "${RUNNER_TEMP:?}/minisign.XXXXXX")
curl -fsSL --retry 5 --retry-all-errors --connect-timeout 30 --max-time 300 -o "$dir/minisign.tar.gz" "$url"
echo "$sha256  $dir/minisign.tar.gz" | sha256sum -c - >&2
tar -xzf "$dir/minisign.tar.gz" -C "$dir" --warning=no-unknown-keyword minisign-linux/x86_64/minisign
echo "$dir/minisign-linux/x86_64"
