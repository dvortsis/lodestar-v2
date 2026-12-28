#!/bin/bash
# post.sh "note" [branch]: checks after a merge
: "${S:?set S to your scratchpad}"; cd /home/user/lodestar-v2
git fetch -q origin main && git checkout -q --detach origin/main; git log --oneline -1
(cd tools/status-connector && npm test 2>&1 | tail -2); echo "doubled:"; git show HEAD:runner/slices.yaml | grep -oE '^  - \{id: [^,]+' | sort | uniq -d
[ -n "$2" ] && echo "$2" >> $S/del.txt
echo "- $(date -u +%FT%H:%MZ): $1" >> $S/runner-pending-notes.md
gh api "repos/dvortsis/lodestar-v2/pulls?state=open&per_page=50" --jq '.[]|[.number,.head.sha]|@tsv' | while read n h; do case $n in 632|920|821|1231) continue;; esac; git fetch -q origin refs/pull/$n/head; echo "$n ${h:0:8} $(git merge-tree --write-tree --name-only origin/main FETCH_HEAD | sed -n '2,/^$/p' | tr '\n' ' ') | $(cat $S/w$n.log 2>/dev/null | tail -1)"; done
