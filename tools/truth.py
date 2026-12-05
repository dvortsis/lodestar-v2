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
# Workflow runs that never made a check run (startup_failure creates none),
# by workflow name, newest attempt each.
wr, page = [], 1
while True:
    u = f"https://api.github.com/repos/dvortsis/lodestar-v2/actions/runs?head_sha={sha}&per_page=100&page={page}"
    req = urllib.request.Request(u, headers={"Accept": "application/vnd.github+json"})
    d = json.load(urllib.request.urlopen(req, timeout=60))
    wr += d.get("workflow_runs", [])
    if len(d.get("workflow_runs", [])) < 100: break
    page += 1
newest = {}
for r in wr:
    k = (r["name"], r["event"])
    if k not in newest or r["created_at"] > newest[k]["created_at"]:
        newest[k] = r
runbad = sorted(f"{n}/{e}:{r['conclusion']}" for (n, e), r in newest.items() if r["status"] == "completed" and r["conclusion"] in ("failure", "startup_failure", "timed_out", "action_required"))
print(f"RUNBAD {runbad}")
# Known RUNBAD entries (runner records r44, blocker register B-1/B-2): GitHub's default block of
# pull_request_target in public repos stops these two at startup until the owner allows the trigger
# (owner_queue 64). Any other entry blocks a merge. Remove both lines once a PR's runs start.
KNOWN_RUNBAD = {"operator-tripwire/pull_request_target:startup_failure", "unsafe-policy-guard/pull_request_target:startup_failure"}
unexpected = [x for x in runbad if x not in KNOWN_RUNBAD]
print(f"RUNBAD_UNEXPECTED {unexpected}" + ("" if not unexpected else "  <- blocks merge"))
