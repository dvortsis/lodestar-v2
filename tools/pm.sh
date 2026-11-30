# pm.sh <PR> (run from the repo checkout, or set REPO): pre-merge check. Fetches the PR head and main, reports merge-tree cleanliness,
# how far main is ahead of the merge base, and files changed on both sides.
set -u
PR=$1; cd "${REPO:-$PWD}" || exit 2
timeout 150 git fetch -q -f origin pull/$PR/head:refs/pr/$PR || exit 2
timeout 150 git fetch -q origin main || exit 2
H=$(git rev-parse refs/pr/$PR); M=$(git rev-parse origin/main)
API=$(curl -s "https://api.github.com/repos/dvortsis/lodestar-v2/pulls/$PR" | python3 -I -c "import json,sys;d=json.load(sys.stdin);print(d['head']['sha'],d['state'],d.get('mergeable_state'))")
git merge-tree --write-tree "$M" "$H" >/dev/null 2>&1; MT=$?
B=$(git merge-base "$M" "$H"); BEHIND=$(git rev-list --count "$B..$M")
OV=$(comm -12 <(git diff --name-only "$B" "$M" | sort) <(git diff --name-only "$B" "$H" | sort) | tr '\n' ' ')
echo "PR $PR sha=$H api=[$API] mergetree=$MT main=${M:0:9} behind=$BEHIND overlap=[${OV% }]"
