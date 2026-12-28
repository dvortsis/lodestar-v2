# watchpr.sh "PR SHA" ... (watchlong.sh, and says when GitHub sees a conflict, as no CI starts then): ends as soon as one of them has every check finished (ci-ok included), or after 55 minutes.
L=("$@")
for i in $(seq 1 225); do
  for a in "${L[@]}"; do
    set -- $a
    r=$(gh api "repos/dvortsis/lodestar-v2/commits/$2/check-runs?per_page=100" --jq '"\([.check_runs[]|select(.status!="completed")]|length) \([.check_runs[]|select(.name=="ci-ok" and .status=="completed")]|length) \([.check_runs[]|select(.conclusion=="failure" or .conclusion=="cancelled")|.name]|join(","))"')
    [ "$(gh api repos/dvortsis/lodestar-v2/pulls/$1 --jq .mergeable)" = false ] && { echo "PR $1 CONFLICT with main, says GitHub: no CI starts"; done=1; }
    case "$r" in "0 1"*) echo "PR $1 finished; failed or cancelled: [${r#0 1 }]"; done=1 ;; *" ") ;; *) f=$(gh api "repos/dvortsis/lodestar-v2/commits/$2/check-runs?per_page=100" --jq '[.check_runs[]|select(.conclusion=="failure" and (.name|test("-ok$")|not))|.name]|join(",")'); h=$(gh api repos/dvortsis/lodestar-v2/pulls/$1 --jq .head.sha); [ -n "$h" ] && [ "$h" != "$2" ] && { echo "PR $1 has a new head: $h"; done=1; }; [ -n "$f" ] && { echo "PR $1 EARLY failure, others still running: [$f]"; done=1; } ;; esac
  done
  [ -n "$done" ] && exit 0
  sleep 30
done
echo "timed out"
