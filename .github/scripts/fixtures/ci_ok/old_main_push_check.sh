echo "$RESULTS"
if echo "$RESULTS" | grep -q '"failure"'; then
  echo "A required job failed."; exit 1
fi
cancelled=$(jq -r 'to_entries[] | select(.value.result == "cancelled") | .key' <<<"$NEEDS")
[ -n "$cancelled" ] || exit 0
for job in $cancelled; do
  case " $HEAVY " in
    *" $job "*) ;;
    *) echo "$job was cancelled: only a heavy job a newer merge replaced may be."; exit 1 ;;
  esac
done
# Cancelled jobs that had a runner (timed out, or stopped by hand after
# they started), then those that never had one (replaced while pending).
read -r started replaced < <(gh api "repos/$REPO/actions/runs/$RUN_ID/jobs?per_page=100" \
  --jq '[.jobs[] | select(.conclusion == "cancelled")]
        | [(map(select((.runner_name // "") != "")) | length),
           (map(select((.runner_name // "") == "")) | length)] | map(tostring) | join(" ")')
echo "cancelled jobs: ${started:-?} started, ${replaced:-?} replaced while pending"
if [ "$started" != 0 ]; then
  echo "A cancelled job had started (timed out or stopped by hand)."; exit 1
fi
if ! [ "$replaced" -gt 0 ] 2>/dev/null; then
  echo "No replaced job found for the cancelled need."; exit 1
fi
newest=$(gh api "repos/$REPO/actions/workflows/ci.yml/runs?branch=main&event=push&per_page=1" \
  --jq '.workflow_runs[0].run_number')
echo "this run: $RUN_NUMBER; newest main push run: ${newest:-none}"
if ! [ "$newest" -ge 0 ] 2>/dev/null; then
  echo "The newest main run couldn't be read."; exit 1
fi
if ! [ "$newest" -gt "$RUN_NUMBER" ]; then
  # A heavy job joins its group when `changes` ends, not in run order, so
  # an older run's job can replace a newer one's (X-ci-main-concurrency).
  echo "ci-ok: a heavy job was replaced by an older main run's job; re-run failed jobs"; exit 1
fi
echo "Superseded by main run $newest: its replaced heavy jobs pass."
