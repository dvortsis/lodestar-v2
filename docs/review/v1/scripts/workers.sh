#!/bin/bash
# Plan row 13: a real server with "Allow workers" on and two real workers, on made-up names, the
# crawler off on all three. Everything, the browser included, runs in a network namespace whose only
# interface is loopback, so nothing can reach the internet. Needs root (unshare) and python3.
#
# LODESTAR=<binary> DATA=<new empty folder> OUT=… PW_CHROMIUM_PATH=… ./workers.sh
set -euo pipefail
if [ "${1:-}" != inside ]; then
	[ -z "$(ls -A "$DATA" 2>/dev/null)" ] || { echo "DATA must be a new or empty folder"; exit 1; }
	mkdir -p "$DATA" && chmod 755 "$DATA"
	exec unshare --net --pid --fork --mount-proc "$0" inside
fi
# Brings loopback up; `ip` isn't everywhere.
python3 - <<'PY'
import fcntl, socket, struct
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
fcntl.ioctl(s, 0x8914, struct.pack('16sH14s', b'lo', 0x1 | 0x40, b''))  # SIOCSIFFLAGS: UP | RUNNING
PY
export LODESTAR_DHT_ENABLED=false LODESTAR_SCRAPE_ENABLED=false
# The proxy of the machine is no use in here, and the browser must not try it.
unset HTTP_PROXY HTTPS_PROXY ALL_PROXY http_proxy https_proxy all_proxy
mkdir -p "$DATA"/{main,w1,w2}
printf '[cluster]\nenabled = true\nlisten = "127.0.0.1:8091"\n' >"$DATA/main/config.toml"
LODESTAR_DATA_DIR="$DATA/main" LODESTAR_HTTP_BIND=127.0.0.1:8090 "$LODESTAR" serve >"$DATA/main.log" 2>&1 &
cd "$(dirname "$0")"
BASE=http://127.0.0.1:8090 node workers.mjs
