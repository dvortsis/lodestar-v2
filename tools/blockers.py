#!/usr/bin/env python3
"""Blocker sweep: finds what is slowing or stopping development, for the
blocker review (runner-state reviews/blockers.md).

Usage: python3 -I tools/blockers.py [hours=8] [state.json path] [register path]

The API lists at most 1000 runs; at today's volume that is about 8-12 h, so the
default window is 8 h. A capped list is reported, and any failed API call prints
ERROR and exits 2, so an outage never reads as all clear.

Read-only. Uses public GitHub API data (through curl, so the session proxy
applies), runner-state's state.json and the blocker register. Prints PR
numbers, workflow names and slice ids only: no run, job or comment ids.

Each signal line is: <level> <kind> <key> | <evidence>. Level P1 stops work or
risks main; P2 slows it; P3 is worth a look. A signal whose key is in the
register with status `known`, `fixing` or `parked` is printed as KNOWN, so a review only
spends time on new ones and on known ones whose fix is overdue.
"""
import json, re, subprocess, sys
from collections import defaultdict
from datetime import datetime, timezone, timedelta

REPO = "dvortsis/lodestar-v2"
API = "https://api.github.com/repos/" + REPO
H = float(sys.argv[1]) if len(sys.argv) > 1 else 8.0
STATE = sys.argv[2] if len(sys.argv) > 2 else "state.json"
REGISTER = sys.argv[3] if len(sys.argv) > 3 else "reviews/blockers-register.md"
NOW = datetime.now(timezone.utc)
SINCE = NOW - timedelta(hours=H)
SKIP_PRS = {632, 821, 920}  # long-parked PRs (owner context); others go in the register as parked
BAD = {"failure", "startup_failure", "timed_out", "action_required"}


errors = []


def get(path):
    out = subprocess.run(["curl", "-sf", "--max-time", "60", API + path],
                         capture_output=True, text=True)
    try:
        if out.returncode == 0 and out.stdout:
            return json.loads(out.stdout)
    except ValueError:
        pass
    errors.append(path.split("?")[0])
    return None


def ts(s):
    return datetime.fromisoformat(s.replace("Z", "+00:00")) if s else None


def hours(a, b):
    return round((b - a).total_seconds() / 3600, 1)


def p90(xs):
    xs = sorted(xs)
    return xs[min(len(xs) - 1, int(0.9 * len(xs)))] if xs else None


signals = []


def sig(level, kind, key, evidence):
    signals.append((level, kind, key, evidence))


# Register: each row's key and status (table rows "| B-n | key | ... | status |").
known = {}
try:
    for line in open(REGISTER, encoding="utf-8"):
        cells = [c.strip() for c in line.strip().strip("|").split("|")]
        if len(cells) >= 3 and cells[0].startswith("B-"):
            known[cells[1]] = cells[-1].lower()
except OSError:
    pass

# 1. Workflow runs in the window.
runs, page = [], 1
created = SINCE.strftime("%Y-%m-%dT%H:%M:%SZ")
while page <= 10:
    d = get(f"/actions/runs?per_page=100&page={page}&created=%3E{created}") or {}
    batch = d.get("workflow_runs", [])
    runs += batch
    if len(batch) < 100:
        break
    page += 1

# One run per (workflow, event, head_sha): the newest. A re-run keeps its run (the list
# shows its latest attempt), so this folds separate runs of the same commit.
newest = {}
for r in runs:
    k = (r["name"], r["event"], r["head_sha"])
    if k not in newest or r["created_at"] > newest[k]["created_at"]:
        newest[k] = r

# 1a. Main red: the latest completed run of each workflow on main. A cancelled run
# (a main run a newer merge superseded, X-ci-main-concurrency) is skipped, so it
# never hides the result of the run before it.
main_latest = {}
for r in runs:
    if (r["head_branch"] == "main" and r["status"] == "completed" and r["conclusion"] != "cancelled"
            and r["event"] in ("push", "schedule", "workflow_dispatch")):
        k = r["name"]
        if k not in main_latest or r["created_at"] > main_latest[k]["created_at"]:
            main_latest[k] = r
for name, r in sorted(main_latest.items()):
    if r["conclusion"] in BAD:
        sig("P1", "main-red", f"main:{name}", f"latest {r['event']} run on main {r['conclusion']} at {r['created_at']}")

# 1b. A workflow failing on several branches: systemic, not one PR's bug.
fails = defaultdict(set)
for (name, event, sha), r in newest.items():
    if r["status"] == "completed" and r["conclusion"] in BAD:
        fails[(name, event, r["conclusion"])].add(r["head_branch"])
for (name, event, concl), branches in sorted(fails.items()):
    if len(branches) >= 3:
        sig("P1" if concl == "startup_failure" else "P2", "systemic-ci", f"ci:{name}/{event}:{concl}",
            f"{len(branches)} branches in {H:g} h")

# 1c. Re-runs: a second attempt means someone suspected a flake. This counts runs created
# in the window that were re-run (not attempts); a re-run of an older run isn't seen.
reruns = defaultdict(int)
for r in runs:
    if (r.get("run_attempt") or 1) > 1:
        reruns[r["name"]] += 1
for name, n in sorted(reruns.items()):
    if n >= 2:
        sig("P2", "flake", f"flake:{name}", f"{n} re-run attempts in {H:g} h")

# 1d. CI queue delay (created -> started).
delays = []
for r in runs:
    a = ts(r.get("created_at"))
    if not a:
        continue
    if r.get("status") in ("queued", "waiting", "pending", "requested"):
        delays.append((NOW - a).total_seconds() / 60)  # still waiting: count it so far
    elif (r.get("run_attempt") or 1) == 1:  # a re-run's start time isn't queue delay
        b = ts(r.get("run_started_at"))
        if b and b >= a:
            delays.append((b - a).total_seconds() / 60)
q = p90(delays)
if q is not None and q > 10:
    sig("P2", "ci-queue", "ci:queue", f"queue delay p90 {q:.0f} min over {len(delays)} runs")

# 2. Open PRs.
prs = [p for p in (get("/pulls?state=open&per_page=100") or []) if p["number"] not in SKIP_PRS]
for p in prs:
    n = p["number"]
    full = get(f"/pulls/{n}") or {}
    if full.get("mergeable_state") in (None, "unknown"):  # GitHub computes it lazily
        full = get(f"/pulls/{n}") or full
    age = hours(ts(p["created_at"]), NOW)
    idle = hours(ts(p["updated_at"]), NOW)
    ms = full.get("mergeable_state")
    title = p["title"].split(":")[0]
    if ms == "dirty":
        sig("P1", "conflict", f"pr:{n}:conflict", f"#{n} {title} has a merge conflict")
    if idle > 24:
        sig("P2", "stale-pr", f"pr:{n}:stale", f"#{n} {title} idle {idle} h (open {age} h)")
    elif age > 24:
        sig("P3", "slow-pr", f"pr:{n}:slow", f"#{n} {title} open {age} h")

# 3. Slots.
try:
    st = json.load(open(STATE, encoding="utf-8"))
    items = st.get("slots", {}).get("items", [])
    limit = 6
    try:
        ys = subprocess.run(["git", "-C", "/home/user/lodestar-v2", "show", "origin/main:runner/slices.yaml"],
                            capture_output=True, text=True, timeout=30).stdout
        m = re.search(r"^\s*phase_total:\s*(\d+)", ys, re.M)
        limit = int(m.group(1)) if m else limit
    except (OSError, subprocess.SubprocessError):
        pass
    active = [s for s in items if s.get("status") != "idle" and s.get("slice")]
    if len(active) < limit:
        sig("P2", "idle-slot", "slots:idle", f"{len(active)} of {limit} slots active")
    for s in active:
        since = ts(s.get("since")) if s.get("since") else None
        if since and hours(since, NOW) > 12:
            sig("P2", "long-slot", f"slot:{s.get('slice')}", f"slot {s.get('slot')} on {s.get('slice')} for {hours(since, NOW)} h")
    upd = ts(st.get("slots", {}).get("updated"))
    if upd and hours(upd, NOW) > 6:
        sig("P3", "stale-state", "state:slots", f"slots updated {hours(upd, NOW)} h ago")
except (OSError, ValueError):
    sig("P3", "state", "state:unreadable", "state.json missing or unreadable")

# Print.
order = {"P1": 0, "P2": 1, "P3": 2}
new = [x for x in signals if known.get(x[2]) not in ("known", "fixing", "parked")]
old = [x for x in signals if known.get(x[2]) in ("known", "fixing", "parked")]
print(f"blocker sweep {NOW:%Y-%m-%dT%H:%MZ} window {H:g} h: {len(runs)} runs, {len(prs)} open PRs; "
      f"{len(new)} new, {len(old)} known" + (" (run list capped at 1000; shorten the window)" if len(runs) >= 1000 else ""))
for lvl, kind, key, ev in sorted(new, key=lambda x: (order[x[0]], x[1], x[2])):
    print(f"{lvl} {kind} {key} | {ev}")
for lvl, kind, key, ev in sorted(old, key=lambda x: (order[x[0]], x[1], x[2])):
    print(f"KNOWN({known[key]}) {lvl} {kind} {key} | {ev}")
if errors:
    print(f"ERROR {len(errors)} API calls failed ({', '.join(sorted(set(errors))[:5])}): this sweep is incomplete")
    sys.exit(2)
