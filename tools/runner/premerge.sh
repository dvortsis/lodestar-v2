#!/bin/bash
# premerge.sh N FULLSHA : read-only pre-merge checks on the merge tree. It never merges.
set -u
N=$1; H=$2
: "${S:?set S to your scratchpad}"
R=repos/dvortsis/lodestar-v2
cd /home/user/lodestar-v2 && git fetch -q origin main runner-state "refs/pull/$N/head" || exit 1
[ "$(git show origin/runner-state:state.json | python3 -c 'import json,sys;print(json.load(sys.stdin)["runner_session"])')" = "$(cat ~/.lodestar-runner)" ] || { echo "not the runner"; exit 1; }
git cat-file -e origin/runner-state:HANDOVER.md 2>/dev/null && { echo HANDOVER; exit 1; }
[ "$(gh api "$R/pulls/$N" --jq .head.sha)" = "$H" ] || { echo "head moved"; exit 1; }
bad=$(for p in 1 2; do gh api "$R/commits/$H/check-runs?per_page=100&page=$p" --jq '.check_runs[]|select(.status!="completed" or (.conclusion|IN("success","skipped","neutral")|not))|"\(.name)=\(.conclusion//.status)"'; done)
[ -z "$bad" ] || { echo "not green: $bad"; exit 1; }
for c in ci-ok web-ok e2e-ok runner-guard; do
  gh api "$R/commits/$H/check-runs?per_page=100&check_name=$c" --jq '.check_runs[].conclusion' | grep -qx success || { echo "missing $c"; exit 1; }
done
M=$(git rev-parse origin/main)
W=$S/merge-$N
git worktree add -q --detach "$W" "$M" || exit 1
ok=1
(cd "$W" && git -c user.name=runner -c user.email=runner@x merge -q --no-edit "$H") || { echo conflict; ok=0; }
if [ $ok = 1 ]; then
  git show "$M:.github/scripts/unsafe_policy.py" > "$S/unsafe_main.py"
  python3 -I "$S/unsafe_main.py" --static-only "$W" || ok=0
  dup=$(grep -oE '^ *- \{id: [^,]+' "$W/runner/slices.yaml" | sort | uniq -d)
  [ -z "$dup" ] || { echo "duplicate ids: $dup"; ok=0; }
  if ! git diff --quiet "$M...$H" -- .github runner; then
    (cd "$W" && python3 -I .github/scripts/runner_guard.py >/dev/null) || { echo "runner_guard failed"; ok=0; }
  fi
fi
git worktree remove --force "$W"
[ $ok = 1 ] || exit 1
[ "$(gh api "$R/git/ref/heads/main" --jq .object.sha)" = "$M" ] || { echo "main moved, run again"; exit 1; }
echo "premerge ok: #$N at ${H:0:8} on main ${M:0:8}"
