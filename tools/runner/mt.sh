#!/bin/bash
# mt.sh PR SHA: premerge and web sizes merged with main, at the same time
: "${S:?set S to your scratchpad}"; cd /home/user/lodestar-v2; git fetch -q origin main; git fetch -q origin refs/pull/$1/head
cat $S/w$1.log | tail -1
(bash $S/premerge.sh $1 $2 > $S/pm$1.log 2>&1) &
git worktree add -q --detach $S/mg$1 origin/main && cd $S/mg$1 && git -c user.name=runner -c user.email=runner@x merge -q --no-edit $2 >/dev/null && cd web && npm ci > $S/mgci$1.log 2>&1 && npm run size:ci > $S/mgsz$1.log 2>&1; echo "size exit $?"
wait; tail -1 $S/pm$1.log; cd /home/user/lodestar-v2; git worktree remove --force $S/mg$1; rm -f $S/mgci$1.log
gh api repos/dvortsis/lodestar-v2/pulls/$1 --jq '[.title,.head.sha,.mergeable_state]|@tsv'
