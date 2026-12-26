#!/usr/bin/env bash
# Starts the shipped lodestar.service on this computer's systemd, with a
# small program in Lodestar's place, and looks at where programs may run.
#
#   sudo packaging/systemd/starts.sh
#
# For a computer that can be thrown away: it refuses one where Lodestar is
# installed. test_unit.py pins the unit's lines; this shows that systemd
# takes them. .github/workflows/systemd-unit.yml runs it on the oldest and
# the newest Ubuntu that GitHub offers.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
unit=/etc/systemd/system/lodestar.service
program=/usr/local/bin/lodestar
data=/var/lib/private/lodestar

die() { echo "error: $*" >&2; exit 1; }

[ "$(id -u)" = 0 ] || die "run it as root"
for at in "$unit" "$program" "$data" /var/lib/lodestar; do
  [ ! -e "$at" ] || die "$at is here already: this is for a computer without Lodestar"
done
version=$(systemctl --version | awk 'NR == 1 { print $2 }')
echo "systemd $version"

# Tries a program in each folder: 0 when it ran, 126 when it wasn't let.
cat > "$program" <<'PROGRAM'
#!/bin/sh
cd /var/lib/lodestar || exit 1
rm -f report
for d in . companions bin /var/lib/lodestar-witness; do
  [ -d "$d" ] || { echo "$d none"; continue; }
  printf '#!/bin/sh\nexit 0\n' > "$d/probe" && chmod 700 "$d/probe" || exit 1
  "$d/probe" 2>/dev/null
  echo "$d $?"
  rm "$d/probe"
done > report.tmp
mv report.tmp report
PROGRAM
chmod 755 "$program"
install -m 0644 "$here/lodestar.service" "$unit"
systemctl daemon-reload

# starts WHEN COMPANIONS BIN [WITNESS]: a start that comes to its end, and
# what ran.
starts() {
  local out=126 state="" result="" i
  # Before 248 systemd warns about the two settings and ignores them.
  [ "$version" -ge 248 ] || out=0
  rm -f "$data/report"
  systemctl start lodestar || die "$1: systemd didn't start it"
  for ((i = 0; i < 100; i++)); do
    state=$(systemctl show -p ActiveState --value lodestar)
    [ "$state" = inactive ] && break
    [ "$state" = failed ] && break
    sleep 0.2
  done
  result=$(systemctl show -p Result --value lodestar)
  [ "$state $result" = "inactive success" ] ||
    die "$1: $state, $result ($(systemctl show -p ExecMainStatus --value lodestar))"
  diff <(printf '%s\n' ". $out" "companions $2" "bin $3" "/var/lib/lodestar-witness ${4:-$out}") \
    "$data/report" || die "$1: programs run in other places than they should (above)"
  echo "ok: $1"
}

starts "a new install" 0 0
starts "its second start" 0 0
rm -r "$data/companions" "$data/bin"
starts "a data folder without the two folders" 0 0
rm -r "$data/companions"
touch "$data/companions"
starts "a folder that couldn't be made" none 0
rm "$data/companions"

# Your own drop-in: the folder for the restart record isn't made.
rm -r "$data-witness" /var/lib/lodestar-witness
mkdir "$unit.d"
printf '[Service]\nStateDirectory=\nStateDirectory=lodestar\n' > "$unit.d/own.conf"
systemctl daemon-reload
starts "a drop-in that leaves a folder out" 0 0 none
