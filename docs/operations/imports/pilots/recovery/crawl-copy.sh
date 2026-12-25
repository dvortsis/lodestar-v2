#!/usr/bin/env bash
# The crawl's own copy of the prepared store (README step 3). Run as root:
#
#   crawl-copy.sh STACK REPORT IMAGE_ID
#
# The preparation takes most of a day, and a start changes the store. So the
# prepared copy is never started: this copies it to STACK/data, in place of any
# earlier one, and checks that both are what prepare.sh sealed. It also gives
# the crawl a new witness folder. It takes minutes, so a start that fails costs
# those and not the day.
#
# Output is fixed names only.
set -uo pipefail
umask 077
STACK=${1:?stack} REPORT=${2:?report} IMAGE_ID=${3:?image id}
[[ $IMAGE_ID =~ ^sha256:[0-9a-f]{64}$ && $STACK == /*/* ]] || { echo "fail args_valid"; exit 2; }
HERE=$(cd "$(dirname "$0")" && pwd)
exec 2>>"$REPORT/crawl-copy-errors.log"  # raw: it stays on this machine

die() { echo "fail $1"; exit 1; }
sealed() { [[ -s $REPORT/seal.json ]] && python3 -I "$HERE/recovery.py" seal "$1" "$IMAGE_ID" | cmp -s - "$REPORT/seal.json"; }

for name in lodestar recovery-prepare; do
  said=$(timeout 30 docker inspect --type container -f '{{.State.Running}}' "$name" 2>&1) && [[ $said != false ]] && die nothing_runs
  [[ $said == false || ${said,,} == *"no such container"* ]] || die docker_answers
done
sealed "$STACK/prepared" || die prepared_sealed
rm -rf -- "${STACK:?}/data" "${STACK:?}/witness" || die old_copy_removed
cp -a --reflink=auto -- "$STACK/prepared" "$STACK/data" || die copied
sealed "$STACK/data" || die copy_sealed
echo "ok crawl_copy"
