#!/usr/bin/env python3
"""The long checks behind the 1.0 gates (M8-CI; .github/workflows/gates-v1.yml).

  gates_v1.py shards              the fuzz job's matrix, for $GITHUB_OUTPUT
  gates_v1.py chaos RESULTS       every long-seed chaos test, by the clock
  gates_v1.py relevance RESULTS   both relevance sets against their baselines
  gates_v1.py fuzz RESULTS        the targets in $TARGETS, 30 minutes each
  gates_v1.py summary FOLDER      what every planned item did; 1 unless all passed

RESULTS is a JSON file, written as each item starts and ends, so a job that is
stopped still shows what it did. The summary works out the plan by itself: an
item that started and never ended was cut short, and one with no result didn't
run. Neither passes. The jobs' own results count too: a job can stop before its
upload.

Each attempt's files stay. A job that is run again can make good what was cut
short or didn't run, but an item that failed in any attempt has failed, because
other seeds or a new round of fuzzing don't take a finding back.

chaos, relevance and fuzz exit 1 unless each of their items passed.

These logs are public and a failure may be a security problem, so a chaos
failure gives the test and the seed, which reproduce it, and none of its
output. A fuzz failure is fuzz/run-shard.sh's to report.
"""

import glob
import json
import os
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

# The long-seed tests: the test target, the test, both in crates/crawler-sim.
CHAOS = [
    ("chaos_smoke", "long_seeds_reconcile_and_stay_exactly_once"),
    ("chaos_exactly_once", "long_seeds_stay_exactly_once_through_crashes_and_replays"),
    ("chaos_fleet", "long_seeds_fleet"),
    ("chaos_fleet", "long_seeds_revoke"),
    ("chaos_fleet", "long_seeds_hostile"),
    ("chaos_fleet", "long_seeds_reverify"),
    ("chaos_parity", "long_seeds_match_the_pipeline_before_the_cluster"),
]
CHAOS_SECONDS = 15 * 60
# One seed takes seconds; this is a hang.
SEED_TIMEOUT = 5 * 60
# After this many failing seeds a test has said enough.
MAX_FAILING = 5
# The slowest test does about 90 in its time on a 4-core machine.
MIN_SEEDS = 20
RELEVANCE = {"synthetic": [], "real names": ["--dir", "bench/relevance/real"]}
FUZZ_SECONDS = 30 * 60
# Each shard stays under GitHub's six hours: at most eight targets, 4 h.
FUZZ_SHARD = 8


def targets():
    found = sorted(p.stem for p in (ROOT / "fuzz/fuzz_targets").glob("*.rs"))
    if not found:
        sys.exit("no fuzz targets in fuzz/fuzz_targets")
    return found


def shards(names):
    """`names` dealt round-robin into as few shards as FUZZ_SHARD allows."""
    count = -(-len(names) // FUZZ_SHARD)
    return [{"shard": str(i + 1), "targets": names[i::count]} for i in range(count)]


def plan(event):
    """Every item a run on `event` must pass, in order. Only a manual run
    fuzzes: the nightly covers the week (fuzz-nightly.yml)."""
    items = [f"chaos: {test}" for _, test in CHAOS] + [f"relevance: {name}" for name in RELEVANCE]
    return items + ([f"fuzz: {t}" for t in targets()] if event == "workflow_dispatch" else [])


class Results:
    def __init__(self, path):
        self.path, self.items = Path(path), {}
        self.attempt = int(os.environ.get("GITHUB_RUN_ATTEMPT", "1"))

    def set(self, item, state, detail=""):
        self.items[item] = {"state": state, "detail": detail, "attempt": self.attempt}
        tmp = self.path.with_suffix(".tmp")
        tmp.write_text(json.dumps(self.items))
        tmp.replace(self.path)
        print(f"{item}: {state}{f' ({detail})' if detail else ''}", flush=True)

    def passed(self):
        return bool(self.items) and all(i["state"] == "passed" for i in self.items.values())


def first_seed(now):
    """This week's first seed: 10,000 a week, so no week repeats another's."""
    return int(now // (7 * 86400)) * 10_000


def binary(target):
    """Builds the chaos test `target`; its path, or None."""
    r = subprocess.run(["cargo", "test", "--locked", "-p", "lodestar-crawler-sim", "--test", target, "--no-run",
                        "--message-format=json-render-diagnostics"], cwd=ROOT, stdout=subprocess.PIPE, text=True)
    if r.returncode != 0:
        return None
    built = (json.loads(line) for line in r.stdout.splitlines() if line.startswith("{"))
    paths = [m["executable"] for m in built
             if m.get("executable") and m["target"]["name"] == target and "test" in m["target"]["kind"]]
    return paths[-1] if paths else None


def seed_passes(exe, test, seed):
    """Whether `test` ran on `seed` and passed. A test name that matches
    nothing also exits 0, so the count is read too."""
    try:
        r = subprocess.run([exe, "--ignored", "--exact", test], cwd=ROOT / "crates/crawler-sim",
                           env={**os.environ, "LODESTAR_CHAOS_SEEDS": f"{seed}..{seed + 1}"},
                           capture_output=True, text=True, errors="replace", timeout=SEED_TIMEOUT)
    except subprocess.TimeoutExpired:
        return False
    return r.returncode == 0 and "test result: ok. 1 passed;" in r.stdout


def chaos(results, seconds=CHAOS_SECONDS, now=None, clock=time.monotonic, least=MIN_SEEDS):
    first = first_seed(time.time() if now is None else now)
    built = {}
    for target, test in CHAOS:
        item = f"chaos: {test}"
        results.set(item, "running")
        if target not in built:
            built[target] = binary(target)
        if built[target] is None:
            results.set(item, "failed", f"{target} didn't build")
            continue
        end, seed, failing = clock() + seconds, first, []
        while (seed == first or clock() < end) and len(failing) < MAX_FAILING:
            if not seed_passes(built[target], test, seed):
                failing.append(seed)
            seed += 1
        ran = f"seeds {first}..{seed}"
        if failing:
            results.set(item, "failed", f"{ran}, failing: {' '.join(map(str, failing))}")
        elif seed - first < least:
            results.set(item, "failed", f"{ran}: fewer than {least} in {seconds // 60} min")
        else:
            results.set(item, "passed", ran)


def relevance(results):
    for name, args in RELEVANCE.items():
        item = f"relevance: {name}"
        results.set(item, "running")
        r = subprocess.run(["cargo", "run", "--locked", "--release", "-p", "lodestar-bench", "--bin", "relevance", "--",
                            *args, "--gate"], cwd=ROOT)
        results.set(item, "passed" if r.returncode == 0 else "failed")


def fuzz(results, names, clock=time.monotonic):
    """One run of fuzz/run-shard.sh a target, so each has its result at once.
    The script says what may be said of a finding, and encrypts the rest."""
    unknown = set(names) - set(targets())
    if unknown or not names:
        sys.exit("not a list of fuzz targets")
    work = Path(os.environ["RUNNER_TEMP"])
    for t in names:
        item = f"fuzz: {t}"
        results.set(item, "running")
        out = work / "gates-fuzz-output"
        out.write_text("")
        start = clock()
        r = subprocess.run(["bash", "fuzz/run-shard.sh"], cwd=ROOT, env={
            **os.environ, "TARGETS": json.dumps([t]), "FUZZ_SECONDS": str(FUZZ_SECONDS),
            "GITHUB_OUTPUT": str(out), "GITHUB_STEP_SUMMARY": os.devnull})
        said = out.read_text().splitlines()
        ok = r.returncode == 0 and "any_failed=false" in said
        took = clock() - start
        # A target that ends by itself before its time hasn't been fuzzed.
        if ok and took < FUZZ_SECONDS:
            results.set(item, "failed", f"ended after {took:.0f} s of {FUZZ_SECONDS}")
        else:
            results.set(item, "passed" if ok else "failed", f"{took / 60:.0f} min")


STATES = {"passed": "passed", "failed": "**failed**", "running": "**cut short**", None: "**not run**"}


def summary(event, found, jobs, commit, ref, attempt="1", unread=()):
    """The summary's text, and whether every planned item passed, every job in
    `jobs` (its name and GitHub's result) succeeded and every result file could
    be read (`unread` names the others: one may hold a failure)."""
    items = plan(event)
    fuzzes = event == "workflow_dispatch"
    # Only a run that doesn't fuzz may skip the fuzz job.
    bad = [f"{j}: {r or 'unknown'}" for j, r in jobs.items()
           if r != "success" and not (j == "fuzz" and r == "skipped" and not fuzzes)]
    states = {i: found.get(i, {}).get("state") for i in items}
    passed = sum(s == "passed" for s in states.values())
    ok = passed == len(items) and not bad and not unread
    name = "1.0 long checks" if fuzzes else "Weekly long checks, without fuzzing"
    lines = [f"## {name}: {'passed' if ok else 'NOT passed'}", "",
             f"Commit `{commit}`, ref `{ref}`, attempt {attempt}. {passed} of {len(items)} planned items passed.", ""]
    if bad:
        lines += [f"**Jobs that didn't succeed: {', '.join(bad)}.** A result below can be from an earlier attempt.", ""]
    if unread:
        lines += [f"**Result files that couldn't be read: {', '.join(unread)}.**", ""]
    if "failed" in states.values():
        lines += ["What failed stays failed when a job is run again. Start a new run once it's dealt with.", ""]
    if not fuzzes:
        lines += ["The weekly run doesn't fuzz, so it isn't the release candidate's full check. "
                  "Start this workflow by hand on the candidate for that.", ""]
    lines += ["| Item | Result | Detail |", "| --- | --- | --- |"]
    # What isn't fine comes first.
    for i in sorted(items, key=lambda i: states[i] == "passed"):
        state = STATES.get(states[i], "**unreadable**")
        lines.append(f"| {i} | {state} | {found.get(i, {}).get('detail', '')} |")
    return "\n".join(lines) + "\n", ok


def read(folder):
    """What each item did, from every attempt's files under `folder`: failed if
    it failed in any of them, else what the latest one says. And the files that
    couldn't be read."""
    found, unread = {}, []
    for path in sorted(glob.glob(f"{folder}/**/*.json", recursive=True)):
        try:
            new = [(item, {"state": r["state"], "detail": r["detail"], "attempt": int(r["attempt"])})
                   for item, r in json.loads(Path(path).read_text()).items()]
        except (OSError, ValueError, TypeError, KeyError, AttributeError):
            unread.append(str(Path(path).relative_to(folder)))
            continue
        for item, result in new:
            if result["state"] == "failed":
                result["detail"] = f"attempt {result['attempt']}: {result['detail']}".rstrip(": ")
            found[item] = max(found.get(item, result), result, key=lambda r: (r["state"] == "failed", r["attempt"]))
    return found, unread


def main(argv):
    if argv[1:] == ["shards"]:
        print(f"shards={json.dumps(shards(targets()))}")
    elif len(argv) == 3 and argv[1] == "chaos":
        results = Results(argv[2])
        chaos(results)
        return 0 if results.passed() else 1
    elif len(argv) == 3 and argv[1] == "relevance":
        results = Results(argv[2])
        relevance(results)
        return 0 if results.passed() else 1
    elif len(argv) == 3 and argv[1] == "fuzz":
        results = Results(argv[2])
        fuzz(results, json.loads(os.environ["TARGETS"]))
        return 0 if results.passed() else 1
    elif len(argv) == 3 and argv[1] == "summary":
        jobs = {j: os.environ[j.upper()] for j in ("plan", "checks", "fuzz")}
        found, unread = read(argv[2])
        text, ok = summary(os.environ["GITHUB_EVENT_NAME"], found, jobs, os.environ["GITHUB_SHA"],
                           os.environ["GITHUB_REF_NAME"], os.environ["GITHUB_RUN_ATTEMPT"], unread)
        print(text)
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as f:
            f.write(text)
        return 0 if ok else 1
    else:
        print(__doc__)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
