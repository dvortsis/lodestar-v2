# truth.py <full sha>: check-run state for one commit on dvortsis/lodestar-v2.
# Prints: sha8 n <count> ci-ok <c> web-ok <c> e2e-ok <c> BAD [...] PEND [...]
import json, sys, urllib.request
sha = sys.argv[1]
runs, page = [], 1
while True:
    u = f"https://api.github.com/repos/dvortsis/lodestar-v2/commits/{sha}/check-runs?per_page=100&page={page}"
    req = urllib.request.Request(u, headers={"Accept": "application/vnd.github+json"})
    d = json.load(urllib.request.urlopen(req, timeout=60))
    runs += d.get("check_runs", [])
    if len(d.get("check_runs", [])) < 100: break
    page += 1
latest = {}
for r in runs:
    k = r["name"]
    if k not in latest or (r.get("started_at") or "") > (latest[k].get("started_at") or ""):
        latest[k] = r
def concl(n):
    r = latest.get(n)
    if not r: return None
    return r["conclusion"] if r["status"] == "completed" else None
bad = sorted(n for n, r in latest.items() if r["status"] == "completed" and r["conclusion"] in ("failure", "cancelled", "timed_out", "action_required", "startup_failure", "stale"))
pend = sorted(f"{n}:{r['status']}" for n, r in latest.items() if r["status"] != "completed")
print(f"{sha[:8]} n {len(latest)} ci-ok {concl('ci-ok')} web-ok {concl('web-ok')} e2e-ok {concl('e2e-ok')} BAD {bad} PEND {pend}")
