#!/bin/bash
# mainwatch.sh FULLSHA: waits until main's CI and Web runs at a commit have ended
for i in $(seq 1 110); do
 o=$(gh api "repos/dvortsis/lodestar-v2/actions/runs?head_sha=$1&per_page=30" --jq '.workflow_runs[]|select(.event=="push" and (.name=="CI" or .name=="Web"))|[.name,.status,(.conclusion//"-")]|@tsv')
 [ "$(echo "$o" | grep -c completed)" -ge 2 ] && { echo "main ${1:0:8}:"; echo "$o"; exit 0; }
 sleep 60
done; echo "main ${1:0:8}: not finished"; echo "$o"
