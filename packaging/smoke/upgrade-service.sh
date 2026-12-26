#!/usr/bin/env bash
# The update that someone with the Linux service makes, and their way back, step by step as the user
# guide gives them (docs/user/04 §4.5, docs/user/03 §3.5 and "Go back"): the newest released version
# as a service, a copy of its data folder, this tarball over it, the copy put back under the released
# version, and forward again. All of it twice: the second way back must end with the second copy.
#
#   packaging/smoke/upgrade-service.sh TARBALL [TAG]
#
# With the tag of a release, the newest version older than it (released.py). Every released version's
# image makes the update too (upgrade.sh); this is about what only the service has: the unit, its own
# account, and the data folder that systemd owns.
#
# Needs systemd, root or sudo, and a machine without Lodestar. Nothing crawls or scrapes
# (config.toml). Every wait is a condition with a deadline (flow.py).
set -euo pipefail
new=$(realpath "${1:?usage: upgrade-service.sh TARBALL [TAG]}")
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
data=/var/lib/private/lodestar
aside=$data-updated  # where the way back puts the updated folder
bin=/usr/local/bin/lodestar
unit=/etc/systemd/system/lodestar.service
die() { echo "::error::$*" >&2; exit 1; }
as_root() { if [ "$(id -u)" = 0 ]; then "$@"; else sudo -n "$@"; fi; }
here() { as_root test -e "$1" || as_root test -L "$1"; }

[ -d /run/systemd/system ] || die "systemd doesn't run this machine"
for f in "$bin" "$unit" "$data" "$aside-1" "$aside-2" /var/lib/lodestar /var/lib/private/lodestar-witness /var/lib/lodestar-witness; do
  ! here "$f" || die "$f is here already: this test needs a machine without Lodestar"
done
rows=$(python3 -I "$root/packaging/smoke/released.py" ${2:+"$2"})
read -r version library _ _ sum _ <<<"$(tail -n 1 <<<"$rows")"   # oldest first
[ -n "$sum" ] || die "released.json has no tarball for v$version"

work=$(mktemp -d)
cleanup() {
  code=$?
  if [ "$code" != 0 ]; then
    systemctl status lodestar --no-pager 2>&1 | head -n 15 || true
    as_root journalctl -u lodestar --no-pager -n 60 | sed -E 's/(setup token )[0-9A-Fa-f-]+/\1XXXX/' || true
  fi
  # As the guide removes it, with its data.
  as_root systemctl disable --now lodestar >/dev/null 2>&1 || true
  as_root rm -f "$unit" "$bin"
  as_root systemctl daemon-reload || true
  # None of these was here when it began. The first two are links, unless a unit went wrong.
  as_root rm -rf /var/lib/lodestar /var/lib/lodestar-witness "$data" "$aside-1" "$aside-2" /var/lib/private/lodestar-witness "$work"
  exit "$code"
}
trap cleanup EXIT

name=lodestar-$version-x86_64-linux-musl
old=$work/$name.tar.gz
# Its checksum pins it, so another try is safe.
for try in 1 2 3 4; do
  if curl --fail --silent --show-error --location --max-time 300 --output "$old" \
    "https://github.com/dvortsis/lodestar-v2/releases/download/v$version/$name.tar.gz" &&
    echo "$sum  $old" | sha256sum --check --quiet; then break; fi
  [ "$try" -lt 4 ] || die "v$version's tarball couldn't be downloaded"
  sleep $((try * 10))
done

install_from() { # TARBALL: the guide's §4.5, steps 2 and 3
  local at
  at=$(mktemp -d -p "$work")
  tar -xzf "$1" -C "$at"
  cd "$at"/lodestar-*/
  as_root install -m 0755 lodestar /usr/local/bin/lodestar
  as_root install -m 0644 lodestar.service /etc/systemd/system/lodestar.service
  as_root systemctl daemon-reload
  as_root systemctl enable --now lodestar 2>&1
  program=$(sha256sum <lodestar)
  packaged=$PWD/lodestar.service
  cd "$root"
}
serves() { # WHAT FLOW-ARGS...: the program just installed runs, and serves the library
  local what=$1 pid
  shift
  python3 -I "$root/packaging/smoke/flow.py" library --library "$library" --url http://127.0.0.1:8090 "$@"
  pid=$(systemctl show -p MainPID --value lodestar)
  [ "$(as_root cat "/proc/$pid/exe" | sha256sum)" = "$program" ] || die "$what isn't the program that runs"
  cmp -s "$packaged" "$unit" && [ "$(systemctl show -p FragmentPath --value lodestar)" = "$unit" ] &&
    [ "$(systemctl show -p NeedDaemonReload --value lodestar)" = no ] || die "$what's own unit isn't the one in use"
  [ "$(systemctl show -p NRestarts --value lodestar)" = 0 ] || die "$what had to be started again"
  [ "$(ps -o uid= -p "$pid" | tr -d ' ')" != 0 ] || die "$what runs as root"
  [ "$(as_root stat -c %a "$data")" = 700 ] || die "others can open $what's data folder"
}
stop() {
  as_root systemctl stop lodestar
  [ "$(systemctl show -p Result --value lodestar) $(systemctl show -p ExecMainStatus --value lodestar)" = "success 0" ] ||
    die "the service didn't stop cleanly"
}

echo "--- v$version as a service, on its library"
as_root install -d -m 0700 /var/lib/private "$data"
as_root cp -r "$root/crates/lodestar/tests/fixtures/$library/data/." "$data/"
(cd "$root" && as_root sh -c "cd '$data' && sha256sum --check --quiet '$root/crates/lodestar/tests/fixtures/$library/SHA256SUMS'")
if here "$data/seal.key.fixture"; then as_root mv "$data/seal.key.fixture" "$data/seal.key"; fi
as_root gunzip "$data/lodestar.db.gz"
printf '[dht]\nenabled = false\n\n[scrape]\nenabled = false\n' | as_root tee "$data/config.toml" >/dev/null
install_from "$old"
serves "v$version" --set 5

setting=5
for round in 1 2; do
  echo "--- round $round: a copy of the data folder, then this release over v$version"
  stop
  backup=$work/copy-$round
  as_root cp -a /var/lib/private/lodestar "$backup"
  install_from "$new"
  as_root systemctl restart lodestar
  serves "this release" --expect "$setting" --set $((setting + 1))
  echo "--- the way back: that copy under v$version"
  stop
  as_root mv /var/lib/private/lodestar "$aside-$round"
  as_root cp -a "$backup" /var/lib/private/lodestar
  install_from "$old"
  # Another setting for the next round, so its copy can't be taken for this one.
  serves "v$version after going back" --expect "$setting" --set $((setting + 2))
  setting=$((setting + 2))
done
stop
echo "the Linux service's update from v$version ok"
