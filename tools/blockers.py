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

`main tested:` names the newest main commit whose heavy CI jobs all passed, and how
many newer commits no run has proved yet. A main run may skip its heavy jobs (a merge
with no Rust change, X-ci-trim) or lose them to a cancel, so its own green or cancelled
result says nothing about the code. `--selftest` checks the rules on made-up runs.
"""
import json, re, subprocess, sys
from collections import defaultdict
from datetime import datetime, timezone, timedelta

REPO = "dvortsis/lodestar-v2"
API = "https://api.github.com/repos/" + REPO
SELFTEST = "--selftest" in sys.argv
if SELFTEST:
    sys.argv.remove("--selftest")
H = float(sys.argv[1]) if len(sys.argv) > 1 else 8.0
STATE = sys.argv[2] if len(sys.argv) > 2 else "state.json"
REGISTER = sys.argv[3] if len(sys.argv) > 3 else "reviews/blockers-register.md"
NOW = datetime.now(timezone.utc)
SINCE = NOW - timedelta(hours=H)
SKIP_PRS = {632, 821, 920}  # long-parked PRs (owner context); others go in the register as parked
BAD = {"failure", "startup_failure", "timed_out", "action_required"}


# The heavy jobs of ci.yml, by name. A name that disappears from every run is reported.
HEAVY = {
    "fmt + clippy",
    "test (ubuntu-latest, lib)", "test (ubuntu-latest, bins)",
    "test (ubuntu-latest, tests-a)", "test (ubuntu-latest, tests-b)",
    "test (windows-latest, lib)", "test (windows-latest, bins)",
    "test (windows-latest, tests-a)", "test (windows-latest, tests-b)",
    "bitmagnet importer (PostgreSQL)", "search latency (§3)", "relevance (§8)",
    "filter budget (§20.8)", "logging hot path (B-log1b)",
    "mmap cache retention (X-mmap-cache-prune)",
    "windows GC stress (PK-win-soak-ci)", "soak collector (Windows)",
}


def heavy_state(jobs):
    """One main run's heavy jobs: (state, names). `jobs` maps a name to its conclusion,
    or None while it waits or runs. States: failed, passed, running, partial, untested.
    A cancelled or skipped job is not a run: only a success proves anything."""
    got = {n: jobs.get(n, "missing") for n in HEAVY}
    bad = sorted(n for n, c in got.items() if c in BAD)
    if bad:
        return "failed", bad
    if any(c is None for c in got.values()):
        return "running", sorted(n for n, c in got.items() if c is None)
    lost = sorted(n for n, c in got.items() if c != "success")
    if not lost:
        return "passed", []
    return ("untested" if len(lost) == len(HEAVY) else "partial"), lost


def judge_main(states):
    """`states`: newest first, (commit, state, names). Returns (tested commit or None,
    commits newer than it, the newest red one not followed by a pass)."""
    red = None
    for i, (commit, state, names) in enumerate(states):
        if state == "passed":
            return commit, i, red
        if state == "failed" and red is None:
            red = (commit, names)
    return None, len(states), red


def selftest():
    ok = {n: "success" for n in HEAVY}
    one = sorted(HEAVY)[0]
    assert heavy_state(ok) == ("passed", [])
    assert heavy_state({}) [0] == "untested"
    assert heavy_state({n: "skipped" for n in HEAVY})[0] == "untested"
    assert heavy_state({n: "cancelled" for n in HEAVY})[0] == "untested"
    assert heavy_state({**ok, one: "cancelled"}) == ("partial", [one])
    assert heavy_state({**ok, one: "skipped"}) == ("partial", [one])
    assert heavy_state({**ok, one: None}) == ("running", [one])
    assert heavy_state({**ok, one: "failure"}) == ("failed", [one])
    assert heavy_state({**{n: "cancelled" for n in HEAVY}, one: "timed_out"}) == ("failed", [one])
    P, F, U, R = ("passed", []), ("failed", [one]), ("untested", []), ("running", [])
    j = lambda *xs: judge_main([(str(i), *x) for i, x in enumerate(xs)])
    assert j(P) == ("0", 0, None)
    assert j(U, P) == ("1", 1, None)                  # a docs merge or a cancelled Rust merge
    assert j(U, F, P) == ("2", 2, ("1", [one]))       # a green docs run can't hide a red one
    assert j(P, F) == ("0", 0, None)                  # a later pass clears it
    assert j(R, F, U) == (None, 3, ("1", [one]))
    assert j() == (None, 0, None)
    print("selftest ok")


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


if SELFTEST:
    selftest()
    sys.exit(0)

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

# 1a-2. Which main commit the heavy jobs really proved: walk CI's runs on main, newest
# first, whatever their own conclusion, up to 12 (so it can reach past the window).
d = get("/actions/workflows/ci.yml/runs?branch=main&per_page=30") or {}
states, seen_names = [], set()
for r in [r for r in d.get("workflow_runs", []) if r["event"] in ("push", "schedule", "workflow_dispatch")][:12]:
    jd = get(f"/actions/runs/{r['id']}/jobs?per_page=100") or {}
    jobs = {j["name"]: j["conclusion"] for j in jd.get("jobs", [])}
    seen_names |= set(jobs)
    states.append((r["head_sha"][:8], *heavy_state(jobs)))
    if states[-1][1] == "passed":
        break
tested, newer, red = judge_main(states)
if red and not any(k == "main:CI" for _, _, k, _ in signals):
    sig("P1", "main-red", "main:CI", f"heavy job failed at {red[0]}, not passed since: {', '.join(red[1][:3])}")
if states and HEAVY - seen_names and any(s[1] in ("passed", "partial", "failed") for s in states):
    sig("P3", "sweep-names", "sweep:heavy-names", "in no recent main run: " + ", ".join(sorted(HEAVY - seen_names)[:4]))
if states and not tested:
    sig("P2", "main-untested", "main:untested", f"none of the last {len(states)} main runs passed every heavy job")

# 1a-3. The macOS nightly reports through an issue (X-ci-trim). A hung shard can leave its
# run "cancelled", which 1a skips, so the open issue is the signal that never gets lost.
for i in (get("/issues?state=open&labels=nightly-macos&per_page=5") or []):
    sig("P2", "macos-nightly", "macos:nightly", f"open issue #{i['number']} since {i['created_at']}")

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
print(f"main tested: {tested or 'none found'}; {newer} newer main runs not proved: "
      + (", ".join(f"{c} {st}" for c, st, _ in states[:newer]) or "none"))
for lvl, kind, key, ev in sorted(new, key=lambda x: (order[x[0]], x[1], x[2])):
    print(f"{lvl} {kind} {key} | {ev}")
for lvl, kind, key, ev in sorted(old, key=lambda x: (order[x[0]], x[1], x[2])):
    print(f"KNOWN({known[key]}) {lvl} {kind} {key} | {ev}")
if errors:
    print(f"ERROR {len(errors)} API calls failed ({', '.join(sorted(set(errors))[:5])}): this sweep is incomplete")
    sys.exit(2)
