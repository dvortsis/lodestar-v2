#!/bin/bash
# counts jobs of runs since 12-24 12:00Z
R=repos/dvortsis/lodestar-v2/actions
ids=$(for s in in_progress queued; do gh api "$R/runs?status=$s&per_page=100" --jq '.workflow_runs[]|select(.created_at>"2026-12-24T12")|.id'; done | sort -u)
t=$(mktemp -d)
for r in $ids; do (for p in 1 2; do gh api "$R/runs/$r/jobs?per_page=100&page=$p" --jq '.jobs[]|select(.status!="completed")|[.status,(.labels|join(",")),(.started_at//"-"),.name]|@tsv'; done > $t/$r) & done; wait
echo "$(date -u +%T) running $(cat $t/* | grep -c '^in_progress') waiting $(cat $t/* | grep -c '^queued')"
cat $t/* | cut -f1,2 | sort | uniq -c
echo "started last:"; cat $t/* | grep '^in_progress' | cut -f3 | sort | tail -5 | tr '\n' ' '; echo
rm -r $t
