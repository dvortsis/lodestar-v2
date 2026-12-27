#!/usr/bin/env python3
"""Sorts red CI runs by cause, for notes/ci-lessons.md.

Usage: python3 -I tools/red_runs.py HOURS
Reads GitHub only (gh api). Prints, for each workflow in FILES: runs that tested nothing
(no jobs, only a summary job, a stalled checkout), then each real red job with its first error lines.
"""
import datetime, json, re, subprocess, sys
from concurrent.futures import ThreadPoolExecutor

REPO = "repos/dvortsis/lodestar-v2/actions"
FILES = ("ci.yml", "web.yml", "e2e.yml", "release.yml", "companions-smoke.yml", "gates-v1.yml", "status-connector.yml",
         "runner-guard.yml", "macos-nightly.yml", "bench-10m.yml", "companions-real-smoke.yml", "companion-pins.yml",
         "fuzz-nightly.yml", "soak-screen.yml", "systemd-unit.yml", "freshness.yml")
SUMMARY = {"ci-ok", "web-ok", "e2e-ok"}
HINT = re.compile(r"^ +\d+\) |FAILED|panicked at|exceeded by|^(ERROR|FAIL|AssertionError|error(\[|:))|##\[error\]|Expected: e2e/")
NOISE = re.compile(r"exit code|error: test failed|\d+ targets? failed")


def gh(path, raw=False):
    try:
        p = subprocess.run(["gh", "api", f"{REPO}/{path}"], capture_output=True, timeout=90)
    except subprocess.TimeoutExpired:
        return None
    if p.returncode:
        return None
    out = p.stdout.decode("utf-8", "replace")
    return out if raw else json.loads(out)


def main():
    since = datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(hours=float(sys.argv[1]))
    stamp = since.strftime("%Y-%m-%dT%H:%M:%SZ")
    runs, unread = {}, 0
    for wf in FILES:
        # A run that is red on its first attempt and green on its second counts as well.
        for page in (1, 2, 3):
            got = gh(f"workflows/{wf}/runs?created=>={stamp}&per_page=100&page={page}")
            if got is None:
                unread += 1
                break
            for r in got["workflow_runs"]:
                if r["conclusion"] in ("failure", "timed_out") or r["run_attempt"] > 1:
                    runs[r["id"]] = r
                elif r["conclusion"] == "cancelled":
                    runs[r["id"]] = r
            if len(got["workflow_runs"]) < 100:
                break
    empty = summary = superseded = 0
    stalled, real = [], []
    with ThreadPoolExecutor(6) as ex:
        jobs = list(ex.map(lambda i: gh(f"runs/{i}/jobs?per_page=100&filter=all"), runs))
    for r, js in zip(runs.values(), jobs):
        if js is None:
            unread += 1
            continue
        where = f"{r['name']} {r['head_branch']}"
        stall = []
        for j in js["jobs"]:
            step = next((s["name"] for s in j["steps"] if s["conclusion"] in ("failure", "cancelled")), "")
            if j["conclusion"] == "cancelled" and "checkout" in step and j["started_at"] and j["completed_at"]:
                a, b = (datetime.datetime.fromisoformat(j[k].replace("Z", "+00:00")) for k in ("started_at", "completed_at"))
                if (b - a).total_seconds() > 80:
                    stall.append(f"{where}: {j['name']}")
        red = [j for j in js["jobs"] if j["conclusion"] in ("failure", "timed_out") and j["name"] not in SUMMARY]
        stalled += stall
        real += [(where, j) for j in red]
        if not red and not stall:
            if r["conclusion"] == "cancelled" or r["conclusion"] == "success":
                superseded += 1
            elif not js["jobs"]:
                empty += 1
            else:
                summary += 1
    print(f"since {stamp}: tested nothing: {empty} without jobs, {summary} only the summary check; "
          f"{superseded} superseded or re-run without a red job; {unread} not read")
    print(f"stalled checkouts: {len(stalled)}")
    for s in stalled:
        print("  " + s)
    print(f"real red jobs: {len(real)}")
    with ThreadPoolExecutor(6) as ex:
        logs = list(ex.map(lambda x: gh(f"jobs/{x[1]['id']}/logs", raw=True), real))
    for (where, j), log in sorted(zip(real, logs), key=lambda x: (x[0][1]["name"], x[0][0])):
        print(f"- {j['name']} | {where}")
        seen = []
        for line in (log or "").splitlines():
            t = re.sub(r"\x1b\[[0-9;]*m", "", line[29:]).rstrip(" ─")
            if HINT.search(t) and not NOISE.search(t) and t not in seen:
                seen.append(t)
        for t in seen[:5]:
            print("    " + t.strip()[:170])
        if not seen:
            print("    (no known error line; read the log)" if log else "    (log not read)")


main()
